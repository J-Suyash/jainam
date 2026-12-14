//! Typed sale-document persistence on the inventory database (migration 0006).
//!
//! Mirrors the purchase document seam in [`super`] wherever mechanics are
//! shared: stable caller-owned command ids with idempotent replay, an
//! immutable revision chain whose parent is always strictly older, nested
//! before/after change rows, a database-local operation sequence that only
//! advances on commit, serialized pending operations, and honest actor/device
//! attribution — a registered actor is a foreign-key target, never proof of
//! authentication.
//!
//! Draft saves write no stock effects, no `item_stock` changes, no completions,
//! no payments and no movement rows. Completion is the only point where stock
//! changes: [`LocalStore::complete_sale_bill`] mirrors
//! `complete_purchase_bill` (see [`super::completion`]) with one IMMEDIATE
//! transaction that appends the revision, reverses the prior completed
//! revision's stock, posts negative `sale_stock_movements`, voids and
//! reinserts payments, freezes the completion state, updates the item's
//! `default_selling_price` when a line rate explicitly changed, allocates an
//! auto sale number when the capture's text is blank, and records the command
//! receipt plus pending sync marker. Selling below zero stock is allowed and
//! only warned about; duplicate sale numbers are advisory and gate on an
//! explicit confirmation flag. Walk-in sales never create a party: a party is
//! ensured only when the capture carries an explicit link.
//!
//! No raw SQL rows leak into the domain types: readers rebuild
//! [`crate::sale_document::SaleCapture`] and the frozen
//! [`crate::sale_document::SaleCalculationSnapshot`] from the stored JSON
//! columns only, and the customer display is read live from the `parties`
//! table so contact details stay current references, never snapshots.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::*;
use crate::purchase_completion::StockEffect;
use crate::purchase_document::{
    AttributionSnapshot, CompletenessIssue, PartyDisplay, PurchaseAttribution,
};
use crate::sale_completion::{CompleteSaleBill, CompleteSaleReceipt, SaleCompletionState};
use crate::sale_document::{
    SaleCalculationSnapshot, SaleCapture, SaleLineCapture,
    compute_calculation as compute_sale_calculation,
};
use crate::sale_number::{self, FiscalPeriod};

/// Dedicated database-local counter for sale operation order. It is advanced
/// inside the same transaction as the save, so a rolled-back save leaves it
/// unchanged.
const SALE_SEQUENCE_COUNTER_NAME: &str = "sale_operation";

/// Dedicated database-local counter for auto-allocated sale numbers. Migration
/// 0006 seeds only the operation counter; these rows are created lazily by the
/// first completion that needs a fiscal year, inside the completion
/// transaction, so a rolled-back allocation leaves no row and no consumed
/// number behind.
///
/// The counter is **per fiscal year**: the full name is this prefix plus the
/// fiscal-year label, for example `sale_number:25-26`. Different fiscal years
/// therefore keep independent sequences, and a new fiscal year starts at
/// `00001` without touching the previous year's counter.
const SALE_NUMBER_COUNTER_PREFIX: &str = "sale_number:";

/// Marker stored on each serialized sale pending operation. Deliberately
/// separate from the purchase marker so the two seams can evolve
/// independently; the draft sync phase consumes it.
pub const SALE_PENDING_OPERATION_SCHEMA: &str = "sale_document.v1";

/// Marker stored on each serialized sale **completion** pending operation,
/// mirroring the purchase `purchase_completion.v1` marker.
pub const SALE_COMPLETION_PENDING_OPERATION_SCHEMA: &str = "sale_completion.v1";

// ---------------------------------------------------------------------------
// Save request / receipt
// ---------------------------------------------------------------------------

/// Save request for one raw sale capture, mirroring
/// [`crate::purchase_document::SavePurchaseCapture`]: a stable caller-owned
/// command id, the expected document revision (`0` creates), the typed raw
/// capture, and honest actor/device attribution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSaleCapture {
    pub command_id: Uuid,
    /// `0` creates the document; otherwise it must equal the current revision.
    pub expected_revision: i64,
    pub capture: SaleCapture,
    pub attribution: PurchaseAttribution,
}

/// Receipt of one accepted sale save. Stored verbatim as the command
/// idempotency receipt; a replayed command returns this exact value.
///
/// Sale numbers are advisory text on drafts: a draft save never fails or
/// warns because another bill already carries the same number. Duplicate
/// sale-number warnings are raised by the completion flow only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSaleReceipt {
    pub command_id: Uuid,
    pub document_id: Uuid,
    pub revision: i64,
    pub parent_revision: Option<i64>,
    /// Database-local, monotonically increasing operation order.
    pub local_sequence: i64,
    /// Named issues when the capture could not be priced; empty when frozen
    /// with a complete calculation snapshot.
    pub issues: Vec<CompletenessIssue>,
}

// ---------------------------------------------------------------------------
// Saved / loaded / search shapes
// ---------------------------------------------------------------------------

/// One frozen sale revision exactly as stored; nothing is recomputed on read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSaleDocument {
    pub capture: SaleCapture,
    pub calculation: Option<SaleCalculationSnapshot>,
    pub issues: Vec<CompletenessIssue>,
    pub revision: i64,
    pub parent_revision: Option<i64>,
    pub attribution: AttributionSnapshot,
    pub saved_at_ms: i64,
}

/// Current revision plus the customer display. The capture keeps its frozen
/// entered text; only the displayed party is live.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedSaleDocument {
    pub document: SavedSaleDocument,
    /// Live party details when a customer party is linked; otherwise the
    /// captured text stays unresolved. A typed name is never merged into a
    /// party implicitly.
    pub party_display: PartyDisplay,
}

/// Compact sale row for the search dropdown, mirroring
/// [`crate::purchase_document::PurchaseSearchResult`] without GST totals.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaleSearchResult {
    pub document_id: Uuid,
    pub sale_number: String,
    /// Live party name when linked, else the captured raw text; `None` when
    /// both are blank.
    pub customer_name: Option<String>,
    pub bill_date: String,
    /// Stored payment mode (`cash`/`credit`).
    pub payment_mode: String,
    pub status: String,
    pub revision: i64,
    /// Frozen sale total when the document was priced; `None` when incomplete.
    pub saved_total: Option<String>,
}

// ---------------------------------------------------------------------------
// Nested change rows (sale scopes, mirroring purchase_document::DocumentChange
// with `customer` replacing `supplier` per the migration's CHECK constraint)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaleChangeScope {
    Document,
    Customer,
    Adjustment,
    Line,
}

impl SaleChangeScope {
    pub(super) const fn as_key(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Customer => "customer",
            Self::Adjustment => "adjustment",
            Self::Line => "line",
        }
    }
}

/// One nested before/after change recorded per saved sale revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SaleDocumentChange {
    pub scope: SaleChangeScope,
    pub line_id: Option<Uuid>,
    pub field: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Diff two sale captures into grouped child changes. `previous == None`
/// describes a create. Line additions and removals are emitted as single
/// `line_added` / `line_removed` changes; retained lines emit per-field
/// changes. Pure; mirrors `crate::purchase_document::document_changes` minus
/// the GST-only fields sale lines do not carry.
pub(super) fn sale_document_changes(
    previous: Option<&SaleCapture>,
    next: &SaleCapture,
) -> Vec<SaleDocumentChange> {
    let mut changes = Vec::new();
    let prev = previous;

    push(
        &mut changes,
        SaleChangeScope::Document,
        None,
        "sale_number",
        prev.map(|p| p.sale_number.clone()),
        Some(next.sale_number.clone()),
    );
    push(
        &mut changes,
        SaleChangeScope::Document,
        None,
        "bill_date",
        prev.map(|p| p.bill_date.clone()),
        Some(next.bill_date.clone()),
    );
    push(
        &mut changes,
        SaleChangeScope::Document,
        None,
        "payment_mode",
        prev.map(|p| p.payment_mode.as_key().to_owned()),
        Some(next.payment_mode.as_key().to_owned()),
    );

    push(
        &mut changes,
        SaleChangeScope::Customer,
        None,
        "party_id",
        prev.and_then(|p| p.customer.party_id)
            .map(|id| id.to_string()),
        next.customer.party_id.map(|id| id.to_string()),
    );
    push(
        &mut changes,
        SaleChangeScope::Customer,
        None,
        "name",
        prev.map(|p| p.customer.name.clone()),
        Some(next.customer.name.clone()),
    );
    push(
        &mut changes,
        SaleChangeScope::Customer,
        None,
        "contact",
        prev.map(|p| p.customer.contact.clone()),
        Some(next.customer.contact.clone()),
    );
    push(
        &mut changes,
        SaleChangeScope::Customer,
        None,
        "address",
        prev.map(|p| p.customer.address.clone()),
        Some(next.customer.address.clone()),
    );
    push(
        &mut changes,
        SaleChangeScope::Customer,
        None,
        "gstin",
        prev.map(|p| p.customer.gstin.clone()),
        Some(next.customer.gstin.clone()),
    );
    push(
        &mut changes,
        SaleChangeScope::Customer,
        None,
        "email",
        prev.map(|p| p.customer.email.clone()),
        Some(next.customer.email.clone()),
    );

    push(
        &mut changes,
        SaleChangeScope::Adjustment,
        None,
        "discount_mode",
        prev.map(|p| p.adjustment.discount_mode.as_key().to_owned()),
        Some(next.adjustment.discount_mode.as_key().to_owned()),
    );
    push(
        &mut changes,
        SaleChangeScope::Adjustment,
        None,
        "discount_value",
        prev.map(|p| p.adjustment.discount_value.clone()),
        Some(next.adjustment.discount_value.clone()),
    );
    push(
        &mut changes,
        SaleChangeScope::Adjustment,
        None,
        "freight",
        prev.map(|p| p.adjustment.freight.clone()),
        Some(next.adjustment.freight.clone()),
    );
    push(
        &mut changes,
        SaleChangeScope::Adjustment,
        None,
        "roundoff",
        prev.map(|p| p.adjustment.roundoff.clone()),
        Some(next.adjustment.roundoff.clone()),
    );

    let next_ids: std::collections::BTreeSet<Uuid> =
        next.lines.iter().map(|line| line.line_id).collect();
    for line in &next.lines {
        match prev.and_then(|p| p.lines.iter().find(|old| old.line_id == line.line_id)) {
            None => push(
                &mut changes,
                SaleChangeScope::Line,
                Some(line.line_id),
                "line_added",
                None,
                Some(line.item_name.clone()),
            ),
            Some(old) => diff_sale_line(&mut changes, old, line),
        }
    }
    if let Some(previous) = prev {
        for old in &previous.lines {
            if !next_ids.contains(&old.line_id) {
                push(
                    &mut changes,
                    SaleChangeScope::Line,
                    Some(old.line_id),
                    "line_removed",
                    Some(old.item_name.clone()),
                    None,
                );
            }
        }
    }

    changes
}

fn diff_sale_line(
    changes: &mut Vec<SaleDocumentChange>,
    old: &SaleLineCapture,
    new: &SaleLineCapture,
) {
    let line_id = Some(new.line_id);
    let mut field = |name: &str, before: String, after: String| {
        push(
            changes,
            SaleChangeScope::Line,
            line_id,
            name,
            Some(before),
            Some(after),
        );
    };
    field(
        "item_id",
        old.item_id.map_or(String::new(), |id| id.to_string()),
        new.item_id.map_or(String::new(), |id| id.to_string()),
    );
    field(
        "identity_resolution",
        old.identity_resolution.as_key().to_owned(),
        new.identity_resolution.as_key().to_owned(),
    );
    field("barcode", old.barcode.clone(), new.barcode.clone());
    field("item_name", old.item_name.clone(), new.item_name.clone());
    field("group", old.group.clone(), new.group.clone());
    field("quantity", old.quantity.clone(), new.quantity.clone());
    field(
        "selling_price",
        old.selling_price.clone(),
        new.selling_price.clone(),
    );
    field(
        "item_discount_mode",
        old.item_discount_mode.as_key().to_owned(),
        new.item_discount_mode.as_key().to_owned(),
    );
    field(
        "item_discount_value",
        old.item_discount_value.clone(),
        new.item_discount_value.clone(),
    );
    field("mrp", old.mrp.clone(), new.mrp.clone());
    field("seq", old.seq.to_string(), new.seq.to_string());
}

fn push(
    changes: &mut Vec<SaleDocumentChange>,
    scope: SaleChangeScope,
    line_id: Option<Uuid>,
    field: &str,
    before: Option<String>,
    after: Option<String>,
) {
    if before != after {
        changes.push(SaleDocumentChange {
            scope,
            line_id,
            field: field.to_owned(),
            before,
            after,
        });
    }
}

// ---------------------------------------------------------------------------
// LocalStore sale persistence
// ---------------------------------------------------------------------------

impl LocalStore {
    // -----------------------------------------------------------------
    // Typed sale documents (drafts)
    // -----------------------------------------------------------------

    /// Saves one raw sale capture as an immutable revision inside a single
    /// immediate transaction. The caller's command id and canonical request
    /// provide idempotency; the expected revision guards against stale
    /// writers; the local sequence is allocated from a dedicated counter row
    /// in the same transaction, so a rolled-back save leaves it unchanged.
    ///
    /// A draft save never touches stock, completions, payments or item
    /// master rows, and never creates or updates a party: linked ids must
    /// already exist.
    pub fn save_sale_capture(
        &mut self,
        request: SaveSaleCapture,
    ) -> Result<SavedSaleReceipt, StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let receipt = Self::save_sale_capture_in_tx(&transaction, request)?;
        transaction.commit()?;
        Ok(receipt)
    }

    /// Shared append seam: the caller owns the encompassing transaction, so
    /// the sale completion phase can wrap catalog ensure + append + stock
    /// posting atomically and replay by command id.
    pub(super) fn save_sale_capture_in_tx(
        transaction: &Transaction<'_>,
        request: SaveSaleCapture,
    ) -> Result<SavedSaleReceipt, StorageError> {
        super::commercial::guard_legacy_command_id(transaction, request.command_id)?;
        request.capture.validate()?;
        if request.command_id.is_nil() {
            return Err(StorageError::InvalidInput("command id is required"));
        }
        if request.expected_revision < 0 {
            return Err(StorageError::InvalidInput(
                "expected revision cannot be negative",
            ));
        }

        let document_id = request.capture.document_id;
        let canonical = serde_json::to_string(&request)?;

        let now = now_ms();

        if transaction
            .query_row(
                "SELECT 1 FROM sale_completion_commands WHERE command_id = ?1",
                [request.command_id.to_string()],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        {
            return Err(StorageError::CommandReused {
                command_id: request.command_id,
            });
        }

        // 1. Replay a previously accepted command with the identical request.
        let existing: Option<(String, String, String)> = transaction
            .query_row(
                "SELECT document_id, request_canonical, receipt_json
                 FROM sale_commands WHERE command_id = ?1",
                [request.command_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((stored_document, stored_request, stored_receipt)) = existing {
            if stored_document != document_id.to_string() || stored_request != canonical {
                return Err(StorageError::CommandReused {
                    command_id: request.command_id,
                });
            }
            let receipt: SavedSaleReceipt =
                serde_json::from_str(&stored_receipt).map_err(|_| {
                    StorageError::CorruptDocument("stored command receipt is not valid JSON")
                })?;
            // No writes occurred; the immediate transaction is dropped.
            return Ok(receipt);
        }

        // 2. Price the capture, or preserve it as an incomplete draft.
        let (snapshot, issues) = match compute_sale_calculation(&request.capture) {
            Ok(snapshot) => (Some(snapshot), Vec::new()),
            Err(issues) => (None, issues),
        };

        // 3. Compare the expected revision.
        let current_revision: Option<i64> = transaction
            .query_row(
                "SELECT current_revision FROM sale_documents WHERE id = ?1",
                [document_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let (new_revision, parent_revision) = if request.expected_revision == 0 {
            if let Some(current) = current_revision {
                return Err(StorageError::StaleRevision {
                    document_id,
                    expected_revision: 0,
                    current_revision: current,
                });
            }
            (1, None)
        } else {
            match current_revision {
                None => {
                    return Err(StorageError::DocumentNotFound(
                        "sale document was not found",
                    ));
                }
                Some(current) if current == request.expected_revision => {
                    (current + 1, Some(current))
                }
                Some(current) => {
                    return Err(StorageError::StaleRevision {
                        document_id,
                        expected_revision: request.expected_revision,
                        current_revision: current,
                    });
                }
            }
        };

        // 4. Validate existing catalog links. A save never creates or updates
        //    a master row, and a name is never resolved to a party or item
        //    implicitly.
        if let Some(party_id) = request.capture.customer.party_id {
            ensure_party_exists(transaction, party_id)?;
        }
        for line in &request.capture.lines {
            if let Some(item_id) = line.item_id {
                ensure_item_exists(transaction, item_id)?;
            }
        }

        // 5. Snapshot attribution from registered rows; unknown ids are
        //    rejected. Registration is honest bookkeeping, not authentication.
        let attribution = resolve_attribution(transaction, &request.attribution)?;

        // 6. Allocate the database-local operation sequence.
        let local_sequence: i64 = transaction.query_row(
            "SELECT next_value FROM sale_sequence_counters WHERE counter_name = ?1",
            [SALE_SEQUENCE_COUNTER_NAME],
            |row| row.get(0),
        )?;
        transaction.execute(
            "UPDATE sale_sequence_counters
             SET next_value = next_value + 1
             WHERE counter_name = ?1",
            [SALE_SEQUENCE_COUNTER_NAME],
        )?;

        // 7. Upsert the current document row. `sale_number` is stored raw;
        //    blank is legal on drafts (the unique index is partial over
        //    non-blank text). `current_completed_revision` stays NULL until a
        //    completion sets it. Fiscal year/quarter are derived from this
        //    revision's bill date for filtering; the quarter is internal
        //    metadata and never enters the sale number. A blank/unparseable
        //    date leaves both NULL.
        let saved_total = snapshot
            .as_ref()
            .map(|snapshot| snapshot.bill.payable.clone());
        let capture = &request.capture;
        let customer = &capture.customer;
        let fiscal = sale_period_for_bill_date(&capture.bill_date);
        let fiscal_year_start = fiscal.map(|period| i64::from(period.start_year));
        let fiscal_quarter = fiscal.map(|period| i64::from(period.quarter));
        if parent_revision.is_none() {
            transaction.execute(
                "INSERT INTO sale_documents
                    (id, customer_party_id, sale_number, bill_date, payment_mode,
                     customer_name_text, customer_contact_text, customer_address_text,
                     customer_gstin_text, customer_email_text, current_revision, saved_total,
                     fiscal_year_start, fiscal_quarter, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15)",
                params![
                    document_id.to_string(),
                    customer.party_id.map(|id| id.to_string()),
                    capture.sale_number.as_str(),
                    capture.bill_date.as_str(),
                    capture.payment_mode.as_key(),
                    customer.name.as_str(),
                    customer.contact.as_str(),
                    customer.address.as_str(),
                    customer.gstin.as_str(),
                    customer.email.as_str(),
                    new_revision,
                    saved_total.as_deref(),
                    fiscal_year_start,
                    fiscal_quarter,
                    now,
                ],
            )?;
        } else {
            transaction.execute(
                "UPDATE sale_documents SET
                    customer_party_id = ?2,
                    sale_number = ?3,
                    bill_date = ?4,
                    payment_mode = ?5,
                    customer_name_text = ?6,
                    customer_contact_text = ?7,
                    customer_address_text = ?8,
                    customer_gstin_text = ?9,
                    customer_email_text = ?10,
                    current_revision = ?11,
                    saved_total = ?12,
                    fiscal_year_start = ?13,
                    fiscal_quarter = ?14,
                    updated_at_ms = ?15
                 WHERE id = ?1",
                params![
                    document_id.to_string(),
                    customer.party_id.map(|id| id.to_string()),
                    capture.sale_number.as_str(),
                    capture.bill_date.as_str(),
                    capture.payment_mode.as_key(),
                    customer.name.as_str(),
                    customer.contact.as_str(),
                    customer.address.as_str(),
                    customer.gstin.as_str(),
                    customer.email.as_str(),
                    new_revision,
                    saved_total.as_deref(),
                    fiscal_year_start,
                    fiscal_quarter,
                    now,
                ],
            )?;
        }

        // 8. Insert the immutable revision with raw input and frozen snapshot.
        let capture_json = serde_json::to_string(capture)?;
        let snapshot_json = match &snapshot {
            Some(snapshot) => Some(serde_json::to_string(snapshot)?),
            None => None,
        };
        let issues_json = serde_json::to_string(&issues)?;
        let policy_version = snapshot.as_ref().map(|snapshot| snapshot.policy_version);
        transaction.execute(
            "INSERT INTO sale_document_revisions
                (document_id, revision, parent_revision, capture_json, snapshot_json,
                 issues_json, policy_version, saved_at_ms, actor_user_id, actor_display_name,
                 device_id, device_display_name, client_ip)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                document_id.to_string(),
                new_revision,
                parent_revision,
                capture_json.as_str(),
                snapshot_json.as_deref(),
                issues_json.as_str(),
                policy_version,
                now,
                attribution.user_id.map(|id| id.to_string()),
                attribution.user_display_name.as_deref(),
                attribution.device_id.map(|id| id.to_string()),
                attribution.device_display_name.as_deref(),
                attribution.client_ip.as_deref(),
            ],
        )?;

        // 9. Nested child before/after changes, grouped per save.
        let previous_capture = match parent_revision {
            Some(parent) => Some(load_sale_capture(transaction, document_id, parent)?),
            None => None,
        };
        for change in sale_document_changes(previous_capture.as_ref(), capture) {
            insert_sale_change(transaction, document_id, new_revision, &change)?;
        }

        // 10. Build the receipt. Sale numbers are advisory text on drafts:
        //     no duplicate-number check happens here; duplicate warnings are
        //     raised by the completion flow only.
        let receipt = SavedSaleReceipt {
            command_id: request.command_id,
            document_id,
            revision: new_revision,
            parent_revision,
            local_sequence,
            issues,
        };
        let receipt_json = serde_json::to_string(&receipt)?;

        // 11. Command receipt for idempotency.
        transaction.execute(
            "INSERT INTO sale_commands
                (command_id, document_id, request_canonical, result_revision, local_sequence,
                 receipt_json, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                request.command_id.to_string(),
                document_id.to_string(),
                canonical.as_str(),
                new_revision,
                local_sequence,
                receipt_json.as_str(),
                now,
            ],
        )?;

        // 12. Serialized pending operation (foundation only, no wire protocol
        //     yet; the sync phase consumes these rows).
        transaction.execute(
            "INSERT INTO sale_pending_operations
                (operation_id, local_sequence, document_id, revision, base_revision,
                 operation_kind, schema_marker, command_id, request_json, result_json,
                 created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                Uuid::new_v4().to_string(),
                local_sequence,
                document_id.to_string(),
                new_revision,
                request.expected_revision,
                if parent_revision.is_none() {
                    "create"
                } else {
                    "edit"
                },
                SALE_PENDING_OPERATION_SCHEMA,
                request.command_id.to_string(),
                canonical.as_str(),
                receipt_json.as_str(),
                now,
            ],
        )?;

        Ok(receipt)
    }

    /// Loads the current revision and resolves the customer display live from
    /// the parties table. Historical capture text is never rewritten.
    ///
    /// The document row, its current revision row and the linked party row are
    /// read in one statement, so a concurrent save or party edit cannot make
    /// the returned document and party display disagree within this read.
    pub fn load_sale_document(
        &self,
        document_id: Uuid,
    ) -> Result<Option<LoadedSaleDocument>, StorageError> {
        type CurrentRow = (
            i64,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let row: Option<CurrentRow> = self
            .connection
            .query_row(
                "SELECT d.current_revision,
                        r.parent_revision, r.capture_json, r.snapshot_json, r.issues_json,
                        r.saved_at_ms, r.actor_user_id, r.actor_display_name, r.device_id,
                        r.device_display_name, r.client_ip,
                        p.id, p.name, p.address, p.phone, p.gstin, p.email
                 FROM sale_documents AS d
                 LEFT JOIN sale_document_revisions AS r
                   ON r.document_id = d.id AND r.revision = d.current_revision
                 LEFT JOIN parties AS p ON p.id = d.customer_party_id
                 WHERE d.id = ?1",
                [document_id.to_string()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                        row.get(12)?,
                        row.get(13)?,
                        row.get(14)?,
                        row.get(15)?,
                        row.get(16)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            revision,
            parent_revision,
            capture_json,
            snapshot_json,
            issues_json,
            saved_at_ms,
            actor_user_id,
            actor_display_name,
            device_id,
            device_display_name,
            client_ip,
            linked_party_id,
            linked_party_name,
            linked_party_address,
            linked_party_phone,
            linked_party_gstin,
            linked_party_email,
        )) = row
        else {
            return Ok(None);
        };
        let missing = || StorageError::CorruptDocument("current revision row is missing");
        let document = sale_revision_from_parts(
            revision,
            parent_revision,
            capture_json.ok_or_else(missing)?,
            snapshot_json,
            issues_json.ok_or_else(missing)?,
            saved_at_ms.ok_or_else(missing)?,
            actor_user_id,
            actor_display_name,
            device_id,
            device_display_name,
            client_ip,
        )?;
        // The capture keeps its frozen customer text; only the displayed party
        // is live. A linked id with a missing row degrades to the captured
        // text, and a typed name is never merged into an existing party.
        let party_display = match (document.capture.customer.party_id, linked_party_id) {
            (Some(party_id), Some(_)) => PartyDisplay::Linked {
                party_id,
                name: linked_party_name.unwrap_or_default(),
                address: linked_party_address,
                phone: linked_party_phone,
                gstin: linked_party_gstin,
                email: linked_party_email,
            },
            _ => PartyDisplay::Unresolved {
                entered_name: document.capture.customer.name.clone(),
            },
        };
        Ok(Some(LoadedSaleDocument {
            document,
            party_display,
        }))
    }

    /// Reads one frozen sale revision exactly as stored; nothing is recomputed.
    pub fn load_sale_revision(
        &self,
        document_id: Uuid,
        revision: i64,
    ) -> Result<Option<SavedSaleDocument>, StorageError> {
        type RevisionRow = (
            Option<i64>,
            String,
            Option<String>,
            String,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let row: Option<RevisionRow> = self
            .connection
            .query_row(
                "SELECT parent_revision, capture_json, snapshot_json, issues_json, saved_at_ms,
                        actor_user_id, actor_display_name, device_id, device_display_name, client_ip
                 FROM sale_document_revisions
                 WHERE document_id = ?1 AND revision = ?2",
                params![document_id.to_string(), revision],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            parent_revision,
            capture_json,
            snapshot_json,
            issues_json,
            saved_at_ms,
            actor_user_id,
            actor_display_name,
            device_id,
            device_display_name,
            client_ip,
        )) = row
        else {
            return Ok(None);
        };
        sale_revision_from_parts(
            revision,
            parent_revision,
            capture_json,
            snapshot_json,
            issues_json,
            saved_at_ms,
            actor_user_id,
            actor_display_name,
            device_id,
            device_display_name,
            client_ip,
        )
        .map(Some)
    }

    /// Literal, case-insensitive sale search over the stored sale number,
    /// captured customer name/contact and current linked party name/phone.
    /// `%` and `_` are ordinary characters, not
    /// wildcards. Newest-updated first; `limit` is capped at
    /// [`super::MAX_SEARCH_LIMIT`].
    pub fn search_sale_documents(
        &self,
        fragment: &str,
        limit: usize,
    ) -> Result<Vec<SaleSearchResult>, StorageError> {
        self.search_sale_documents_filtered(fragment, limit, false)
    }

    /// Return-source lookup excludes never-completed drafts before applying the
    /// result limit, so recent drafts cannot hide older matching sale bills.
    pub fn search_completed_sale_documents(
        &self,
        fragment: &str,
        limit: usize,
    ) -> Result<Vec<SaleSearchResult>, StorageError> {
        self.search_sale_documents_filtered(fragment, limit, true)
    }

    fn search_sale_documents_filtered(
        &self,
        fragment: &str,
        limit: usize,
        completed_only: bool,
    ) -> Result<Vec<SaleSearchResult>, StorageError> {
        let pattern = format!("%{}%", escape_like(fragment.trim()));
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT) as i64;
        let mut statement = self.connection.prepare(
            "SELECT d.id, d.sale_number,
                    COALESCE(p.name, NULLIF(d.customer_name_text, '')),
                    d.bill_date, d.current_revision, d.saved_total,
                    d.current_completed_revision, d.payment_mode
             FROM sale_documents AS d
             LEFT JOIN parties AS p ON p.id = d.customer_party_id
             WHERE (d.sale_number COLLATE NOCASE LIKE ?1 ESCAPE '\\'
                  OR d.customer_name_text COLLATE NOCASE LIKE ?1 ESCAPE '\\'
                  OR d.customer_contact_text COLLATE NOCASE LIKE ?1 ESCAPE '\\'
                  OR COALESCE(p.name, '') COLLATE NOCASE LIKE ?1 ESCAPE '\\'
                  OR COALESCE(p.phone, '') COLLATE NOCASE LIKE ?1 ESCAPE '\\')
                AND (?3 = 0 OR d.current_completed_revision IS NOT NULL)
              ORDER BY d.updated_at_ms DESC, d.id
              LIMIT ?2",
        )?;
        let rows = statement.query_map(params![pattern, limit, completed_only], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<i64>>(6)?,
                row.get::<_, String>(7)?,
            ))
        })?;

        let mut results = Vec::new();
        for row in rows {
            let (
                id,
                sale_number,
                customer_name,
                bill_date,
                revision,
                saved_total,
                completed_revision,
                payment_mode,
            ) = row?;
            let document_id = Uuid::parse_str(&id).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            let status = if completed_revision == Some(revision) {
                "completed"
            } else if completed_revision.is_some() {
                "draft_after_completion"
            } else if saved_total.is_some() {
                "priced"
            } else {
                "incomplete"
            };
            results.push(SaleSearchResult {
                document_id,
                sale_number,
                customer_name,
                bill_date,
                payment_mode,
                status: status.to_owned(),
                revision,
                saved_total,
            });
        }
        Ok(results)
    }

    /// Frozen completion state of the last completed revision, or `None`
    /// while the document has never been completed.
    pub fn load_sale_completion_state(
        &self,
        document: Uuid,
    ) -> Result<Option<SaleCompletionState>, StorageError> {
        sale_completion_state(&self.connection, document)
    }

    /// Completes one sale bill in a single immediate transaction: appends the
    /// revision, posts stock, payments, the frozen completion state and the
    /// command receipt atomically. See [`Self::complete_sale_bill_in_tx`].
    pub fn complete_sale_bill(
        &mut self,
        request: CompleteSaleBill,
    ) -> Result<CompleteSaleReceipt, StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let receipt = Self::complete_sale_bill_in_tx(&transaction, request)?;
        transaction.commit()?;
        Ok(receipt)
    }

    /// The next auto sale number for the fiscal year of `bill_date`, without
    /// consuming it.
    ///
    /// This mirrors completion's allocation exactly: the same per-fiscal-year
    /// counter (`sale_number:25-26`), the same `JBH/YY-YY/NNNNN` formatting,
    /// and the same fallback to the current UTC date's fiscal year when the
    /// bill date is blank or unparseable. It only reads, so a UI can show the
    /// number while the operator types; a later blank-number completion
    /// allocates that same value unless another writer consumes it first.
    ///
    /// The internal quarter is never part of the returned string. Use
    /// [`Self::sale_fiscal_period`] when the UI needs the quarter tag.
    pub fn next_sale_number_preview(&self, bill_date: &str) -> Result<String, StorageError> {
        let period = sale_period_or_current(bill_date);
        let counter_name = sale_number_counter_name(period.start_year);
        let next: i64 = self
            .connection
            .query_row(
                "SELECT next_value FROM sale_sequence_counters WHERE counter_name = ?1",
                [counter_name.as_str()],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(1);
        sale_number::try_format_sale_number(period.start_year, next).map_err(|_| {
            StorageError::InvalidInput("sale number sequence exceeded 99999 for this fiscal year")
        })
    }

    /// Fiscal year start and internal quarter (`1..=4`) for a bill date.
    ///
    /// Returns `None` for blank or unparseable text. The quarter is metadata
    /// for filtering/display only; it must never be appended to a sale number
    /// or printed on an invoice.
    pub fn sale_fiscal_period(&self, bill_date: &str) -> Option<FiscalPeriod> {
        sale_period_for_bill_date(bill_date)
    }

    /// Shared completion seam: the caller owns the encompassing transaction,
    /// so sync apply can wrap catalog ensure + completion + seen marker
    /// atomically. Mirrors `complete_purchase_bill_in_tx` minus everything
    /// GST-specific, with three sale-specific behaviors:
    ///
    /// * a blank capture sale number is auto-allocated from the
    ///   per-fiscal-year `sale_number:<YY-YY>` counter row before the duplicate
    ///   check; a rolled-back completion returns the number, and a replayed
    ///   command returns the stored receipt (the idempotency canonical is the
    ///   raw pre-allocation request, so an unchanged retry with a blank number
    ///   replays);
    /// * the queued pending operation carries the *allocated* number (and the
    ///   normalized bill date), so every replica applies the same sale number
    ///   instead of allocating its own;
    /// * no party is ever created here: a linked `customer_party_id` must
    ///   already exist, and a walk-in sale stays party-less.
    pub(super) fn complete_sale_bill_in_tx(
        transaction: &Transaction<'_>,
        mut request: CompleteSaleBill,
    ) -> Result<CompleteSaleReceipt, StorageError> {
        super::commercial::guard_legacy_command_id(transaction, request.command_id)?;
        // Idempotency canonical is the raw incoming request: any mutation
        // (auto sale number, date normalization) happens after this point, so
        // an unchanged retry with a blank sale number replays the stored
        // receipt instead of allocating a second number.
        let canonical = serde_json::to_string(&request)?;
        let replay: Option<(String, String)> = transaction.query_row(
            "SELECT request_canonical, receipt_json FROM sale_completion_commands WHERE command_id = ?1",
            [request.command_id.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        if let Some((previous, receipt)) = replay {
            return if previous == canonical {
                Ok(serde_json::from_str(&receipt)?)
            } else {
                Err(StorageError::CommandReused {
                    command_id: request.command_id,
                })
            };
        }
        if transaction
            .query_row(
                "SELECT 1 FROM sale_commands WHERE command_id = ?1",
                [request.command_id.to_string()],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        {
            return Err(StorageError::CommandReused {
                command_id: request.command_id,
            });
        }
        super::commercial::guard_legacy_completion(
            transaction,
            crate::commercial::BillKey {
                kind: crate::commercial::BillKind::Sale,
                document_id: request.document_id,
            },
        )?;
        if request.command_id.is_nil()
            || request.document_id != request.capture.document_id
            || request.expected_revision < 0
            || request.expected_completed_revision < 0
        {
            return Err(sale_invalid("completion identity/revision is invalid"));
        }
        request.capture.validate()?;
        if let Some(date) = crate::purchase_date::normalize(&request.capture.bill_date)
            .map_err(|error| sale_invalid(format!("Bill date: {error}")))?
        {
            request.capture.bill_date = date;
        }
        let snapshot = compute_sale_calculation(&request.capture).map_err(|issues| {
            sale_invalid(
                issues
                    .iter()
                    .map(|issue| format!("{}: {}", issue.field, issue.message))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        })?;
        let current: Option<(i64, Option<i64>)> = transaction.query_row(
            "SELECT current_revision, current_completed_revision FROM sale_documents WHERE id = ?1",
            [request.document_id.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let actual_revision = current.map(|value| value.0).unwrap_or(0);
        let actual_completed = current.and_then(|value| value.1).unwrap_or(0);
        if actual_revision != request.expected_revision {
            return Err(StorageError::StaleRevision {
                document_id: request.document_id,
                expected_revision: request.expected_revision,
                current_revision: actual_revision,
            });
        }
        if actual_completed != request.expected_completed_revision {
            return Err(StorageError::StaleCompletion {
                expected_completed_revision: request.expected_completed_revision,
                current_completed_revision: actual_completed,
            });
        }
        // A party is linked or created only by an explicit user action; the
        // completion never mints one. A linked id must already exist, and a
        // walk-in capture stays party-less.
        if let Some(party_id) = request.capture.customer.party_id {
            ensure_party_exists(transaction, party_id)?;
        }
        for line in &request.capture.lines {
            let item = line.item_id.ok_or_else(|| {
                sale_invalid(format!(
                    "Item #{} ({}) is not linked; use Add item first or pick the catalog item for this row",
                    line.seq, line.item_name
                ))
            })?;
            ensure_item_exists(transaction, item)?;
        }
        // Auto-allocate the sale number when the capture text is blank. The
        // number is a fiscal-year invoice number (`JBH/YY-YY/NNNNN`) allocated
        // from a counter keyed by the bill date's fiscal year. The counter row
        // is seeded inside this transaction, so the allocation is rollback-safe
        // and replayed commands never consume a number. A blank/unparseable
        // bill date falls back to the current UTC date only for choosing the
        // fiscal year; the stored bill-date text is not rewritten.
        if request.capture.sale_number.trim().is_empty() {
            request.capture.sale_number =
                allocate_sale_number_in_tx(transaction, &request.capture.bill_date)?;
        }
        let duplicate_warnings = duplicate_sale_number_warnings(
            transaction,
            request.document_id,
            &request.capture.sale_number,
        )?;
        if !duplicate_warnings.is_empty() && !request.allow_duplicate_sale_number {
            return Err(StorageError::DuplicateInvoiceConfirmationRequired {
                warnings: duplicate_warnings,
            });
        }
        let old_state = sale_completion_state(transaction, request.document_id)?;
        let old_capture = if actual_completed > 0 {
            Some(load_sale_capture(
                transaction,
                request.document_id,
                actual_completed,
            )?)
        } else {
            None
        };
        let total = parse_decimal(&snapshot.bill.payable)?;
        let mut paid = Decimal::ZERO;
        let mut payment_ids = BTreeSet::new();
        let mut payments = request.payments.clone();
        for payment in &mut payments {
            if payment.payment_id.is_nil()
                || !payment_ids.insert(payment.payment_id)
                || payment.method.trim().is_empty()
            {
                return Err(sale_invalid(
                    "Payment IDs must be unique and each payment needs a method",
                ));
            }
            let amount = parse_money(&payment.amount)?;
            if amount <= Decimal::ZERO {
                return Err(sale_invalid(
                    "Payment amount must be greater than zero; remove the row to record unpaid",
                ));
            }
            paid = checked_add(paid, amount)?;
            payment.amount = canonical_text(amount);
            let owner: Option<String> = transaction
                .query_row(
                    "SELECT document_id FROM sale_payments WHERE payment_id = ?1",
                    [payment.payment_id.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            if owner.is_some_and(|owner| owner != request.document_id.to_string()) {
                return Err(sale_invalid("Payment belongs to another sale"));
            }
        }
        if paid > total {
            return Err(sale_invalid("Total paid cannot exceed bill payable"));
        }
        let balance = checked_sub(total, paid)?;
        let new_quantities = sale_quantities(&request.capture, &snapshot)?;
        let old_quantities = match (&old_capture, &old_state) {
            (Some(capture), Some(state)) => sale_quantities(capture, &state.snapshot)?,
            (None, None) => BTreeMap::new(),
            _ => {
                return Err(StorageError::CorruptDocument(
                    "completed revision/state mismatch",
                ));
            }
        };

        let now = now_ms();
        let appended = Self::save_sale_capture_in_tx(
            &transaction,
            SaveSaleCapture {
                command_id: request.command_id,
                expected_revision: request.expected_revision,
                capture: request.capture.clone(),
                attribution: request.attribution.clone(),
            },
        )?;
        let revision = appended.revision;
        let document = request.document_id.to_string();
        // Replace ONLY the just-appended audit group with last-completed-based changes.
        transaction.execute(
            "DELETE FROM sale_document_changes WHERE document_id = ?1 AND revision = ?2",
            params![document, revision],
        )?;
        for change in sale_document_changes(old_capture.as_ref(), &request.capture) {
            insert_sale_change(&transaction, request.document_id, revision, &change)?;
        }
        insert_sale_change(
            &transaction,
            request.document_id,
            revision,
            &SaleDocumentChange {
                scope: SaleChangeScope::Document,
                line_id: None,
                field: "base_completed_revision".into(),
                before: Some(actual_completed.to_string()),
                after: Some(revision.to_string()),
            },
        )?;
        let old_payments = old_state.as_ref().map(|state| &state.payments);
        if old_payments != Some(&payments) {
            insert_sale_change(
                &transaction,
                request.document_id,
                revision,
                &SaleDocumentChange {
                    scope: SaleChangeScope::Document,
                    line_id: None,
                    field: "payments".into(),
                    before: old_payments.map(serde_json::to_string).transpose()?,
                    after: Some(serde_json::to_string(&payments)?),
                },
            )?;
        }
        // Stock deltas: reverse the prior completed revision's sold
        // quantities, then subtract the current ones. Deltas are stored
        // NEGATIVE for sales so a re-completion applies only the difference.
        // Selling below zero stock is allowed and only warned about.
        let mut effects = Vec::new();
        let mut notices = Vec::new();
        let items: BTreeSet<Uuid> = old_quantities
            .keys()
            .chain(new_quantities.keys())
            .copied()
            .collect();
        for item in items {
            let delta = checked_sub(
                old_quantities.get(&item).copied().unwrap_or(Decimal::ZERO),
                new_quantities.get(&item).copied().unwrap_or(Decimal::ZERO),
            )?;
            if delta == Decimal::ZERO {
                continue;
            }
            let quantity = checked_add(sale_stock_quantity(&transaction, item)?, delta)?;
            transaction.execute("INSERT INTO item_stock(item_id, quantity, updated_at_ms) VALUES (?1,?2,?3)
                ON CONFLICT(item_id) DO UPDATE SET quantity=excluded.quantity, updated_at_ms=excluded.updated_at_ms", params![item.to_string(), canonical_text(quantity), now])?;
            transaction.execute("INSERT INTO sale_stock_movements(document_id,revision,item_id,quantity_delta) VALUES (?1,?2,?3,?4)", params![document,revision,item.to_string(),canonical_text(delta)])?;
            if quantity < Decimal::ZERO {
                notices.push(format!(
                    "Item {item} has negative stock {} after this sale",
                    canonical_text(quantity)
                ));
            }
            effects.push(StockEffect {
                item_id: item,
                quantity_delta: canonical_text(delta),
                quantity_after: canonical_text(quantity),
            });
        }
        // Bill-level payments replace the active set (void + reinsert),
        // mirroring purchase_payments exactly.
        transaction.execute("UPDATE sale_payments SET status='voided', updated_revision=?2 WHERE document_id=?1 AND status='active'", params![document,revision])?;
        for payment in &payments {
            transaction.execute("INSERT INTO sale_payments(payment_id,document_id,method,amount,reference,status,created_revision,updated_revision)
                VALUES (?1,?2,?3,?4,?5,'active',?6,?6) ON CONFLICT(payment_id) DO UPDATE SET
                method=excluded.method,amount=excluded.amount,reference=excluded.reference,status='active',updated_revision=excluded.updated_revision",
                params![payment.payment_id.to_string(),document,payment.method,payment.amount,payment.reference,revision])?;
        }
        // Sale completions update the item's selling-price default only when
        // a line's rate was explicitly entered; the highest sequence
        // containing a nonblank rate wins independently per item. MRP and HSN
        // are display/reference facts on sales and are never updated here.
        let mut ordered = request.capture.lines.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|line| line.seq);
        let mut defaults: BTreeMap<Uuid, Decimal> = BTreeMap::new();
        for line in ordered {
            if !line.selling_price.trim().is_empty() {
                defaults.insert(line.item_id.unwrap(), parse_decimal(&line.selling_price)?);
            }
        }
        for (item, value) in defaults {
            let after = canonical_text(value);
            // The item row always exists (ensured above); the default itself
            // may be NULL, so the closure reads an Option directly.
            let before: Option<String> = transaction.query_row(
                "SELECT default_selling_price FROM items WHERE id=?1",
                [item.to_string()],
                |row| row.get(0),
            )?;
            // Compare numerically so a canonical stored default ("140") and an
            // explicitly re-entered equivalent ("140.00") are not a change.
            let unchanged = before
                .as_deref()
                .and_then(|text| Decimal::from_str_exact(text.trim()).ok())
                .is_some_and(|stored| stored == value);
            if unchanged {
                continue;
            }
            transaction.execute("UPDATE items SET default_selling_price=?2,revision=revision+1,updated_at_ms=?3,updated_by_user_id=?4 WHERE id=?1",
                params![item.to_string(),after,now,request.attribution.user_id.map(|id| id.to_string())])?;
            insert_sale_change(
                &transaction,
                request.document_id,
                revision,
                &SaleDocumentChange {
                    scope: SaleChangeScope::Document,
                    line_id: None,
                    field: format!("item_defaults:{item}"),
                    before: before.clone(),
                    after: Some(after),
                },
            )?;
        }
        let state = SaleCompletionState {
            completed_revision: revision,
            completed_at_ms: now,
            snapshot: snapshot.clone(),
            total: canonical_text(total),
            paid: canonical_text(paid),
            balance: canonical_text(balance),
            accounting_status: "pending".into(),
            payments: payments.clone(),
        };
        transaction.execute("INSERT INTO sale_completions(document_id,revision,base_completed_revision,customer_party_id,sale_number,state_json,completed_at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![document,revision,if actual_completed == 0 { None } else { Some(actual_completed) },request.capture.customer.party_id.map(|id| id.to_string()),request.capture.sale_number.as_str(),serde_json::to_string(&state)?,now])?;
        transaction.execute(
            "UPDATE sale_documents SET current_completed_revision=?2 WHERE id=?1",
            params![document, revision],
        )?;
        let receipt = CompleteSaleReceipt {
            command_id: request.command_id,
            document_id: request.document_id,
            revision,
            parent_revision: appended.parent_revision,
            completed_revision: revision,
            total: state.total,
            paid: state.paid,
            balance: state.balance,
            accounting_status: state.accounting_status,
            snapshot,
            payments,
            duplicate_sale_number_warnings: duplicate_warnings,
            warnings: notices,
            stock_effects: effects,
            sale_number: request.capture.sale_number.clone(),
            local_sequence: appended.local_sequence,
            // No party is created by the completion itself, so this is always
            // false from this seam; remote replicas create parties in the
            // catalog-ensure step, not in the completion.
            customer_party_id: request.capture.customer.party_id,
            customer_created: false,
        };
        let receipt_json = serde_json::to_string(&receipt)?;
        transaction.execute("INSERT INTO sale_completion_commands(command_id,document_id,request_canonical,receipt_json,created_at_ms) VALUES (?1,?2,?3,?4,?5)",params![request.command_id.to_string(),document,canonical.as_str(),receipt_json.as_str(),now])?;
        // The queued payload carries the allocated sale number and the
        // normalized bill date so every replica applies the same sale number
        // rather than allocating its own; the idempotency canonical above
        // stays the raw pre-allocation request for unchanged retries.
        let applied_request = serde_json::to_string(&request)?;
        transaction.execute("UPDATE sale_pending_operations SET operation_kind=?2,schema_marker=?5,request_json=?3,result_json=?4 WHERE command_id=?1",
            params![request.command_id.to_string(),if actual_completed==0 {"complete"} else {"completed_edit"},applied_request.as_str(),receipt_json.as_str(),SALE_COMPLETION_PENDING_OPERATION_SCHEMA])?;
        Ok(receipt)
    }
}

// ---------------------------------------------------------------------------
// Save helpers
// ---------------------------------------------------------------------------

/// Counter key for one fiscal year, for example `sale_number:25-26`.
fn sale_number_counter_name(fiscal_year_start: i32) -> String {
    format!(
        "{SALE_NUMBER_COUNTER_PREFIX}{}",
        sale_number::fiscal_year_label(fiscal_year_start)
    )
}

/// Fiscal period (year start + internal quarter) for stored bill-date text.
/// `None` when the text is blank or not a real calendar date.
fn sale_period_for_bill_date(raw: &str) -> Option<FiscalPeriod> {
    crate::purchase_date::parse_day_first(raw)
        .ok()
        .map(sale_number::fiscal_period)
}

/// Bill-date period with a documented fallback to the current UTC date when the
/// text is blank or unparseable. Allocation/preview only; the stored bill-date
/// text itself is never rewritten here.
fn sale_period_or_current(raw: &str) -> FiscalPeriod {
    sale_period_for_bill_date(raw).unwrap_or_else(|| {
        sale_number::fiscal_period(sale_number::civil_date_from_unix_millis(now_ms()))
    })
}

/// Allocate the next sale number for the bill date's fiscal year inside the
/// caller's transaction. The counter row is seeded lazily, so a rolled-back
/// completion leaves no row and no consumed number behind. Replayed commands
/// return their stored receipt before this function is reached.
fn allocate_sale_number_in_tx(
    transaction: &Transaction<'_>,
    bill_date: &str,
) -> Result<String, StorageError> {
    let period = sale_period_or_current(bill_date);
    let counter_name = sale_number_counter_name(period.start_year);
    transaction.execute(
        "INSERT INTO sale_sequence_counters(counter_name, next_value) VALUES (?1, 1)
         ON CONFLICT(counter_name) DO NOTHING",
        [counter_name.as_str()],
    )?;
    let next: i64 = transaction.query_row(
        "SELECT next_value FROM sale_sequence_counters WHERE counter_name = ?1",
        [counter_name.as_str()],
        |row| row.get(0),
    )?;
    let formatted = sale_number::try_format_sale_number(period.start_year, next).map_err(|_| {
        StorageError::InvalidInput("sale number sequence exceeded 99999 for this fiscal year")
    })?;
    transaction.execute(
        "UPDATE sale_sequence_counters SET next_value = next_value + 1
         WHERE counter_name = ?1",
        [counter_name.as_str()],
    )?;
    Ok(formatted)
}

/// Decode one stored sale capture. Used for the parent-revision diff so the
/// recorded changes compare raw entered text across revisions.
pub(super) fn load_sale_capture(
    connection: &Connection,
    document_id: Uuid,
    revision: i64,
) -> Result<SaleCapture, StorageError> {
    let capture_json: Option<String> = connection
        .query_row(
            "SELECT capture_json FROM sale_document_revisions
             WHERE document_id = ?1 AND revision = ?2",
            params![document_id.to_string(), revision],
            |row| row.get(0),
        )
        .optional()?;
    let capture_json = capture_json.ok_or(StorageError::CorruptDocument(
        "parent revision capture is missing",
    ))?;
    serde_json::from_str(&capture_json)
        .map_err(|_| StorageError::CorruptDocument("parent revision capture is not valid JSON"))
}

pub(super) fn insert_sale_change(
    connection: &Connection,
    document_id: Uuid,
    revision: i64,
    change: &SaleDocumentChange,
) -> Result<(), StorageError> {
    connection.execute(
        "INSERT INTO sale_document_changes
            (document_id, revision, scope, line_id, field, before_value, after_value)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            document_id.to_string(),
            revision,
            change.scope.as_key(),
            change.line_id.map(|id| id.to_string()),
            change.field.as_str(),
            change.before.as_deref(),
            change.after.as_deref(),
        ],
    )?;
    Ok(())
}

/// Rebuild one stored sale revision from raw columns. Shared by the
/// single-revision read and the current-document read so both decode
/// identically.
#[allow(clippy::too_many_arguments)]
pub(super) fn sale_revision_from_parts(
    revision: i64,
    parent_revision: Option<i64>,
    capture_json: String,
    snapshot_json: Option<String>,
    issues_json: String,
    saved_at_ms: i64,
    actor_user_id: Option<String>,
    actor_display_name: Option<String>,
    device_id: Option<String>,
    device_display_name: Option<String>,
    client_ip: Option<String>,
) -> Result<SavedSaleDocument, StorageError> {
    let capture: SaleCapture = serde_json::from_str(&capture_json)
        .map_err(|_| StorageError::CorruptDocument("capture is not valid JSON"))?;
    let calculation: Option<SaleCalculationSnapshot> = match &snapshot_json {
        Some(json) => Some(
            serde_json::from_str(json)
                .map_err(|_| StorageError::CorruptDocument("snapshot is not valid JSON"))?,
        ),
        None => None,
    };
    let issues: Vec<CompletenessIssue> = serde_json::from_str(&issues_json)
        .map_err(|_| StorageError::CorruptDocument("issues are not valid JSON"))?;
    let attribution = AttributionSnapshot {
        user_id: parse_optional_uuid(actor_user_id)?,
        user_display_name: actor_display_name,
        device_id: parse_optional_uuid(device_id)?,
        device_display_name,
        client_ip,
    };
    Ok(SavedSaleDocument {
        capture,
        calculation,
        issues,
        revision,
        parent_revision,
        attribution,
        saved_at_ms,
    })
}

// ---------------------------------------------------------------------------
// Completion helpers (mirror src/storage/completion.rs minus GST)
// ---------------------------------------------------------------------------

fn sale_invalid(message: impl Into<String>) -> StorageError {
    StorageError::CompletionValidation(message.into())
}

fn parse_decimal(raw: &str) -> Result<Decimal, StorageError> {
    Decimal::from_str_exact(raw.trim()).map_err(|_| sale_invalid("invalid exact decimal"))
}

fn checked_add(a: Decimal, b: Decimal) -> Result<Decimal, StorageError> {
    a.checked_add(b)
        .ok_or_else(|| sale_invalid("amount or quantity overflow"))
}

fn checked_sub(a: Decimal, b: Decimal) -> Result<Decimal, StorageError> {
    a.checked_sub(b)
        .ok_or_else(|| sale_invalid("amount or quantity overflow"))
}

/// Canonical decimal text: normalized (no trailing zeros) and exactly
/// round-trippable.
fn canonical_text(value: Decimal) -> String {
    value.normalize().to_string()
}

fn parse_money(raw: &str) -> Result<Decimal, StorageError> {
    let raw = raw.trim();
    if raw.is_empty()
        || !raw
            .bytes()
            .all(|ch| ch.is_ascii_digit() || ch == b'.' || ch == b'+')
    {
        return Err(sale_invalid("payment must be a nonnegative rupee amount"));
    }
    let value = parse_decimal(raw)?;
    if value < Decimal::ZERO || value.scale() > 2 {
        return Err(sale_invalid(
            "payment must be nonnegative with at most two decimals",
        ));
    }
    Ok(value)
}

/// Frozen completion state of the last completed revision, decoded from the
/// stored JSON only. `None` while the document has never been completed.
fn sale_completion_state(
    connection: &Connection,
    document: Uuid,
) -> Result<Option<SaleCompletionState>, StorageError> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT c.state_json FROM sale_documents d JOIN sale_completions c
         ON c.document_id = d.id AND c.revision = d.current_completed_revision WHERE d.id = ?1",
            [document.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(StorageError::from))
        .transpose()
}

/// Per-item sold quantities from the capture and its frozen snapshot. Every
/// line must be linked to a catalog item; the frozen quantity text is the
/// source of truth, never recomputed.
fn sale_quantities(
    capture: &SaleCapture,
    snapshot: &SaleCalculationSnapshot,
) -> Result<BTreeMap<Uuid, Decimal>, StorageError> {
    let mut result = BTreeMap::new();
    for line in &capture.lines {
        let item = line.item_id.ok_or_else(|| {
            sale_invalid(format!(
                "Item #{} ({}) must be linked to the catalog; use Add item first or pick the catalog item for this row",
                line.seq, line.item_name
            ))
        })?;
        let frozen = snapshot
            .lines
            .iter()
            .find(|value| value.line_id == line.line_id)
            .ok_or(StorageError::CorruptDocument(
                "frozen line quantity is missing",
            ))?;
        let total = checked_add(
            result.get(&item).copied().unwrap_or(Decimal::ZERO),
            parse_decimal(&frozen.quantity)?,
        )?;
        result.insert(item, total);
    }
    Ok(result)
}

fn sale_stock_quantity(connection: &Connection, item: Uuid) -> Result<Decimal, StorageError> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT quantity FROM item_stock WHERE item_id = ?1",
            [item.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    raw.as_deref()
        .map(parse_decimal)
        .transpose()
        .map(|value| value.unwrap_or(Decimal::ZERO))
}

/// Advisory duplicate sale-number warnings, mirroring the purchase
/// duplicate-invoice check over the typed document table (sales have no
/// legacy table). Both the stored value and the query are trimmed before the
/// case-insensitive comparison, while the raw capture keeps its original
/// text; blank numbers never warn.
fn duplicate_sale_number_warnings(
    connection: &Connection,
    document_id: Uuid,
    sale_number: &str,
) -> Result<Vec<String>, StorageError> {
    let sale_number = sale_number.trim();
    if sale_number.is_empty() {
        return Ok(Vec::new());
    }
    let total: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sale_documents
         WHERE id <> ?1 AND trim(sale_number) <> ''
           AND trim(sale_number) = ?2 COLLATE NOCASE",
        params![document_id.to_string(), sale_number],
        |row| row.get(0),
    )?;
    if total == 0 {
        return Ok(Vec::new());
    }
    Ok(vec![format!(
        "{total} other saved sale(s) already use sale number {sale_number:?}; duplicates are allowed but may need review"
    )])
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::purchase_completion::CompletePurchaseBill;
    use crate::purchase_document::IdentityResolution;
    use crate::purchase_document::capture_from_ui_snapshot as capture_purchase_from_ui_snapshot;
    use crate::sale_completion::SalePaymentInput;
    use crate::sale_document::capture_from_ui_snapshot;
    use rusqlite::params;
    use serde_json::json;
    use uuid::Uuid;

    fn sale_fixture(document_id: Uuid, sale_number: &str, customer: &str) -> SaleCapture {
        let snapshot = json!({
            "customer": {
                "customer_name": customer,
                "sale_number": sale_number,
                "bill_date": "10/12/2026",
                "payment_mode": "cash"
            },
            "bill": {
                "discount_mode": "percent",
                "discount_value": "0",
                "freight": "0",
                "roundoff": ""
            },
            "lines": [{
                "seq": 1,
                "barcode": "BC-1",
                "item_name": "Class 8 Mathematics",
                "group": "books",
                "qty": "2",
                "rate": "100",
                "discount_mode": "percent",
                "discount_value": "0",
                "mrp": "150"
            }]
        });
        capture_from_ui_snapshot(document_id, &snapshot).unwrap()
    }

    fn sale_request(capture: SaleCapture, expected_revision: i64) -> SaveSaleCapture {
        SaveSaleCapture {
            command_id: Uuid::new_v4(),
            expected_revision,
            capture,
            attribution: PurchaseAttribution {
                user_id: None,
                device_id: None,
                client_ip: None,
            },
        }
    }

    fn scalar_i64(store: &LocalStore, sql: &str) -> i64 {
        store
            .connection
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn sale_draft_round_trip_preserves_every_raw_and_derived_value() {
        let mut store = LocalStore::in_memory().unwrap();
        let document_id = Uuid::new_v4();

        let receipt = store
            .save_sale_capture(sale_request(
                sale_fixture(document_id, "S-1001", "North Books"),
                0,
            ))
            .unwrap();
        assert_eq!(receipt.revision, 1);
        assert_eq!(receipt.parent_revision, None);
        assert_eq!(receipt.local_sequence, 1);
        assert!(receipt.issues.is_empty());
        assert_eq!(receipt.document_id, document_id);

        // Raw text is stored raw, including the payment mode key.
        let (stored_number, stored_mode, saved_total): (String, String, Option<String>) = store
            .connection
            .query_row(
                "SELECT sale_number, payment_mode, saved_total
                 FROM sale_documents WHERE id = ?1",
                [document_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(stored_number, "S-1001");
        assert_eq!(stored_mode, "cash");
        assert_eq!(saved_total.as_deref(), Some("200"));

        let loaded = store
            .load_sale_document(document_id)
            .unwrap()
            .expect("document should load");
        assert_eq!(loaded.document.revision, 1);
        assert_eq!(loaded.document.parent_revision, None);
        assert_eq!(
            loaded.document.capture,
            sale_fixture(document_id, "S-1001", "North Books")
        );
        assert_eq!(
            loaded.party_display,
            PartyDisplay::Unresolved {
                entered_name: "North Books".to_owned()
            }
        );
        let calculation = loaded.document.calculation.as_ref().expect("priced draft");
        assert_eq!(calculation.bill.items_total, "200");
        assert_eq!(calculation.bill.payable, "200");
        assert_eq!(calculation.bill.item_gst, "0", "sales never compute GST");
        assert_eq!(calculation.lines[0].total, "200");
        assert!(loaded.document.issues.is_empty());
        assert!(loaded.document.attribution.user_id.is_none());
        assert!(loaded.document.attribution.client_ip.is_none());

        // Reading a single stored revision returns the identical value.
        assert_eq!(
            store.load_sale_revision(document_id, 1).unwrap().unwrap(),
            loaded.document
        );
        assert!(store.load_sale_revision(document_id, 2).unwrap().is_none());
        assert!(store.load_sale_document(Uuid::new_v4()).unwrap().is_none());
    }

    #[test]
    fn sale_linked_customer_shows_live_party_and_unlinked_stays_text() {
        let mut store = LocalStore::in_memory().unwrap();
        let party_id = store
            .create_party(
                "North Books",
                Some("MG Road"),
                Some("9876543210"),
                Some("29AAAAA0000A1Z5"),
                Some("sales@north.test"),
                super::super::AuditActor::default(),
            )
            .unwrap();

        let document_id = Uuid::new_v4();
        let mut linked = sale_fixture(document_id, "S-2001", "North Books");
        linked.customer.party_id = Some(party_id);
        store.save_sale_capture(sale_request(linked, 0)).unwrap();

        let loaded = store.load_sale_document(document_id).unwrap().unwrap();
        assert_eq!(
            loaded.party_display,
            PartyDisplay::Linked {
                party_id,
                name: "North Books".to_owned(),
                address: Some("MG Road".to_owned()),
                phone: Some("9876543210".to_owned()),
                gstin: Some("29AAAAA0000A1Z5".to_owned()),
                email: Some("sales@north.test".to_owned()),
            }
        );

        // The party row stays a live reference: editing it changes the
        // display, never the frozen capture text.
        store
            .connection
            .execute(
                "UPDATE parties SET name = 'North Books Renamed', address = 'New Address'
                 WHERE id = ?1",
                params![party_id.to_string()],
            )
            .unwrap();
        let reloaded = store.load_sale_document(document_id).unwrap().unwrap();
        match reloaded.party_display {
            PartyDisplay::Linked { name, address, .. } => {
                assert_eq!(name, "North Books Renamed");
                assert_eq!(address.as_deref(), Some("New Address"));
            }
            other => panic!("expected linked display, got {other:?}"),
        }
        assert_eq!(reloaded.document.capture.customer.name, "North Books");

        // A typed name that matches an existing party is never merged: with
        // no explicit link the display stays unresolved raw text.
        store
            .create_party(
                "Walk-in Customer",
                None,
                None,
                None,
                None,
                super::super::AuditActor::default(),
            )
            .unwrap();
        let walk_in_id = Uuid::new_v4();
        store
            .save_sale_capture(sale_request(
                sale_fixture(walk_in_id, "S-2002", "Walk-in Customer"),
                0,
            ))
            .unwrap();
        let walk_in = store.load_sale_document(walk_in_id).unwrap().unwrap();
        assert!(matches!(
            walk_in.party_display,
            PartyDisplay::Unresolved { .. }
        ));
        assert_eq!(
            walk_in.party_display,
            PartyDisplay::Unresolved {
                entered_name: "Walk-in Customer".to_owned()
            }
        );
    }

    #[test]
    fn sale_edit_appends_revision_and_records_changes() {
        let mut store = LocalStore::in_memory().unwrap();
        let document_id = Uuid::new_v4();
        store
            .save_sale_capture(sale_request(
                sale_fixture(document_id, "S-1", "North Books"),
                0,
            ))
            .unwrap();

        let mut edit = sale_fixture(document_id, "S-2", "South Books");
        edit.lines[0].quantity = "3".to_owned();
        let receipt = store
            .save_sale_capture(sale_request(edit.clone(), 1))
            .unwrap();
        assert_eq!(receipt.revision, 2);
        assert_eq!(receipt.parent_revision, Some(1));

        let line_id = edit.lines[0].line_id;
        let changes: Vec<(String, String, Option<String>)> = store
            .connection
            .prepare(
                "SELECT scope, field, line_id FROM sale_document_changes
                 WHERE document_id = ?1 AND revision = ?2 ORDER BY change_id",
            )
            .unwrap()
            .query_map(params![document_id.to_string(), 2], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            changes,
            vec![
                ("document".to_owned(), "sale_number".to_owned(), None),
                ("customer".to_owned(), "name".to_owned(), None),
                (
                    "line".to_owned(),
                    "quantity".to_owned(),
                    Some(line_id.to_string())
                ),
            ]
        );

        // A create records every populated field (None -> Some) plus the
        // added line, mirroring the purchase create diff semantics.
        let created_changes: Vec<(String, String)> = store
            .connection
            .prepare(
                "SELECT scope, field FROM sale_document_changes
                 WHERE document_id = ?1 AND revision = ?2 ORDER BY change_id",
            )
            .unwrap()
            .query_map(params![document_id.to_string(), 1], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            created_changes,
            vec![
                ("document".to_owned(), "sale_number".to_owned()),
                ("document".to_owned(), "bill_date".to_owned()),
                ("document".to_owned(), "payment_mode".to_owned()),
                ("customer".to_owned(), "name".to_owned()),
                ("customer".to_owned(), "contact".to_owned()),
                ("customer".to_owned(), "address".to_owned()),
                ("customer".to_owned(), "gstin".to_owned()),
                ("customer".to_owned(), "email".to_owned()),
                ("adjustment".to_owned(), "discount_mode".to_owned()),
                ("adjustment".to_owned(), "discount_value".to_owned()),
                ("adjustment".to_owned(), "freight".to_owned()),
                ("adjustment".to_owned(), "roundoff".to_owned()),
                ("line".to_owned(), "line_added".to_owned()),
            ]
        );

        // The revision chain is immutable: revision 1 keeps its raw values,
        // revision 2 carries the parent link and the edited capture.
        let first = store.load_sale_revision(document_id, 1).unwrap().unwrap();
        assert_eq!(first.capture.sale_number, "S-1");
        assert_eq!(first.capture.lines[0].quantity, "2");
        let second = store.load_sale_revision(document_id, 2).unwrap().unwrap();
        assert_eq!(second.parent_revision, Some(1));
        assert_eq!(second.capture.sale_number, "S-2");
        assert_eq!(second.capture.customer.name, "South Books");
        assert_eq!(second.capture.lines[0].quantity, "3");
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_document_revisions"),
            2
        );
        assert_eq!(
            scalar_i64(
                &store,
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_operation'"
            ),
            3
        );
    }

    #[test]
    fn sale_same_command_replay_is_idempotent_and_changed_payload_rejected() {
        let mut store = LocalStore::in_memory().unwrap();
        let document_id = Uuid::new_v4();
        let command_id = Uuid::new_v4();

        let mut first_request =
            sale_request(sale_fixture(document_id, "S-REPLAY", "North Books"), 0);
        first_request.command_id = command_id;
        let first = store
            .save_sale_capture(first_request.clone())
            .expect("first save should succeed");

        let replay = store
            .save_sale_capture(first_request)
            .expect("identical replay should return the original receipt");
        assert_eq!(first, replay);

        assert_eq!(scalar_i64(&store, "SELECT COUNT(*) FROM sale_documents"), 1);
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_document_revisions"),
            1,
            "exactly one revision"
        );
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_commands"),
            1,
            "exactly one command row"
        );
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_pending_operations"),
            1,
            "exactly one pending operation"
        );
        assert_eq!(
            scalar_i64(
                &store,
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_operation'"
            ),
            2,
            "replay must not allocate a second sequence"
        );

        let mut changed = sale_request(sale_fixture(document_id, "S-CHANGED", "North Books"), 0);
        changed.command_id = command_id;
        match store.save_sale_capture(changed) {
            Err(StorageError::CommandReused {
                command_id: rejected,
            }) => assert_eq!(rejected, command_id),
            other => panic!("expected CommandReused, got {other:?}"),
        }
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_document_revisions"),
            1,
            "rejected command must not change any state"
        );

        // The same command key scoped to a different document is also
        // rejected, so the key is never silently reused across documents.
        let other_document = Uuid::new_v4();
        let mut cross_document =
            sale_request(sale_fixture(other_document, "S-OTHER", "North Books"), 0);
        cross_document.command_id = command_id;
        match store.save_sale_capture(cross_document) {
            Err(StorageError::CommandReused {
                command_id: rejected,
            }) => assert_eq!(rejected, command_id),
            other => panic!("expected CommandReused across documents, got {other:?}"),
        }
        assert!(store.load_sale_document(other_document).unwrap().is_none());
    }

    #[test]
    fn sale_stale_revision_error_carries_current_revision() {
        let mut store = LocalStore::in_memory().unwrap();
        let document_id = Uuid::new_v4();

        match store.save_sale_capture(sale_request(
            sale_fixture(document_id, "S-STALE", "North Books"),
            5,
        )) {
            Err(StorageError::DocumentNotFound(message)) => {
                assert_eq!(message, "sale document was not found")
            }
            other => panic!("expected DocumentNotFound, got {other:?}"),
        }

        store
            .save_sale_capture(sale_request(
                sale_fixture(document_id, "S-STALE", "North Books"),
                0,
            ))
            .unwrap();

        // A second create attempt is stale, and the error carries the current
        // revision so the caller can recover.
        match store.save_sale_capture(sale_request(
            sale_fixture(document_id, "S-STALE", "North Books"),
            0,
        )) {
            Err(StorageError::StaleRevision {
                document_id: reported,
                expected_revision: 0,
                current_revision: 1,
            }) => assert_eq!(reported, document_id),
            other => panic!("expected stale create rejection, got {other:?}"),
        }

        let mut edit = sale_fixture(document_id, "S-STALE", "North Books");
        edit.lines[0].quantity = "4".to_owned();
        store.save_sale_capture(sale_request(edit, 1)).unwrap();

        match store.save_sale_capture(sale_request(
            sale_fixture(document_id, "S-STALE", "North Books"),
            1,
        )) {
            Err(StorageError::StaleRevision {
                expected_revision: 1,
                current_revision: 2,
                ..
            }) => {}
            other => panic!("expected stale edit rejection, got {other:?}"),
        }

        // Invalid identity inputs are named before any state is touched.
        let mut nil_command = sale_request(sale_fixture(Uuid::new_v4(), "S-NIL", "North Books"), 0);
        nil_command.command_id = Uuid::nil();
        assert!(matches!(
            store.save_sale_capture(nil_command),
            Err(StorageError::InvalidInput("command id is required"))
        ));
        let negative = sale_request(sale_fixture(Uuid::new_v4(), "S-NEG", "North Books"), -1);
        assert!(matches!(
            store.save_sale_capture(negative),
            Err(StorageError::InvalidInput(
                "expected revision cannot be negative"
            ))
        ));

        // Only the two successful saves advanced the sequence.
        assert_eq!(
            scalar_i64(
                &store,
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_operation'"
            ),
            3
        );
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_document_revisions"),
            2
        );
    }

    #[test]
    fn sale_search_is_literal_case_insensitive_over_number_and_customer() {
        let mut store = LocalStore::in_memory().unwrap();
        let with_specials = Uuid::new_v4();
        let plain = Uuid::new_v4();
        let linked = Uuid::new_v4();
        let backslashed = Uuid::new_v4();

        store
            .save_sale_capture(sale_request(
                sale_fixture(with_specials, "AB%_12", "North Books"),
                0,
            ))
            .unwrap();
        store
            .save_sale_capture(sale_request(
                sale_fixture(plain, "ZZ-100", "South Books Store"),
                0,
            ))
            .unwrap();

        let party_id = store
            .create_party(
                "Zebra Traders",
                None,
                None,
                None,
                None,
                super::super::AuditActor::default(),
            )
            .unwrap();
        let mut linked_capture = sale_fixture(linked, "S-LINK", "Original customer");
        linked_capture.customer.contact = "9876543210".into();
        linked_capture.customer.party_id = Some(party_id);
        store
            .save_sale_capture(sale_request(linked_capture, 0))
            .unwrap();

        store
            .save_sale_capture(sale_request(
                sale_fixture(backslashed, "A\\B", "Delta Traders"),
                0,
            ))
            .unwrap();

        // `%` and `_` are literal characters, not wildcards.
        let percent = store.search_sale_documents("%", 10).unwrap();
        assert_eq!(percent.len(), 1);
        assert_eq!(percent[0].document_id, with_specials);
        assert_eq!(percent[0].sale_number, "AB%_12");
        assert_eq!(percent[0].status, "priced");

        let underscore = store.search_sale_documents("_", 10).unwrap();
        assert_eq!(underscore.len(), 1);
        assert_eq!(underscore[0].document_id, with_specials);

        // Case-insensitive literals over both number and customer text.
        let lower = store.search_sale_documents("ab", 10).unwrap();
        assert_eq!(lower.len(), 1);
        assert_eq!(lower[0].document_id, with_specials);
        let upper = store.search_sale_documents("zz", 10).unwrap();
        assert_eq!(upper.len(), 1);
        assert_eq!(upper[0].document_id, plain);
        let customer_fragment = store.search_sale_documents("south", 10).unwrap();
        assert_eq!(customer_fragment.len(), 1);
        assert_eq!(customer_fragment[0].document_id, plain);
        assert_eq!(
            customer_fragment[0].customer_name.as_deref(),
            Some("South Books Store")
        );

        // A linked customer matches on the live party name.
        let live_party = store.search_sale_documents("zebra", 10).unwrap();
        assert_eq!(live_party.len(), 1);
        assert_eq!(live_party[0].document_id, linked);

        // Captured identity remains searchable after live master details change.
        store
            .connection
            .execute(
                "UPDATE parties SET phone = ?1 WHERE id = ?2",
                params!["9123456789", party_id.to_string()],
            )
            .unwrap();
        for query in ["original customer", "9876543210", "9123456789"] {
            let rows = store.search_sale_documents(query, 10).unwrap();
            assert_eq!(rows.len(), 1, "query {query}");
            assert_eq!(rows[0].document_id, linked);
        }
        // Literal wildcard escaping also applies to contacts.
        assert!(store.search_sale_documents("987%", 10).unwrap().is_empty());

        // A fragment matching several customers returns all of them.
        let both = store.search_sale_documents("books", 10).unwrap();
        assert_eq!(both.len(), 2);
        assert!(both.iter().any(|row| row.document_id == with_specials));
        assert!(both.iter().any(|row| row.document_id == plain));

        // The escape character itself is matched literally.
        let escape = store.search_sale_documents("\\", 10).unwrap();
        assert_eq!(escape.len(), 1);
        assert_eq!(escape[0].document_id, backslashed);
        let escaped_pair = store.search_sale_documents("a\\b", 10).unwrap();
        assert_eq!(escaped_pair.len(), 1);
        assert_eq!(escaped_pair[0].document_id, backslashed);

        // A blank fragment matches everything; the limit is respected.
        let all = store.search_sale_documents("", 10).unwrap();
        assert_eq!(all.len(), 4);
        let limited = store.search_sale_documents("", 1).unwrap();
        assert_eq!(limited.len(), 1);
        let clamped = store.search_sale_documents("traders", 500).unwrap();
        assert_eq!(clamped.len(), 2);

        assert!(
            store
                .search_sale_documents("nomatch", 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn sale_drafts_never_touch_item_stock_or_completion_facts() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = Uuid::new_v4();
        store
            .connection
            .execute(
                "INSERT INTO items (id, name, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, 1, 1)",
                params![item_id.to_string(), "Class 8 Mathematics"],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO item_stock (item_id, quantity, updated_at_ms)
                 VALUES (?1, '7', 1)",
                params![item_id.to_string()],
            )
            .unwrap();

        let document_id = Uuid::new_v4();
        let mut capture = sale_fixture(document_id, "S-STOCK", "North Books");
        capture.lines[0].item_id = Some(item_id);
        capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
        capture.lines[0].quantity = "3".to_owned();
        capture.lines[0].selling_price = "50".to_owned();
        store.save_sale_capture(sale_request(capture, 0)).unwrap();

        // The draft is priced for display, but completion is the only point
        // where stock changes: every fact table stays empty.
        let (quantity,): (String,) = store
            .connection
            .query_row(
                "SELECT quantity FROM item_stock WHERE item_id = ?1",
                params![item_id.to_string()],
                |row| Ok((row.get(0)?,)),
            )
            .unwrap();
        assert_eq!(quantity, "7", "drafts must not change item_stock");
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_stock_movements"),
            0
        );
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_completions"),
            0
        );
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_completion_commands"),
            0
        );
        assert_eq!(scalar_i64(&store, "SELECT COUNT(*) FROM sale_payments"), 0);
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM item_stock"),
            1,
            "no new stock rows appear"
        );

        let (completed_revision, saved_total): (Option<i64>, Option<String>) = store
            .connection
            .query_row(
                "SELECT current_completed_revision, saved_total
                 FROM sale_documents WHERE id = ?1",
                [document_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(completed_revision, None);
        assert_eq!(saved_total.as_deref(), Some("150"));

        // Drafts never update item defaults; that is a completion behavior.
        let default_price: Option<String> = store
            .connection
            .query_row(
                "SELECT default_selling_price FROM items WHERE id = ?1",
                params![item_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(default_price, None);
    }

    #[test]
    fn sale_blank_and_duplicate_sale_numbers_are_legal_on_drafts() {
        let mut store = LocalStore::in_memory().unwrap();

        // Blank sale numbers are legal drafts, and several drafts may sit
        // blank at once.
        let blank_one = Uuid::new_v4();
        let blank_two = Uuid::new_v4();
        store
            .save_sale_capture(sale_request(sale_fixture(blank_one, "", "North Books"), 0))
            .unwrap();
        store
            .save_sale_capture(sale_request(sale_fixture(blank_two, "", "South Books"), 0))
            .unwrap();

        // Non-blank numbers are stored raw, whitespace included.
        let spaced = Uuid::new_v4();
        store
            .save_sale_capture(sale_request(
                sale_fixture(spaced, " S-2 ", "North Books"),
                0,
            ))
            .unwrap();
        let stored_raw: String = store
            .connection
            .query_row(
                "SELECT sale_number FROM sale_documents WHERE id = ?1",
                [spaced.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_raw, " S-2 ");
        let loaded = store.load_sale_document(spaced).unwrap().unwrap();
        assert_eq!(loaded.document.capture.sale_number, " S-2 ");

        // A repeated sale number never blocks a draft save and carries no
        // draft-side warning: duplicate handling belongs to the completion
        // flow.
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        store
            .save_sale_capture(sale_request(sale_fixture(first, "S-DUP", "North Books"), 0))
            .unwrap();
        store
            .save_sale_capture(sale_request(
                sale_fixture(second, "S-DUP", "South Books"),
                0,
            ))
            .unwrap();

        let duplicates: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sale_documents WHERE sale_number = 'S-DUP'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(duplicates, 2, "repeated numbers coexist as plain text");
        assert!(store.load_sale_document(first).unwrap().is_some());
        assert!(store.load_sale_document(second).unwrap().is_some());
    }

    #[test]
    fn sale_attribution_is_registered_and_recorded_honestly() {
        let mut store = LocalStore::in_memory().unwrap();
        let actor_id = Uuid::new_v4();
        let device_id = Uuid::new_v4();

        // An unregistered actor/device id is rejected: attribution rows are
        // foreign keys, and a registered actor is still not proof of
        // authentication — only honest bookkeeping.
        let mut unregistered =
            sale_request(sale_fixture(Uuid::new_v4(), "S-ATTR", "North Books"), 0);
        unregistered.attribution = PurchaseAttribution {
            user_id: Some(actor_id),
            device_id: Some(device_id),
            client_ip: Some("10.0.0.5".to_owned()),
        };
        match store.save_sale_capture(unregistered) {
            Err(StorageError::UnknownLinkedIdentity { kind: "actor", .. }) => {}
            other => panic!("expected unknown actor rejection, got {other:?}"),
        }

        store
            .register_purchase_actor(actor_id, "alice", "Alice")
            .unwrap();
        store
            .register_purchase_device(device_id, "Front Counter")
            .unwrap();

        let full_document = Uuid::new_v4();
        let mut full = sale_request(sale_fixture(full_document, "S-ATTR", "North Books"), 0);
        full.attribution = PurchaseAttribution {
            user_id: Some(actor_id),
            device_id: Some(device_id),
            client_ip: Some("10.0.0.5".to_owned()),
        };
        store.save_sale_capture(full).unwrap();

        let loaded = store.load_sale_document(full_document).unwrap().unwrap();
        assert_eq!(loaded.document.attribution.user_id, Some(actor_id));
        assert_eq!(
            loaded.document.attribution.user_display_name.as_deref(),
            Some("Alice")
        );
        assert_eq!(loaded.document.attribution.device_id, Some(device_id));
        assert_eq!(
            loaded.document.attribution.device_display_name.as_deref(),
            Some("Front Counter")
        );
        assert_eq!(
            loaded.document.attribution.client_ip.as_deref(),
            Some("10.0.0.5")
        );

        let (stored_actor, stored_device, stored_ip): (String, String, String) = store
            .connection
            .query_row(
                "SELECT actor_user_id, device_id, client_ip
                 FROM sale_document_revisions WHERE document_id = ?1",
                [full_document.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(stored_actor, actor_id.to_string());
        assert_eq!(stored_device, device_id.to_string());
        assert_eq!(stored_ip, "10.0.0.5");

        // A missing device or address is recorded as absent, never fabricated.
        let absent_document = Uuid::new_v4();
        let mut absent = sale_request(sale_fixture(absent_document, "S-NOIP", "North Books"), 0);
        absent.attribution = PurchaseAttribution {
            user_id: Some(actor_id),
            device_id: None,
            client_ip: None,
        };
        store.save_sale_capture(absent).unwrap();
        let loaded = store.load_sale_document(absent_document).unwrap().unwrap();
        assert!(loaded.document.attribution.device_id.is_none());
        assert!(loaded.document.attribution.device_display_name.is_none());
        assert!(loaded.document.attribution.client_ip.is_none());

        // A blank address means absent, too.
        let blank_ip_document = Uuid::new_v4();
        let mut blank_ip = sale_request(
            sale_fixture(blank_ip_document, "S-BLANKIP", "North Books"),
            0,
        );
        blank_ip.attribution = PurchaseAttribution {
            user_id: Some(actor_id),
            device_id: None,
            client_ip: Some("   ".to_owned()),
        };
        store.save_sale_capture(blank_ip).unwrap();
        let loaded = store
            .load_sale_document(blank_ip_document)
            .unwrap()
            .unwrap();
        assert!(loaded.document.attribution.client_ip.is_none());
    }

    #[test]
    fn sale_unknown_linked_catalog_identity_is_rejected_without_writes() {
        let mut store = LocalStore::in_memory().unwrap();

        let unknown_party = Uuid::new_v4();
        let mut party_capture = sale_fixture(Uuid::new_v4(), "S-PARTY", "North Books");
        party_capture.customer.party_id = Some(unknown_party);
        match store.save_sale_capture(sale_request(party_capture, 0)) {
            Err(StorageError::UnknownLinkedIdentity { kind: "party", id }) => {
                assert_eq!(id, unknown_party)
            }
            other => panic!("expected unknown party rejection, got {other:?}"),
        }

        let unknown_item = Uuid::new_v4();
        let mut item_capture = sale_fixture(Uuid::new_v4(), "S-ITEM", "North Books");
        item_capture.lines[0].item_id = Some(unknown_item);
        item_capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
        match store.save_sale_capture(sale_request(item_capture, 0)) {
            Err(StorageError::UnknownLinkedIdentity { kind: "item", id }) => {
                assert_eq!(id, unknown_item)
            }
            other => panic!("expected unknown item rejection, got {other:?}"),
        }

        assert_eq!(scalar_i64(&store, "SELECT COUNT(*) FROM sale_documents"), 0);
        assert_eq!(
            scalar_i64(
                &store,
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_operation'"
            ),
            1,
            "rejected saves must not advance the sequence"
        );
    }

    #[test]
    fn sale_late_pending_failure_rolls_back_everything() {
        let mut store = LocalStore::in_memory().unwrap();
        let document_id = Uuid::new_v4();
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER reject_sale_pending
                 BEFORE INSERT ON sale_pending_operations
                 BEGIN SELECT RAISE(ABORT, 'injected pending failure'); END;",
            )
            .unwrap();

        let result = store.save_sale_capture(sale_request(
            sale_fixture(document_id, "S-ROLLBACK", "North Books"),
            0,
        ));
        assert!(result.is_err(), "late pending failure must surface");

        assert_eq!(
            scalar_i64(
                &store,
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_operation'"
            ),
            1,
            "counter must not advance on rollback"
        );
        assert_eq!(scalar_i64(&store, "SELECT COUNT(*) FROM sale_documents"), 0);
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_document_revisions"),
            0
        );
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_document_changes"),
            0
        );
        assert_eq!(scalar_i64(&store, "SELECT COUNT(*) FROM sale_commands"), 0);
        assert_eq!(
            scalar_i64(&store, "SELECT COUNT(*) FROM sale_pending_operations"),
            0
        );
    }

    #[test]
    fn sale_corrupt_stored_snapshot_surfaces_a_named_error() {
        let mut store = LocalStore::in_memory().unwrap();
        let document_id = Uuid::new_v4();
        store
            .save_sale_capture(sale_request(
                sale_fixture(document_id, "S-CORRUPT", "North Books"),
                0,
            ))
            .unwrap();

        store
            .connection
            .execute(
                "UPDATE sale_document_revisions SET snapshot_json = 'not-json'
                 WHERE document_id = ?1 AND revision = 1",
                [document_id.to_string()],
            )
            .unwrap();
        match store.load_sale_document(document_id) {
            Err(StorageError::CorruptDocument("snapshot is not valid JSON")) => {}
            other => panic!("expected corrupt snapshot error, got {other:?}"),
        }
        match store.load_sale_revision(document_id, 1) {
            Err(StorageError::CorruptDocument("snapshot is not valid JSON")) => {}
            other => panic!("expected corrupt snapshot error, got {other:?}"),
        }

        store
            .connection
            .execute(
                "UPDATE sale_document_revisions SET snapshot_json = NULL, capture_json = '{bad'
                 WHERE document_id = ?1 AND revision = 1",
                [document_id.to_string()],
            )
            .unwrap();
        match store.load_sale_document(document_id) {
            Err(StorageError::CorruptDocument("capture is not valid JSON")) => {}
            other => panic!("expected corrupt capture error, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------
    // Completion (Phase 4)
    // -----------------------------------------------------------------

    /// Direct catalog insert for completion tests; no Add-command flow here.
    fn insert_sale_item(store: &LocalStore, name: &str, default_price: Option<&str>) -> Uuid {
        let item_id = Uuid::new_v4();
        store
            .connection
            .execute(
                "INSERT INTO items (id, name, default_selling_price, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, 1, 1)",
                params![item_id.to_string(), name, default_price],
            )
            .unwrap();
        item_id
    }

    fn seed_stock(store: &LocalStore, item_id: Uuid, quantity: &str) {
        store
            .connection
            .execute(
                "INSERT INTO item_stock (item_id, quantity, updated_at_ms) VALUES (?1, ?2, 1)
                 ON CONFLICT(item_id) DO UPDATE SET quantity = excluded.quantity",
                params![item_id.to_string(), quantity],
            )
            .unwrap();
    }

    fn stock_of(store: &LocalStore, item_id: Uuid) -> String {
        store.item_stock_quantity(item_id).unwrap()
    }

    fn scalar(store: &LocalStore, sql: &str) -> i64 {
        store
            .connection
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }

    fn sale_completion_request(
        document_id: Uuid,
        sale_number: &str,
        item_id: Uuid,
        quantity: &str,
        rate: &str,
    ) -> CompleteSaleBill {
        let mut capture = sale_fixture(document_id, sale_number, "North Books");
        capture.lines[0].item_id = Some(item_id);
        capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
        capture.lines[0].quantity = quantity.to_owned();
        capture.lines[0].selling_price = rate.to_owned();
        CompleteSaleBill {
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
            allow_duplicate_sale_number: false,
        }
    }

    #[test]
    fn sale_completion_decrements_stock_exactly_and_replays_idempotently() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_sale_item(&store, "Class 8 Mathematics", None);
        seed_stock(&store, item_id, "7");
        let document_id = Uuid::new_v4();
        let mut request = sale_completion_request(document_id, "S-100", item_id, "3", "50");
        request.payments = vec![SalePaymentInput {
            payment_id: Uuid::new_v4(),
            method: "Cash".into(),
            amount: "100".into(),
            reference: "receipt".into(),
        }];

        let receipt = store.complete_sale_bill(request.clone()).unwrap();
        assert_eq!(
            (&receipt.total, &receipt.paid, &receipt.balance),
            (&"150".to_owned(), &"100".to_owned(), &"50".to_owned())
        );
        assert_eq!(receipt.accounting_status, "pending");
        assert_eq!(receipt.sale_number, "S-100");
        assert_eq!(receipt.revision, 1);
        assert_eq!(receipt.parent_revision, None);
        assert_eq!(receipt.completed_revision, 1);
        assert_eq!(receipt.customer_party_id, None);
        assert!(!receipt.customer_created);
        assert!(receipt.duplicate_sale_number_warnings.is_empty());
        assert!(receipt.warnings.is_empty(), "stock stayed positive");
        assert_eq!(receipt.stock_effects.len(), 1);
        assert_eq!(receipt.stock_effects[0].item_id, item_id);
        assert_eq!(receipt.stock_effects[0].quantity_delta, "-3");
        assert_eq!(receipt.stock_effects[0].quantity_after, "4");
        assert_eq!(stock_of(&store, item_id), "4");

        // Frozen state, document flip, negative movement row, active payment.
        let (completed_revision, stored_number): (Option<i64>, String) = store
            .connection
            .query_row(
                "SELECT current_completed_revision, sale_number FROM sale_documents WHERE id = ?1",
                [document_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(completed_revision, Some(1));
        assert_eq!(stored_number, "S-100");
        let (delta, base): (String, Option<i64>) = store
            .connection
            .query_row(
                "SELECT quantity_delta, base_completed_revision FROM sale_completions
                 JOIN sale_stock_movements USING (document_id, revision)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(delta, "-3", "sale movements are stored negative");
        assert_eq!(base, None, "first completion has no base");
        let payment: (String, String) = store
            .connection
            .query_row("SELECT status, amount FROM sale_payments", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(payment, ("active".to_owned(), "100".to_owned()));
        let state = store
            .load_sale_completion_state(document_id)
            .unwrap()
            .unwrap();
        assert_eq!(state.total, "150");
        assert_eq!(state.paid, "100");
        assert_eq!(state.balance, "50");
        assert_eq!(state.payments.len(), 1);
        assert_eq!(state.snapshot.bill.payable, "150");

        // Replay returns the identical receipt without a second stock effect.
        let replay = store.complete_sale_bill(request).unwrap();
        assert_eq!(replay, receipt);
        assert_eq!(stock_of(&store, item_id), "4");
        assert_eq!(
            scalar(&store, "SELECT COUNT(*) FROM sale_stock_movements"),
            1
        );
        assert_eq!(scalar(&store, "SELECT COUNT(*) FROM sale_completions"), 1);
        assert_eq!(
            scalar(&store, "SELECT COUNT(*) FROM sale_completion_commands"),
            1
        );
        assert_eq!(scalar(&store, "SELECT COUNT(*) FROM sale_payments"), 1);
    }

    #[test]
    fn sale_selling_below_zero_is_allowed_and_names_the_item() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_sale_item(&store, "Notebook", None);
        seed_stock(&store, item_id, "1");

        let request = sale_completion_request(Uuid::new_v4(), "S-NEG", item_id, "3", "10");
        let receipt = store.complete_sale_bill(request).unwrap();
        assert_eq!(stock_of(&store, item_id), "-2");
        assert_eq!(
            receipt.warnings,
            vec![format!(
                "Item {item_id} has negative stock -2 after this sale"
            )]
        );
        assert_eq!(receipt.stock_effects[0].quantity_after, "-2");
        assert_eq!(receipt.stock_effects[0].quantity_delta, "-3");

        // A fully negative start is legal too and never blocks completion.
        let second = sale_completion_request(Uuid::new_v4(), "S-NEG-2", item_id, "2", "10");
        let receipt = store.complete_sale_bill(second).unwrap();
        assert_eq!(stock_of(&store, item_id), "-4");
        assert_eq!(
            receipt.warnings,
            vec![format!(
                "Item {item_id} has negative stock -4 after this sale"
            )]
        );
    }

    #[test]
    fn sale_duplicate_number_requires_explicit_confirmation_and_lists_a_warning() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_sale_item(&store, "Notebook", None);
        seed_stock(&store, item_id, "5");

        store
            .complete_sale_bill(sale_completion_request(
                Uuid::new_v4(),
                "S-DUP",
                item_id,
                "1",
                "10",
            ))
            .unwrap();

        // A case-insensitive repeat needs the explicit confirmation flag; the
        // blocked attempt leaves no effects behind.
        let mut duplicate = sale_completion_request(Uuid::new_v4(), "s-dup", item_id, "2", "10");
        match store.complete_sale_bill(duplicate.clone()) {
            Err(StorageError::DuplicateInvoiceConfirmationRequired { warnings }) => {
                assert_eq!(warnings.len(), 1);
                assert!(
                    warnings[0].contains("1 other saved sale(s) already use sale number"),
                    "unexpected warning: {}",
                    warnings[0]
                );
            }
            other => panic!("expected duplicate confirmation error, got {other:?}"),
        }
        assert_eq!(stock_of(&store, item_id), "4");
        assert_eq!(scalar(&store, "SELECT COUNT(*) FROM sale_documents"), 1);
        assert_eq!(scalar(&store, "SELECT COUNT(*) FROM sale_payments"), 0);

        duplicate.allow_duplicate_sale_number = true;
        let receipt = store.complete_sale_bill(duplicate).unwrap();
        assert_eq!(receipt.duplicate_sale_number_warnings.len(), 1);
        assert_eq!(stock_of(&store, item_id), "2");

        // Blank numbers auto-allocate and never warn against each other. The
        // counter is untouched by the "S-DUP" completion (user text), so the
        // first allocation is the first fiscal-year number for the fixture's
        // 10/12/2026 bill date (FY 2026-27).
        for expected in ["JBH/26-27/00001", "JBH/26-27/00002"] {
            let receipt = store
                .complete_sale_bill(sale_completion_request(
                    Uuid::new_v4(),
                    "",
                    item_id,
                    "1",
                    "10",
                ))
                .unwrap();
            assert_eq!(receipt.sale_number, expected);
            assert!(receipt.duplicate_sale_number_warnings.is_empty());
        }
    }

    #[test]
    fn sale_completion_rejects_stale_revisions_and_reused_commands() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_sale_item(&store, "Notebook", None);
        seed_stock(&store, item_id, "5");
        let document_id = Uuid::new_v4();
        let request = sale_completion_request(document_id, "S-STALE", item_id, "1", "10");
        store.complete_sale_bill(request.clone()).unwrap();
        assert_eq!(stock_of(&store, item_id), "4");

        // Same revision after completion: stale, with the current revision.
        let mut stale_revision = request.clone();
        stale_revision.command_id = Uuid::new_v4();
        match store.complete_sale_bill(stale_revision) {
            Err(StorageError::StaleRevision {
                document_id: reported,
                expected_revision: 0,
                current_revision: 1,
            }) => assert_eq!(reported, document_id),
            other => panic!("expected stale revision, got {other:?}"),
        }
        // Current revision but stale completed revision.
        let mut stale_completion = request.clone();
        stale_completion.command_id = Uuid::new_v4();
        stale_completion.expected_revision = 1;
        match store.complete_sale_bill(stale_completion) {
            Err(StorageError::StaleCompletion {
                expected_completed_revision: 0,
                current_completed_revision: 1,
            }) => {}
            other => panic!("expected stale completion, got {other:?}"),
        }

        // A completion command id consumed by a draft save is rejected.
        let mut edited = request.clone();
        edited.command_id = Uuid::new_v4();
        edited.expected_revision = 1;
        edited.expected_completed_revision = 1;
        let mut draft_capture = edited.capture.clone();
        draft_capture.lines[0].quantity = "2".to_owned();
        let draft_command = edited.command_id;
        store
            .save_sale_capture(SaveSaleCapture {
                command_id: draft_command,
                expected_revision: 1,
                capture: draft_capture,
                attribution: edited.attribution.clone(),
            })
            .unwrap();
        match store.complete_sale_bill(edited) {
            Err(StorageError::CommandReused { command_id }) => {
                assert_eq!(command_id, draft_command)
            }
            other => panic!("expected CommandReused, got {other:?}"),
        }

        // Broken identity inputs are named before any state is touched.
        let mut nil = sale_completion_request(Uuid::new_v4(), "S-NIL", item_id, "1", "10");
        nil.command_id = Uuid::nil();
        match store.complete_sale_bill(nil) {
            Err(StorageError::CompletionValidation(message)) => {
                assert_eq!(message, "completion identity/revision is invalid");
            }
            other => panic!("expected invalid identity rejection, got {other:?}"),
        }
        let mut mismatched =
            sale_completion_request(Uuid::new_v4(), "S-MISMATCH", item_id, "1", "10");
        mismatched.document_id = Uuid::new_v4();
        match store.complete_sale_bill(mismatched) {
            Err(StorageError::CompletionValidation(message)) => {
                assert_eq!(message, "completion identity/revision is invalid");
            }
            other => panic!("expected identity mismatch rejection, got {other:?}"),
        }

        // Invalid payments leave no effects.
        let mut bad_payment = request.clone();
        bad_payment.command_id = Uuid::new_v4();
        bad_payment.expected_revision = 1;
        bad_payment.expected_completed_revision = 1;
        for amount in ["-1", "0", "1.001", "999", "NaN"] {
            bad_payment.payments = vec![SalePaymentInput {
                payment_id: Uuid::new_v4(),
                method: "Cash".into(),
                amount: amount.into(),
                reference: String::new(),
            }];
            assert!(
                store.complete_sale_bill(bad_payment.clone()).is_err(),
                "{amount}"
            );
        }
        assert_eq!(stock_of(&store, item_id), "4");
        // The cross-kind draft save above appended revision 2.
        assert_eq!(
            scalar(&store, "SELECT COUNT(*) FROM sale_document_revisions"),
            2
        );
    }

    #[test]
    fn sale_recompletion_after_edit_applies_only_the_difference() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_a = insert_sale_item(&store, "Book A", None);
        let item_b = insert_sale_item(&store, "Book B", None);
        seed_stock(&store, item_a, "10");
        seed_stock(&store, item_b, "10");

        let document_id = Uuid::new_v4();
        let mut request = sale_completion_request(document_id, "S-RE", item_a, "2", "50");
        let mut second_line = request.capture.lines[0].clone();
        second_line.line_id = Uuid::new_v4();
        second_line.seq = 2;
        second_line.item_id = Some(item_b);
        second_line.item_name = "Book B".into();
        second_line.quantity = "3".to_owned();
        second_line.selling_price = "20".to_owned();
        request.capture.lines.push(second_line);
        let first = store.complete_sale_bill(request.clone()).unwrap();
        assert_eq!(stock_of(&store, item_a), "8");
        assert_eq!(stock_of(&store, item_b), "7");

        // Draft edit after completion: removes item B's line. Drafts never
        // touch stock.
        let mut edited = request.clone();
        edited.capture.lines.remove(1);
        let draft = store
            .save_sale_capture(SaveSaleCapture {
                command_id: Uuid::new_v4(),
                expected_revision: 1,
                capture: edited.capture.clone(),
                attribution: edited.attribution.clone(),
            })
            .unwrap();
        assert_eq!(stock_of(&store, item_b), "7", "drafts never touch stock");

        let mut completion = edited;
        completion.command_id = Uuid::new_v4();
        completion.expected_revision = draft.revision;
        completion.expected_completed_revision = 1;
        let second = store.complete_sale_bill(completion).unwrap();
        assert_eq!(second.stock_effects.len(), 1, "item A delta is zero");
        assert_eq!(second.stock_effects[0].item_id, item_b);
        assert_eq!(second.stock_effects[0].quantity_delta, "3", "pure reversal");
        assert_eq!(second.stock_effects[0].quantity_after, "10");
        assert_eq!(stock_of(&store, item_a), "8");
        assert_eq!(stock_of(&store, item_b), "10");
        assert_eq!(second.completed_revision, 3, "the draft edit is revision 2");
        assert_eq!(second.parent_revision, Some(2));

        // The first completed revision stays frozen: it stores exactly the
        // originally applied capture (both lines, raw text).
        let frozen = store.load_sale_revision(document_id, 1).unwrap().unwrap();
        assert_eq!(frozen.capture, request.capture);

        // The pending operation flips to the completed_edit kind.
        let (kind, marker): (String, String) = store
            .connection
            .query_row(
                "SELECT operation_kind, schema_marker FROM sale_pending_operations
                 WHERE command_id = ?1",
                [second.command_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(kind, "completed_edit");
        assert_eq!(marker, SALE_COMPLETION_PENDING_OPERATION_SCHEMA);
        let base: i64 = store
            .connection
            .query_row(
                "SELECT base_completed_revision FROM sale_completions
                 WHERE document_id = ?1 AND revision = 3",
                [document_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(base, 1);

        // Replay of the completed_edit is idempotent, too.
        let mut replay_request = sale_completion_request(document_id, "S-RE", item_a, "2", "50");
        replay_request.command_id = second.command_id;
        let replay_capture = store
            .load_sale_document(document_id)
            .unwrap()
            .unwrap()
            .document
            .capture;
        replay_request.capture = replay_capture;
        replay_request.expected_revision = 2;
        replay_request.expected_completed_revision = 1;
        let replayed = store.complete_sale_bill(replay_request).unwrap();
        assert_eq!(replayed, second);
        assert_eq!(stock_of(&store, item_b), "10");
        assert_eq!(first.local_sequence, 1);
        assert_eq!(
            second.local_sequence, 3,
            "the draft edit consumed sequence 2"
        );
    }

    #[test]
    fn sale_late_failure_rolls_back_stock_payments_completion_and_counter() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_sale_item(&store, "Notebook", None);
        seed_stock(&store, item_id, "7");
        let mut request = sale_completion_request(Uuid::new_v4(), "S-ROLLBACK", item_id, "3", "50");
        request.payments = vec![SalePaymentInput {
            payment_id: Uuid::new_v4(),
            method: "Cash".into(),
            amount: "50".into(),
            reference: "receipt".into(),
        }];

        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_sale_completion
                 BEFORE INSERT ON sale_completion_commands
                 BEGIN SELECT RAISE(ABORT, 'injected completion failure'); END;",
            )
            .unwrap();
        assert!(store.complete_sale_bill(request.clone()).is_err());

        // Everything rolled back: document, stock, payments, movements,
        // completion state, pending op, revision, sequences, counter.
        assert!(
            store
                .load_sale_document(request.document_id)
                .unwrap()
                .is_none()
        );
        assert_eq!(stock_of(&store, item_id), "7");
        assert_eq!(
            scalar(&store, "SELECT COUNT(*) FROM sale_stock_movements"),
            0
        );
        assert_eq!(scalar(&store, "SELECT COUNT(*) FROM sale_payments"), 0);
        assert_eq!(scalar(&store, "SELECT COUNT(*) FROM sale_completions"), 0);
        assert_eq!(
            scalar(&store, "SELECT COUNT(*) FROM sale_completion_commands"),
            0
        );
        assert_eq!(
            scalar(&store, "SELECT COUNT(*) FROM sale_pending_operations"),
            0
        );
        assert_eq!(
            scalar(&store, "SELECT COUNT(*) FROM sale_document_revisions"),
            0
        );
        assert_eq!(scalar(&store, "SELECT COUNT(*) FROM sale_commands"), 0);
        assert_eq!(
            scalar(&store, "SELECT COUNT(*) FROM sale_document_changes"),
            0
        );
        assert_eq!(
            scalar(
                &store,
                "SELECT COUNT(*) FROM sale_sequence_counters
                 WHERE counter_name LIKE 'sale_number:%'"
            ),
            0,
            "the auto-number allocation must roll back with the command"
        );
        assert_eq!(
            scalar(
                &store,
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_operation'"
            ),
            1
        );
        let default_price: Option<String> = store
            .connection
            .query_row(
                "SELECT default_selling_price FROM items WHERE id = ?1",
                [item_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(default_price, None);

        store
            .connection
            .execute_batch("DROP TRIGGER fail_sale_completion")
            .unwrap();
        let receipt = store.complete_sale_bill(request).unwrap();
        assert_eq!(receipt.local_sequence, 1, "sequence also rolled back");
        assert_eq!(receipt.sale_number, "S-ROLLBACK");
        assert_eq!(stock_of(&store, item_id), "4");
    }

    #[test]
    fn sale_blank_number_auto_allocates_sequentially_and_keeps_user_text() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_sale_item(&store, "Notebook", None);
        seed_stock(&store, item_id, "9");

        let first = store
            .complete_sale_bill(sale_completion_request(
                Uuid::new_v4(),
                "",
                item_id,
                "1",
                "10",
            ))
            .unwrap();
        let second = store
            .complete_sale_bill(sale_completion_request(
                Uuid::new_v4(),
                "",
                item_id,
                "1",
                "10",
            ))
            .unwrap();
        assert_eq!(first.sale_number, "JBH/26-27/00001");
        assert_eq!(second.sale_number, "JBH/26-27/00002");
        let next: i64 = store
            .connection
            .query_row(
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_number:26-27'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(next, 3);

        // Non-blank text is kept verbatim, whitespace included.
        let explicit = store
            .complete_sale_bill(sale_completion_request(
                Uuid::new_v4(),
                " S-9 ",
                item_id,
                "1",
                "10",
            ))
            .unwrap();
        assert_eq!(explicit.sale_number, " S-9 ");
        let stored: String = store
            .connection
            .query_row(
                "SELECT sale_number FROM sale_documents WHERE id = ?1",
                [explicit.document_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, " S-9 ");

        // Replay with the original blank request returns the allocated number.
        let mut replay = sale_completion_request(first.document_id, "", item_id, "1", "10");
        replay.command_id = first.command_id;
        let replayed = store.complete_sale_bill(replay).unwrap();
        assert_eq!(replayed, first);
        let next: i64 = store
            .connection
            .query_row(
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_number:26-27'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(next, 3, "replay must not consume another number");

        // A rolled-back completion does not consume a number either.
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_sale_completion
                 BEFORE INSERT ON sale_completion_commands
                 BEGIN SELECT RAISE(ABORT, 'injected completion failure'); END;",
            )
            .unwrap();
        assert!(
            store
                .complete_sale_bill(sale_completion_request(
                    Uuid::new_v4(),
                    "",
                    item_id,
                    "1",
                    "10"
                ))
                .is_err()
        );
        store
            .connection
            .execute_batch("DROP TRIGGER fail_sale_completion")
            .unwrap();
        let after_rollback = store
            .complete_sale_bill(sale_completion_request(
                Uuid::new_v4(),
                "",
                item_id,
                "1",
                "10",
            ))
            .unwrap();
        assert_eq!(after_rollback.sale_number, "JBH/26-27/00003");
    }

    #[test]
    fn sale_next_number_preview_is_per_fiscal_year_and_does_not_consume() {
        let store = LocalStore::in_memory().unwrap();

        // Same fiscal year: stable preview, no counter row created.
        assert_eq!(
            store.next_sale_number_preview("15/05/2025").unwrap(),
            "JBH/25-26/00001"
        );
        assert_eq!(
            store.next_sale_number_preview("15/05/2025").unwrap(),
            "JBH/25-26/00001"
        );
        // Independent counters per fiscal year.
        assert_eq!(
            store.next_sale_number_preview("01/04/2026").unwrap(),
            "JBH/26-27/00001"
        );
        // 31 March belongs to the previous fiscal year.
        assert_eq!(
            store.next_sale_number_preview("31/03/2025").unwrap(),
            "JBH/24-25/00001"
        );
        // A blank/unparseable date falls back to today's fiscal year instead of
        // failing; the sequence is still a fresh 00001.
        for blank in ["", "not-a-date"] {
            let preview = store.next_sale_number_preview(blank).unwrap();
            assert!(preview.starts_with("JBH/"), "{preview}");
            assert!(preview.ends_with("/00001"), "{preview}");
        }

        assert_eq!(
            scalar_i64(
                &store,
                "SELECT COUNT(*) FROM sale_sequence_counters
                 WHERE counter_name LIKE 'sale_number:%'"
            ),
            0,
            "preview must not create or advance a counter"
        );

        // The fiscal period helper exposes the internal quarter without ever
        // placing it in the number.
        assert_eq!(
            store.sale_fiscal_period("15/05/2025"),
            Some(FiscalPeriod {
                start_year: 2025,
                quarter: 1
            })
        );
        assert_eq!(
            store.sale_fiscal_period("15/08/2025"),
            Some(FiscalPeriod {
                start_year: 2025,
                quarter: 2
            })
        );
        assert_eq!(
            store.sale_fiscal_period("15/11/2025"),
            Some(FiscalPeriod {
                start_year: 2025,
                quarter: 3
            })
        );
        assert_eq!(
            store.sale_fiscal_period("15/01/2026"),
            Some(FiscalPeriod {
                start_year: 2025,
                quarter: 4
            })
        );
        assert_eq!(
            store.sale_fiscal_period("31/03/2025"),
            Some(FiscalPeriod {
                start_year: 2024,
                quarter: 4
            })
        );
        assert_eq!(
            store.sale_fiscal_period("01/04/2025"),
            Some(FiscalPeriod {
                start_year: 2025,
                quarter: 1
            })
        );
        assert_eq!(store.sale_fiscal_period("garbage"), None);
        assert_eq!(store.sale_fiscal_period(""), None);
    }

    #[test]
    fn sale_numbers_are_continuous_across_quarters_and_reset_per_fiscal_year() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_sale_item(&store, "Notebook", None);
        seed_stock(&store, item_id, "20");

        let complete_on = |store: &mut LocalStore, bill_date: &str, number: &str| -> String {
            let mut request = sale_completion_request(Uuid::new_v4(), number, item_id, "1", "10");
            request.capture.bill_date = bill_date.to_owned();
            store.complete_sale_bill(request).unwrap().sale_number
        };

        // Q1, Q2 and Q4 of the same fiscal year share one sequence.
        assert_eq!(complete_on(&mut store, "01/04/2025", ""), "JBH/25-26/00001");
        assert_eq!(complete_on(&mut store, "15/08/2025", ""), "JBH/25-26/00002");
        assert_eq!(complete_on(&mut store, "15/01/2026", ""), "JBH/25-26/00003");

        // An operator-typed number is preserved verbatim and consumes nothing.
        assert_eq!(
            complete_on(&mut store, "01/04/2025", "CUSTOM/7"),
            "CUSTOM/7"
        );

        // A new fiscal year starts at 00001 without reusing the old counter.
        assert_eq!(complete_on(&mut store, "01/04/2026", ""), "JBH/26-27/00001");

        // The older fiscal year's sequence continues independently.
        assert_eq!(complete_on(&mut store, "31/03/2026", ""), "JBH/25-26/00004");

        // Both counters now exist with independent next values.
        assert_eq!(
            scalar_i64(
                &store,
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_number:25-26'"
            ),
            5
        );
        assert_eq!(
            scalar_i64(
                &store,
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_number:26-27'"
            ),
            2
        );

        // Quarter tags persisted from each completion's bill date; sorted by
        // fiscal year descending then quarter ascending. Custom text does not
        // change the bill date's tag.
        let periods: Vec<(i32, u8)> = store
            .history_sale_periods()
            .unwrap()
            .into_iter()
            .map(|period| (period.fiscal_year_start, period.quarter))
            .collect();
        assert_eq!(periods, vec![(2026, 1), (2025, 1), (2025, 2), (2025, 4)]);
    }

    #[test]
    fn sale_documents_record_fiscal_period_from_the_bill_date() {
        let mut store = LocalStore::in_memory().unwrap();
        let read = |store: &LocalStore, id: Uuid| -> (Option<i64>, Option<i64>) {
            store
                .connection
                .query_row(
                    "SELECT fiscal_year_start, fiscal_quarter
                     FROM sale_documents WHERE id = ?1",
                    [id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap()
        };
        let save = |store: &mut LocalStore, date: &str| -> Uuid {
            let document_id = Uuid::new_v4();
            let mut capture = sale_fixture(document_id, "", "Fiscal");
            capture.bill_date = date.to_owned();
            store.save_sale_capture(sale_request(capture, 0)).unwrap();
            document_id
        };

        let q1 = save(&mut store, "15/05/2025");
        let q4 = save(&mut store, "15/02/2026");
        let legacy_iso = save(&mut store, "2026-08-15");
        let blank = save(&mut store, "");

        assert_eq!(read(&store, q1), (Some(2025), Some(1)));
        assert_eq!(read(&store, q4), (Some(2025), Some(4)));
        // ISO legacy text parses to FY 2026-27 Q2.
        assert_eq!(read(&store, legacy_iso), (Some(2026), Some(2)));
        assert_eq!(read(&store, blank), (None, None));
    }

    #[test]
    fn sale_explicit_rate_change_updates_default_but_prefill_does_not() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_sale_item(&store, "Notebook", Some("50"));
        seed_stock(&store, item_id, "9");

        // The prefilled (unchanged) rate never rewrites the default.
        let document_id = Uuid::new_v4();
        store
            .complete_sale_bill(sale_completion_request(
                document_id,
                "S-PREFILL",
                item_id,
                "1",
                "50",
            ))
            .unwrap();
        let default_price: Option<String> = store
            .connection
            .query_row(
                "SELECT default_selling_price FROM items WHERE id = ?1",
                [item_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(default_price.as_deref(), Some("50"));
        assert_eq!(
            scalar(
                &store,
                "SELECT COUNT(*) FROM sale_document_changes WHERE field LIKE 'item_defaults:%'"
            ),
            0
        );

        // An explicit change updates the default and records the change.
        let mut edit = sale_completion_request(document_id, "S-PREFILL", item_id, "1", "60");
        edit.command_id = Uuid::new_v4();
        edit.expected_revision = 1;
        edit.expected_completed_revision = 1;
        store.complete_sale_bill(edit).unwrap();
        let default_price: String = store
            .connection
            .query_row(
                "SELECT default_selling_price FROM items WHERE id = ?1",
                [item_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(default_price, "60");
        let (before, after): (Option<String>, Option<String>) = store
            .connection
            .query_row(
                "SELECT before_value, after_value FROM sale_document_changes
                 WHERE field = ?1",
                [format!("item_defaults:{item_id}")],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(before.as_deref(), Some("50"));
        assert_eq!(after.as_deref(), Some("60"));

        // Numerically equal text ("60.000" vs stored "60") is not a change.
        let mut equal = sale_completion_request(document_id, "S-PREFILL", item_id, "1", "60.000");
        equal.command_id = Uuid::new_v4();
        equal.expected_revision = 2;
        equal.expected_completed_revision = 2;
        store.complete_sale_bill(equal).unwrap();
        let default_price: String = store
            .connection
            .query_row(
                "SELECT default_selling_price FROM items WHERE id = ?1",
                [item_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(default_price, "60");

        // A fresh item with no default is set canonically.
        let fresh = insert_sale_item(&store, "Fresh Book", None);
        seed_stock(&store, fresh, "5");
        store
            .complete_sale_bill(sale_completion_request(
                Uuid::new_v4(),
                "S-FRESH",
                fresh,
                "1",
                "140.00",
            ))
            .unwrap();
        let default_price: Option<String> = store
            .connection
            .query_row(
                "SELECT default_selling_price FROM items WHERE id = ?1",
                [fresh.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(default_price.as_deref(), Some("140"));

        // Several lines on one item: the highest sequence wins.
        let multi = insert_sale_item(&store, "Multi Book", None);
        seed_stock(&store, multi, "5");
        let mut request = sale_completion_request(Uuid::new_v4(), "S-MULTI", multi, "1", "70");
        let mut second_line = request.capture.lines[0].clone();
        second_line.line_id = Uuid::new_v4();
        second_line.seq = 2;
        second_line.quantity = "1".to_owned();
        second_line.selling_price = "80".to_owned();
        request.capture.lines.push(second_line);
        store.complete_sale_bill(request).unwrap();
        let default_price: Option<String> = store
            .connection
            .query_row(
                "SELECT default_selling_price FROM items WHERE id = ?1",
                [multi.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(default_price.as_deref(), Some("80"));
    }

    /// Two live connections on one file database: a purchase completion and a
    /// sale completion race on the same item's stock. Each completion reads
    /// and writes stock inside its own IMMEDIATE transaction (with the
    /// store's busy_timeout absorbing the lock wait), so no update is lost
    /// regardless of the interleaving order.
    #[test]
    fn interleaved_purchase_and_sale_completion_never_loses_updates() {
        let root = std::path::PathBuf::from("/tmp/opencode")
            .join(format!("jainam-sale-concurrency-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("inventory.sqlite3");
        let setup = LocalStore::open(&path).unwrap();
        let item_id = insert_sale_item(&setup, "Shared Book", None);
        seed_stock(&setup, item_id, "10");
        let purchase_capture = {
            let mut capture = capture_purchase_from_ui_snapshot(
                Uuid::new_v4(),
                &json!({
                    "supplier": {"invoice_number": "PUR-CONC", "bill_date": "10/12/2026", "payment_mode": "credit", "supplier_name": "Supplier"},
                    "bill": {"discount_mode": "percent", "discount_value": "0", "freight": "0", "roundoff": ""},
                    "lines": [{
                        "seq": 1, "item_name": "Shared Book", "barcode": "BC-SHARED", "group": "books",
                        "hsn": "4901", "qty": "5", "rate": "10", "discount_mode": "percent",
                        "discount_value": "0", "tax_mode": "sgst_cgst", "sgst": "0", "cgst": "0",
                        "igst": "0", "mrp": "12", "selling_price": "15", "stickers": "0"
                    }]
                }),
            )
            .unwrap();
            capture.lines[0].item_id = Some(item_id);
            capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
            capture
        };
        let purchase_request = CompletePurchaseBill {
            command_id: Uuid::new_v4(),
            document_id: purchase_capture.document_id,
            expected_revision: 0,
            expected_completed_revision: 0,
            capture: purchase_capture,
            attribution: PurchaseAttribution {
                user_id: None,
                device_id: None,
                client_ip: None,
            },
            payments: vec![],
            allow_duplicate_invoice: true,
        };
        let sale_request = sale_completion_request(Uuid::new_v4(), "S-CONC", item_id, "8", "10");
        drop(setup);

        let mut purchase_store = LocalStore::open(&path).unwrap();
        let mut sale_store = LocalStore::open(&path).unwrap();
        let purchases =
            std::thread::spawn(move || purchase_store.complete_purchase_bill(purchase_request));
        let sales = std::thread::spawn(move || sale_store.complete_sale_bill(sale_request));
        let purchase_receipt = purchases.join().unwrap().expect("purchase completion");
        let sale_receipt = sales.join().unwrap().expect("sale completion");
        assert_eq!(purchase_receipt.stock_effects[0].quantity_delta, "5");
        assert_eq!(sale_receipt.stock_effects[0].quantity_delta, "-8");

        // Both effects are present exactly once: 10 + 5 - 8 = 7, whichever
        // completion won the write lock first.
        let reader = LocalStore::open(&path).unwrap();
        assert_eq!(stock_of(&reader, item_id), "7");
        let purchase_delta: String = reader
            .connection
            .query_row(
                "SELECT quantity_delta FROM purchase_stock_movements",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let sale_delta: String = reader
            .connection
            .query_row(
                "SELECT quantity_delta FROM sale_stock_movements",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(purchase_delta, "5");
        assert_eq!(sale_delta, "-8");
        let _ = fs::remove_dir_all(root);
    }
}
