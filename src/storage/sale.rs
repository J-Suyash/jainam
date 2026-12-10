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
//! Drafts are the only write path implemented here so far: a save prices the
//! capture through the pure domain module and freezes the result, but writes
//! no stock effects, no `item_stock` changes, no completions, no payments and
//! no movement rows. Completion is the only point where stock changes.
//!
//! No raw SQL rows leak into the domain types: readers rebuild
//! [`crate::sale_document::SaleCapture`] and the frozen
//! [`crate::sale_document::SaleCalculationSnapshot`] from the stored JSON
//! columns only, and the customer display is read live from the `parties`
//! table so contact details stay current references, never snapshots.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::*;
use crate::purchase_document::{
    AttributionSnapshot, CompletenessIssue, PartyDisplay, PurchaseAttribution,
};
use crate::sale_document::{
    SaleCalculationSnapshot, SaleCapture, SaleLineCapture,
    compute_calculation as compute_sale_calculation,
};

/// Dedicated database-local counter for sale operation order. It is advanced
/// inside the same transaction as the save, so a rolled-back save leaves it
/// unchanged.
const SALE_SEQUENCE_COUNTER_NAME: &str = "sale_operation";

/// Marker stored on each serialized sale pending operation. Deliberately
/// separate from the purchase marker so the two seams can evolve
/// independently; no wire protocol consumes it yet.
pub const SALE_PENDING_OPERATION_SCHEMA: &str = "sale_document.v1";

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
                None => return Err(StorageError::DocumentNotFound),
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
        //    completion sets it.
        let saved_total = snapshot
            .as_ref()
            .map(|snapshot| snapshot.bill.payable.clone());
        let capture = &request.capture;
        let customer = &capture.customer;
        if parent_revision.is_none() {
            transaction.execute(
                "INSERT INTO sale_documents
                    (id, customer_party_id, sale_number, bill_date, payment_mode,
                     customer_name_text, customer_contact_text, customer_address_text,
                     customer_gstin_text, customer_email_text, current_revision, saved_total,
                     created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)",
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
                    updated_at_ms = ?13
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

    /// Literal, case-insensitive sale search over the stored sale number text
    /// and the customer name (the live party name when a party is linked,
    /// else the captured raw text). `%` and `_` are ordinary characters, not
    /// wildcards. Newest-updated first; `limit` is capped at
    /// [`super::MAX_SEARCH_LIMIT`].
    pub fn search_sale_documents(
        &self,
        fragment: &str,
        limit: usize,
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
                 OR COALESCE(p.name, d.customer_name_text, '') COLLATE NOCASE LIKE ?1 ESCAPE '\\')
             ORDER BY d.updated_at_ms DESC, d.id
             LIMIT ?2",
        )?;
        let rows = statement.query_map(params![pattern, limit], |row| {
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
}

// ---------------------------------------------------------------------------
// Save helpers
// ---------------------------------------------------------------------------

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::purchase_document::IdentityResolution;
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
            Err(StorageError::DocumentNotFound) => {}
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
        let mut linked_capture = sale_fixture(linked, "S-LINK", "");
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
}
