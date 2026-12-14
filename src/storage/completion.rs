//! All completion effects share the revision transaction. No GL or network I/O.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;

use super::*;
use crate::purchase_completion::*;
use crate::purchase_document::GstMode;

type ItemDefaults = (Option<String>, Option<String>, Option<String>);

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::CompletionValidation(message.into())
}

fn number(raw: &str) -> Result<Decimal, StorageError> {
    Decimal::from_str_exact(raw.trim()).map_err(|_| invalid("invalid exact decimal"))
}

fn add(a: Decimal, b: Decimal) -> Result<Decimal, StorageError> {
    a.checked_add(b)
        .ok_or_else(|| invalid("amount or quantity overflow"))
}

fn subtract(a: Decimal, b: Decimal) -> Result<Decimal, StorageError> {
    a.checked_sub(b)
        .ok_or_else(|| invalid("amount or quantity overflow"))
}

fn text(value: Decimal) -> String {
    value.normalize().to_string()
}

fn money(raw: &str) -> Result<Decimal, StorageError> {
    let raw = raw.trim();
    if raw.is_empty()
        || !raw
            .bytes()
            .all(|ch| ch.is_ascii_digit() || ch == b'.' || ch == b'+')
    {
        return Err(invalid("payment/price must be a nonnegative rupee amount"));
    }
    let value = number(raw)?;
    if value < Decimal::ZERO || value.scale() > 2 {
        return Err(invalid(
            "payment/price must be nonnegative with at most two decimals",
        ));
    }
    Ok(value)
}

fn completion_state(
    connection: &Connection,
    document: Uuid,
) -> Result<Option<PurchaseCompletionState>, StorageError> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT c.state_json FROM purchase_documents d JOIN purchase_completions c
         ON c.document_id = d.id AND c.revision = d.current_completed_revision WHERE d.id = ?1",
            [document.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(StorageError::from))
        .transpose()
}

fn quantities(
    capture: &PurchaseCapture,
    snapshot: &CalculationSnapshot,
) -> Result<BTreeMap<Uuid, Decimal>, StorageError> {
    let mut result = BTreeMap::new();
    for line in &capture.lines {
        let item = line.item_id.ok_or_else(|| {
            invalid(format!(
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
        let total = add(
            result.get(&item).copied().unwrap_or(Decimal::ZERO),
            number(&frozen.quantity)?,
        )?;
        result.insert(item, total);
    }
    Ok(result)
}

fn stock_quantity(connection: &Connection, item: Uuid) -> Result<Decimal, StorageError> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT quantity FROM item_stock WHERE item_id = ?1",
            [item.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    raw.as_deref()
        .map(number)
        .transpose()
        .map(|value| value.unwrap_or(Decimal::ZERO))
}

impl LocalStore {
    pub fn load_purchase_completion_state(
        &self,
        document: Uuid,
    ) -> Result<Option<PurchaseCompletionState>, StorageError> {
        completion_state(&self.connection, document)
    }

    pub fn item_stock_quantity(&self, item: Uuid) -> Result<String, StorageError> {
        ensure_item_exists(&self.connection, item)?;
        stock_quantity(&self.connection, item).map(text)
    }

    /// Purchase-only supplier balance; not an opening-balance/general-ledger report.
    pub fn supplier_purchase_balance(&self, party: Uuid) -> Result<String, StorageError> {
        ensure_party_exists(&self.connection, party)?;
        let mut statement = self.connection.prepare(
            "SELECT payable_delta, paid_delta FROM purchase_supplier_movements WHERE party_id = ?1",
        )?;
        let rows = statement.query_map([party.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut balance = Decimal::ZERO;
        for row in rows {
            let (payable, paid) = row?;
            balance = add(balance, subtract(number(&payable)?, number(&paid)?)?)?;
        }
        Ok(text(balance))
    }

    pub fn complete_purchase_bill(
        &mut self,
        request: CompletePurchaseBill,
    ) -> Result<CompletePurchaseReceipt, StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let receipt = Self::complete_purchase_bill_in_tx(&transaction, request)?;
        transaction.commit()?;
        Ok(receipt)
    }

    /// Shared completion seam: the caller owns the encompassing transaction, so
    /// sync apply can wrap catalog ensure + completion + seen marker atomically.
    pub(super) fn complete_purchase_bill_in_tx(
        transaction: &Transaction<'_>,
        mut request: CompletePurchaseBill,
    ) -> Result<CompletePurchaseReceipt, StorageError> {
        super::commercial::guard_legacy_command_id(transaction, request.command_id)?;
        // Deterministic auto-supplier identity. Derive before canonicalization
        // so a retry with `party_id: None` maps to the same row, and so the
        // canonical request (and queued pending operation) always carries the id.
        let auto_supplier = request.capture.supplier.party_id.is_none();
        if auto_supplier {
            request.capture.supplier.party_id =
                Some(super::deterministic_supplier_id(request.command_id));
        }
        let canonical = serde_json::to_string(&request)?;
        let replay: Option<(String, String)> = transaction.query_row(
            "SELECT request_canonical, receipt_json FROM purchase_completion_commands WHERE command_id = ?1",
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
                "SELECT 1 FROM purchase_commands WHERE command_id = ?1",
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
                kind: crate::commercial::BillKind::Purchase,
                document_id: request.document_id,
            },
        )?;
        if request.command_id.is_nil()
            || request.document_id != request.capture.document_id
            || request.expected_revision < 0
            || request.expected_completed_revision < 0
        {
            return Err(invalid("completion identity/revision is invalid"));
        }
        request.capture.validate()?;
        if let Some(date) = crate::purchase_date::normalize(&request.capture.bill_date)
            .map_err(|error| invalid(format!("Bill date: {error}")))?
        {
            request.capture.bill_date = date;
        }
        let contacts = crate::supplier_validation::validate_contacts(
            &request.capture.supplier.contact,
            &request.capture.supplier.gstin,
            &request.capture.supplier.email,
        )
        .map_err(|error| invalid(error.to_string()))?;
        request.capture.supplier.name = request.capture.supplier.name.trim().to_owned();
        request.capture.supplier.contact = contacts.phone.unwrap_or_default();
        request.capture.supplier.gstin = contacts.gstin.unwrap_or_default();
        request.capture.supplier.email = contacts.email.unwrap_or_default();
        if request.capture.supplier.name.is_empty() {
            return Err(invalid("Supplier name is required"));
        }
        let snapshot =
            purchase_document::compute_calculation(&request.capture).map_err(|issues| {
                invalid(
                    issues
                        .iter()
                        .map(|issue| format!("{}: {}", issue.field, issue.message))
                        .collect::<Vec<_>>()
                        .join("; "),
                )
            })?;
        let current: Option<(i64, Option<i64>)> = transaction.query_row(
            "SELECT current_revision, current_completed_revision FROM purchase_documents WHERE id = ?1",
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
        let mut supplier_created = false;
        if let Some(party) = request.capture.supplier.party_id {
            if auto_supplier {
                // The id was derived above; ensure it exists idempotently in the
                // same transaction. `supplier_created` is true only when absent.
                supplier_created = super::sync::ensure_supplier_with_id_in_tx(
                    transaction,
                    party,
                    &request.capture.supplier,
                    AuditActor {
                        user_id: request.attribution.user_id,
                        device_id: request.attribution.device_id,
                    },
                )?;
            } else {
                ensure_party_exists(transaction, party)?;
            }
        }
        for line in &request.capture.lines {
            let item = line.item_id.ok_or_else(|| {
                invalid(format!(
                    "Item #{} ({}) is not linked; use Add item first or pick the catalog item for this row",
                    line.seq, line.item_name
                ))
            })?;
            ensure_item_exists(transaction, item)?;
        }
        let warnings = duplicate_warnings(
            transaction,
            request.document_id,
            &request.capture.supplier_invoice_number,
        )?;
        if !warnings.is_empty() && !request.allow_duplicate_invoice {
            return Err(StorageError::DuplicateInvoiceConfirmationRequired { warnings });
        }
        let old_state = completion_state(transaction, request.document_id)?;
        let old_capture = if actual_completed > 0 {
            Some(load_capture(
                transaction,
                request.document_id,
                actual_completed,
            )?)
        } else {
            None
        };
        let payable = number(&snapshot.bill.payable)?;
        let mut paid = Decimal::ZERO;
        let mut payment_ids = BTreeSet::new();
        let mut payments = request.payments.clone();
        for payment in &mut payments {
            if payment.payment_id.is_nil()
                || !payment_ids.insert(payment.payment_id)
                || payment.method.trim().is_empty()
            {
                return Err(invalid(
                    "Payment IDs must be unique and each payment needs a method",
                ));
            }
            let amount = money(&payment.amount)?;
            if amount <= Decimal::ZERO {
                return Err(invalid(
                    "Payment amount must be greater than zero; remove the row to record unpaid",
                ));
            }
            paid = add(paid, amount)?;
            payment.amount = text(amount);
            let owner: Option<String> = transaction
                .query_row(
                    "SELECT document_id FROM purchase_payments WHERE payment_id = ?1",
                    [payment.payment_id.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            if owner.is_some_and(|owner| owner != request.document_id.to_string()) {
                return Err(invalid("Payment belongs to another purchase"));
            }
        }
        if paid > payable {
            return Err(invalid("Total paid cannot exceed bill payable"));
        }
        let balance = subtract(payable, paid)?;
        let new_quantities = quantities(&request.capture, &snapshot)?;
        let old_quantities = match (&old_capture, &old_state) {
            (Some(capture), Some(state)) => quantities(capture, &state.snapshot)?,
            (None, None) => BTreeMap::new(),
            _ => {
                return Err(StorageError::CorruptDocument(
                    "completed revision/state mismatch",
                ));
            }
        };

        let now = now_ms();
        // The id was derived before canonicalization, so it is always present.
        let party = request
            .capture
            .supplier
            .party_id
            .expect("auto supplier id must be derived");
        request.capture.supplier.party_id = Some(party);
        let appended = Self::save_purchase_capture_in_tx(
            &transaction,
            SavePurchaseCapture {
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
            "DELETE FROM purchase_document_changes WHERE document_id = ?1 AND revision = ?2",
            params![document, revision],
        )?;
        for change in purchase_document::document_changes(old_capture.as_ref(), &request.capture) {
            insert_change(&transaction, request.document_id, revision, &change)?;
        }
        insert_change(
            &transaction,
            request.document_id,
            revision,
            &DocumentChange {
                scope: ChangeScope::Document,
                line_id: None,
                field: "base_completed_revision".into(),
                before: Some(actual_completed.to_string()),
                after: Some(revision.to_string()),
            },
        )?;
        let old_payments = old_state.as_ref().map(|state| &state.payments);
        if old_payments != Some(&payments) {
            insert_change(
                &transaction,
                request.document_id,
                revision,
                &DocumentChange {
                    scope: ChangeScope::Document,
                    line_id: None,
                    field: "payments".into(),
                    before: old_payments.map(serde_json::to_string).transpose()?,
                    after: Some(serde_json::to_string(&payments)?),
                },
            )?;
        }
        let mut effects = Vec::new();
        let mut notices = Vec::new();
        let items: BTreeSet<Uuid> = old_quantities
            .keys()
            .chain(new_quantities.keys())
            .copied()
            .collect();
        for item in items {
            let delta = subtract(
                new_quantities.get(&item).copied().unwrap_or(Decimal::ZERO),
                old_quantities.get(&item).copied().unwrap_or(Decimal::ZERO),
            )?;
            if delta == Decimal::ZERO {
                continue;
            }
            let quantity = add(stock_quantity(&transaction, item)?, delta)?;
            transaction.execute("INSERT INTO item_stock(item_id, quantity, updated_at_ms) VALUES (?1,?2,?3)
                ON CONFLICT(item_id) DO UPDATE SET quantity=excluded.quantity, updated_at_ms=excluded.updated_at_ms", params![item.to_string(), text(quantity), now])?;
            transaction.execute("INSERT INTO purchase_stock_movements(document_id,revision,item_id,quantity_delta) VALUES (?1,?2,?3,?4)", params![document,revision,item.to_string(),text(delta)])?;
            if quantity < Decimal::ZERO {
                notices.push(format!(
                    "Item {item} has negative stock {} after this correction",
                    text(quantity)
                ));
            }
            effects.push(StockEffect {
                item_id: item,
                quantity_delta: text(delta),
                quantity_after: text(quantity),
            });
        }
        let mut supplier_deltas: BTreeMap<Uuid, (Decimal, Decimal)> = BTreeMap::new();
        if let (Some(capture), Some(state)) = (&old_capture, &old_state) {
            let old_party = capture
                .supplier
                .party_id
                .ok_or(StorageError::CorruptDocument(
                    "completed supplier is missing",
                ))?;
            supplier_deltas.insert(old_party, (-number(&state.payable)?, -number(&state.paid)?));
        }
        let prior = supplier_deltas
            .get(&party)
            .copied()
            .unwrap_or((Decimal::ZERO, Decimal::ZERO));
        supplier_deltas.insert(party, (add(prior.0, payable)?, add(prior.1, paid)?));
        for (supplier, (payable_delta, paid_delta)) in supplier_deltas {
            transaction.execute("INSERT INTO purchase_supplier_movements(document_id,revision,party_id,payable_delta,paid_delta) VALUES (?1,?2,?3,?4,?5)", params![document,revision,supplier.to_string(),text(payable_delta),text(paid_delta)])?;
        }
        transaction.execute("UPDATE purchase_payments SET status='voided', updated_revision=?2 WHERE document_id=?1 AND status='active'", params![document,revision])?;
        for payment in &payments {
            transaction.execute("INSERT INTO purchase_payments(payment_id,document_id,method,amount,reference,status,created_revision,updated_revision)
                VALUES (?1,?2,?3,?4,?5,'active',?6,?6) ON CONFLICT(payment_id) DO UPDATE SET
                method=excluded.method,amount=excluded.amount,reference=excluded.reference,status='active',updated_revision=excluded.updated_revision",
                params![payment.payment_id.to_string(),document,payment.method,payment.amount,payment.reference,revision])?;
        }
        for line in &request.capture.lines {
            let frozen = snapshot
                .lines
                .iter()
                .find(|value| value.line_id == line.line_id)
                .ok_or(StorageError::CorruptDocument("GST line missing"))?;
            let gst = number(&frozen.gst_total)?;
            let half = gst
                .checked_div(Decimal::from(2))
                .ok_or_else(|| invalid("GST overflow"))?;
            let (cgst, sgst, igst) = match line.gst_mode {
                GstMode::SgstCgst => (half, subtract(gst, half)?, Decimal::ZERO),
                GstMode::Igst => (Decimal::ZERO, Decimal::ZERO, gst),
            };
            transaction.execute("INSERT INTO purchase_gst_register(document_id,revision,line_id,item_id,taxable_total,cgst_total,sgst_total,igst_total,gst_total) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![document,revision,line.line_id.to_string(),line.item_id.unwrap().to_string(),frozen.taxable_total,text(cgst),text(sgst),text(igst),frozen.gst_total])?;
        }
        // Highest sequence containing a nonblank value wins independently per field.
        let mut ordered = request.capture.lines.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|line| line.seq);
        let mut defaults: BTreeMap<Uuid, ItemDefaults> = BTreeMap::new();
        for line in ordered {
            let values = defaults.entry(line.item_id.unwrap()).or_default();
            if !line.hsn.trim().is_empty() {
                values.0 = Some(line.hsn.trim().into());
            }
            if !line.mrp.trim().is_empty() {
                values.1 = Some(text(money(&line.mrp)?));
            }
            if !line.selling_price.trim().is_empty() {
                values.2 = Some(text(money(&line.selling_price)?));
            }
        }
        let mut default_count = 0;
        for (item, (hsn, mrp, selling)) in defaults {
            if hsn.is_none() && mrp.is_none() && selling.is_none() {
                continue;
            }
            let before: (Option<String>, Option<String>, Option<String>) = transaction.query_row(
                "SELECT hsn_code,default_mrp,default_selling_price FROM items WHERE id=?1",
                [item.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let after = (
                hsn.or(before.0.clone()),
                mrp.or(before.1.clone()),
                selling.or(before.2.clone()),
            );
            if before == after {
                continue;
            }
            transaction.execute("UPDATE items SET hsn_code=?2,default_mrp=?3,default_selling_price=?4,revision=revision+1,updated_at_ms=?5,updated_by_user_id=?6 WHERE id=?1",
                params![item.to_string(),after.0,after.1,after.2,now,request.attribution.user_id.map(|id| id.to_string())])?;
            insert_change(
                &transaction,
                request.document_id,
                revision,
                &DocumentChange {
                    scope: ChangeScope::Document,
                    line_id: None,
                    field: format!("item_defaults:{item}"),
                    before: Some(serde_json::to_string(&before)?),
                    after: Some(serde_json::to_string(&after)?),
                },
            )?;
            default_count += 1;
        }
        let state = PurchaseCompletionState {
            completed_revision: revision,
            completed_at_ms: now,
            snapshot: snapshot.clone(),
            payable: text(payable),
            paid: text(paid),
            balance: text(balance),
            accounting_status: "pending".into(),
            payments: payments.clone(),
        };
        transaction.execute("INSERT INTO purchase_completions(document_id,revision,base_completed_revision,supplier_party_id,supplier_invoice_number,state_json,completed_at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![document,revision,if actual_completed == 0 { None } else { Some(actual_completed) },party.to_string(),request.capture.supplier_invoice_number,serde_json::to_string(&state)?,now])?;
        transaction.execute(
            "UPDATE purchase_documents SET current_completed_revision=?2 WHERE id=?1",
            params![document, revision],
        )?;
        let receipt = CompletePurchaseReceipt {
            command_id: request.command_id,
            document_id: request.document_id,
            revision,
            parent_revision: appended.parent_revision,
            completed_revision: revision,
            payable: state.payable,
            paid: state.paid,
            balance: state.balance,
            accounting_status: state.accounting_status,
            gst_total: snapshot.bill.item_gst.clone(),
            snapshot,
            payments,
            duplicate_invoice_warnings: warnings,
            warnings: notices,
            stock_effects: effects,
            item_defaults_updated: default_count,
            local_sequence: appended.local_sequence,
            supplier_party_id: Some(party),
            supplier_created,
        };
        let receipt_json = serde_json::to_string(&receipt)?;
        transaction.execute("INSERT INTO purchase_completion_commands(command_id,document_id,request_canonical,receipt_json,created_at_ms) VALUES (?1,?2,?3,?4,?5)",params![request.command_id.to_string(),document,canonical,receipt_json,now])?;
        transaction.execute("UPDATE purchase_pending_operations SET operation_kind=?2,schema_marker='purchase_completion.v1',request_json=?3,result_json=?4 WHERE command_id=?1",
            params![request.command_id.to_string(),if actual_completed==0 {"complete"} else {"completed_edit"},canonical,receipt_json])?;
        Ok(receipt)
    }
}
