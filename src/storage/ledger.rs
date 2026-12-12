//! Combined party ledger read model (`docs/purchase-rules.md`,
//! `docs/sale-rules.md`).
//!
//! One book lists every party with one running balance. Entries are derived
//! from the existing completed-bill tables; nothing is posted, backfilled or
//! duplicated into a ledger table:
//!
//! * **Purchases** — every completed purchase bill contributes its frozen
//!   `payable` and its frozen payments from
//!   `purchase_completions.state_json`. The party is
//!   `purchase_completions.supplier_party_id`; a linked party's name is read
//!   live from `parties`, never snapshotted.
//! * **Credit sales only** — completed sale bills whose stored
//!   `sale_documents.payment_mode` is `credit` contribute their frozen `total`
//!   and payments from `sale_completions.state_json`. Cash sales (including
//!   walk-in cash sales) are deliberately absent: they only move stock.
//!
//! # Sign convention
//!
//! A party's balance is a single signed amount in rupees:
//!
//! * **Positive** = Jainam owes the party (supplier payable).
//! * **Negative** = the party owes Jainam (customer receivable).
//!
//! A purchase bill adds `balance = payable - paid`; a credit sale subtracts
//! `balance = total - paid` (its payments move the receivable back towards
//! zero). A party that is both a supplier and a customer therefore carries one
//! combined signed balance. `LedgerEntry::balance` is the unsigned outstanding
//! for that single bill; `LedgerEntry::running_balance` and
//! `LedgerParty::closing_balance` use the signed convention.
//!
//! # Ordering
//!
//! Entries within a party are ordered by bill date using the same flexible
//! day-first/ISO parser as purchase search (`storage::bill_date_key`), then by
//! completion time and document id. Undated bills sort after dated ones by
//! completion time. This is a local read order, not a global or cross-device
//! one. Parties are ordered case-insensitively by display name.
//!
//! The module is read-only: it never writes a document, completion, payment,
//! stock row or audit event.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use uuid::Uuid;

use super::{LocalStore, StorageError, bill_date_key};
use crate::purchase_completion::PurchaseCompletionState;
use crate::sale_completion::SaleCompletionState;

/// Which completed document produced a ledger entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LedgerDocumentKind {
    /// A completed purchase bill. Increases a supplier payable.
    Purchase,
    /// A completed credit sale bill. Increases a customer receivable.
    Sale,
}

/// How a party appears in the combined book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerPartyKind {
    /// Party only on completed purchase bills.
    Supplier,
    /// Party only on completed credit sale bills.
    Customer,
    /// Party on both completed purchases and completed credit sales.
    SupplierAndCustomer,
}

/// One applied payment on a completed bill, frozen at completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerPayment {
    pub payment_id: Uuid,
    /// Stored payment-method text (for example `cash`, `upi`, `bank`).
    pub method: String,
    /// Nonnegative rupee amount, exact.
    pub amount: Decimal,
    /// Free-text reference recorded with the payment (may be blank).
    pub reference: String,
}

/// One completed bill line in a party's ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerEntry {
    pub document_kind: LedgerDocumentKind,
    pub document_id: Uuid,
    /// Stored bill-date text exactly as entered (`dd/mm/yyyy`, ISO, or blank).
    pub bill_date: String,
    /// Supplier invoice number (purchases) or sale number (credit sales).
    pub reference: String,
    /// Frozen bill total: purchase `payable` or sale `total` in rupees.
    pub bill_total: Decimal,
    /// Frozen payments applied to this completed bill.
    pub payments: Vec<LedgerPayment>,
    /// Sum of `payments`, as frozen on the completion.
    pub paid: Decimal,
    /// Unsigned outstanding for this bill: `bill_total - paid`.
    pub balance: Decimal,
    /// Signed party balance after this entry (positive = payable to party,
    /// negative = receivable from party).
    pub running_balance: Decimal,
    /// Completion wall-clock time in milliseconds since the Unix epoch.
    pub completed_at_ms: i64,
}

/// One party and its chronologically ordered ledger entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerParty {
    /// `Some` for a party linked in `parties`; `None` for a credit sale that
    /// recorded only a customer name and no party link.
    pub party_id: Option<Uuid>,
    /// Live linked party name, or the captured customer name for an unlinked
    /// credit sale.
    pub party_name: String,
    pub party_kind: LedgerPartyKind,
    /// Signed closing balance (positive = payable, negative = receivable).
    pub closing_balance: Decimal,
    pub entries: Vec<LedgerEntry>,
}

/// The complete combined ledger: every party with at least one entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerBook {
    /// Parties ordered case-insensitively by display name.
    pub parties: Vec<LedgerParty>,
    /// Sum of all positive closing balances (Jainam owes suppliers).
    pub total_payable: Decimal,
    /// Sum of the magnitudes of all negative closing balances (customers owe
    /// Jainam). Always nonnegative.
    pub total_receivable: Decimal,
    /// `total_payable - total_receivable`, signed.
    pub net_balance: Decimal,
}

/// Stable grouping key. Linked identities group by id; unlinked credit-sale
/// text groups case-insensitively by trimmed name so the same typed customer
/// stays on one ledger row.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PartyKey {
    Id(Uuid),
    Name(String),
}

struct PartyAccumulator {
    party_id: Option<Uuid>,
    party_name: String,
    has_purchase: bool,
    has_sale: bool,
    entries: Vec<LedgerEntry>,
}

struct PendingEntry {
    party_key: PartyKey,
    party_id: Option<Uuid>,
    party_name: String,
    entry: LedgerEntry,
}

fn decimal(raw: &str) -> Result<Decimal, StorageError> {
    Decimal::from_str_exact(raw.trim())
        .map_err(|_| StorageError::CorruptDocument("ledger amount is not a valid decimal"))
}

fn ledger_payment(
    payment_id: Uuid,
    method: String,
    amount: &str,
    reference: String,
) -> Result<LedgerPayment, StorageError> {
    Ok(LedgerPayment {
        payment_id,
        method,
        amount: decimal(amount)?,
        reference,
    })
}

fn entry(
    document_kind: LedgerDocumentKind,
    document_id: Uuid,
    bill_date: String,
    reference: String,
    bill_total: Decimal,
    payments: Vec<LedgerPayment>,
    paid: Decimal,
    balance: Decimal,
    completed_at_ms: i64,
) -> LedgerEntry {
    LedgerEntry {
        document_kind,
        document_id,
        bill_date,
        reference,
        bill_total,
        payments,
        paid,
        balance,
        running_balance: Decimal::ZERO,
        completed_at_ms,
    }
}

/// Decorate the public entry with the fields the read model sorts on. The
/// `bool` is `true` for an undated bill so undated entries sort last.
fn sort_key(entry: &LedgerEntry) -> (bool, String, i64, u8, Uuid) {
    let date = bill_date_key(&entry.bill_date);
    let kind_rank = match entry.document_kind {
        LedgerDocumentKind::Purchase => 0,
        LedgerDocumentKind::Sale => 1,
    };
    (
        date.is_none(),
        date.unwrap_or_default(),
        entry.completed_at_ms,
        kind_rank,
        entry.document_id,
    )
}

impl LocalStore {
    /// Builds the combined supplier/customer ledger from the existing
    /// completed purchase and credit-sale facts.
    ///
    /// This is a pure read: completing or editing a bill automatically changes
    /// this result on the next call, so existing data needs no backfill. Drafts
    /// and cash sales never appear.
    pub fn ledger_book(&self) -> Result<LedgerBook, StorageError> {
        let mut pending = Vec::new();
        self.collect_purchase_entries(&mut pending)?;
        self.collect_credit_sale_entries(&mut pending)?;
        Ok(build_book(pending))
    }

    fn collect_purchase_entries(
        &self,
        pending: &mut Vec<PendingEntry>,
    ) -> Result<(), StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT d.id, d.bill_date, d.supplier_invoice_number,
                    c.supplier_party_id, p.name, d.supplier_name_text,
                    c.state_json, c.completed_at_ms
             FROM purchase_documents AS d
             JOIN purchase_completions AS c
               ON c.document_id = d.id AND c.revision = d.current_completed_revision
             LEFT JOIN parties AS p ON p.id = c.supplier_party_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;

        for row in rows {
            let (
                document_id,
                bill_date,
                invoice_number,
                party_id,
                party_name,
                supplier_name_text,
                state_json,
                completed_at_ms,
            ) = row?;
            let document_id = Uuid::parse_str(&document_id).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            let party_id = Uuid::parse_str(&party_id).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    3,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            let state: PurchaseCompletionState = serde_json::from_str(&state_json)?;
            let payments = state
                .payments
                .into_iter()
                .map(|payment| {
                    ledger_payment(
                        payment.payment_id,
                        payment.method,
                        &payment.amount,
                        payment.reference,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            let display_name = party_name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(supplier_name_text);
            pending.push(PendingEntry {
                party_key: PartyKey::Id(party_id),
                party_id: Some(party_id),
                party_name: display_name,
                entry: entry(
                    LedgerDocumentKind::Purchase,
                    document_id,
                    bill_date,
                    invoice_number,
                    decimal(&state.payable)?,
                    payments,
                    decimal(&state.paid)?,
                    decimal(&state.balance)?,
                    completed_at_ms,
                ),
            });
        }
        Ok(())
    }

    fn collect_credit_sale_entries(
        &self,
        pending: &mut Vec<PendingEntry>,
    ) -> Result<(), StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT d.id, d.bill_date, d.sale_number,
                    c.customer_party_id, p.name, d.customer_name_text,
                    c.state_json, c.completed_at_ms
             FROM sale_documents AS d
             JOIN sale_completions AS c
               ON c.document_id = d.id AND c.revision = d.current_completed_revision
             LEFT JOIN parties AS p ON p.id = c.customer_party_id
             WHERE lower(trim(d.payment_mode)) = 'credit'",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;

        for row in rows {
            let (
                document_id,
                bill_date,
                sale_number,
                linked_party_id,
                linked_party_name,
                customer_name_text,
                state_json,
                completed_at_ms,
            ) = row?;
            let document_id = Uuid::parse_str(&document_id).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            let linked_party_id = linked_party_id
                .map(|raw| {
                    Uuid::parse_str(&raw).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })
                })
                .transpose()?;
            let state: SaleCompletionState = serde_json::from_str(&state_json)?;
            let payments = state
                .payments
                .into_iter()
                .map(|payment| {
                    ledger_payment(
                        payment.payment_id,
                        payment.method,
                        &payment.amount,
                        payment.reference,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            let captured_name = customer_name_text.trim().to_owned();
            let (party_key, party_id, display_name) = match linked_party_id {
                Some(id) => (
                    PartyKey::Id(id),
                    Some(id),
                    linked_party_name
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or(captured_name),
                ),
                None => {
                    if captured_name.is_empty() {
                        // No party and no customer text: there is nobody to
                        // attribute this receivable to, so it cannot appear in
                        // a party book. Cash sales are already excluded above.
                        continue;
                    }
                    (
                        PartyKey::Name(captured_name.to_lowercase()),
                        None,
                        captured_name,
                    )
                }
            };
            pending.push(PendingEntry {
                party_key,
                party_id,
                party_name: display_name,
                entry: entry(
                    LedgerDocumentKind::Sale,
                    document_id,
                    bill_date,
                    sale_number,
                    decimal(&state.total)?,
                    payments,
                    decimal(&state.paid)?,
                    decimal(&state.balance)?,
                    completed_at_ms,
                ),
            });
        }
        Ok(())
    }
}

fn build_book(pending: Vec<PendingEntry>) -> LedgerBook {
    let mut grouped: BTreeMap<PartyKey, PartyAccumulator> = BTreeMap::new();
    for PendingEntry {
        party_key,
        party_id,
        party_name,
        entry,
    } in pending
    {
        let accumulator = grouped
            .entry(party_key)
            .or_insert_with(|| PartyAccumulator {
                party_id,
                party_name: party_name.clone(),
                has_purchase: false,
                has_sale: false,
                entries: Vec::new(),
            });
        if accumulator.party_name.trim().is_empty() {
            accumulator.party_name = party_name;
        }
        match entry.document_kind {
            LedgerDocumentKind::Purchase => accumulator.has_purchase = true,
            LedgerDocumentKind::Sale => accumulator.has_sale = true,
        }
        accumulator.entries.push(entry);
    }

    let mut parties = Vec::with_capacity(grouped.len());
    for accumulator in grouped.into_values() {
        let mut entries = accumulator.entries;
        entries.sort_by_key(sort_key);
        let mut running = Decimal::ZERO;
        for entry in &mut entries {
            let delta = match entry.document_kind {
                LedgerDocumentKind::Purchase => entry.balance,
                LedgerDocumentKind::Sale => -entry.balance,
            };
            running += delta;
            entry.running_balance = running;
        }
        let party_kind = match (accumulator.has_purchase, accumulator.has_sale) {
            (true, true) => LedgerPartyKind::SupplierAndCustomer,
            (true, false) => LedgerPartyKind::Supplier,
            (false, true) => LedgerPartyKind::Customer,
            (false, false) => continue,
        };
        parties.push(LedgerParty {
            party_id: accumulator.party_id,
            party_name: accumulator.party_name,
            party_kind,
            closing_balance: running,
            entries,
        });
    }
    parties.sort_by(|left, right| {
        left.party_name
            .to_lowercase()
            .cmp(&right.party_name.to_lowercase())
            .then_with(|| left.party_id.cmp(&right.party_id))
    });

    let mut total_payable = Decimal::ZERO;
    let mut total_receivable = Decimal::ZERO;
    for party in &parties {
        if party.closing_balance > Decimal::ZERO {
            total_payable += party.closing_balance;
        } else if party.closing_balance < Decimal::ZERO {
            total_receivable += -party.closing_balance;
        }
    }

    LedgerBook {
        parties,
        total_payable,
        total_receivable,
        net_balance: total_payable - total_receivable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::purchase_completion::{CompletePurchaseBill, PurchasePaymentInput};
    use crate::purchase_document::{
        IdentityResolution, PurchaseAttribution, SavePurchaseCapture,
        capture_from_ui_snapshot as capture_purchase_from_ui_snapshot,
    };
    use crate::sale_completion::{CompleteSaleBill, SalePaymentInput};
    use crate::sale_document::{
        PaymentMode, SaleCapture, capture_from_ui_snapshot as capture_sale_from_ui_snapshot,
    };
    use crate::storage::AuditActor;
    use rusqlite::params;
    use serde_json::json;

    fn attribution() -> PurchaseAttribution {
        PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        }
    }

    fn item(store: &LocalStore, name: &str) -> Uuid {
        let item_id = Uuid::new_v4();
        store
            .connection
            .execute(
                "INSERT INTO items (id, name, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, 1, 1)",
                params![item_id.to_string(), name],
            )
            .unwrap();
        item_id
    }

    fn party(store: &mut LocalStore, name: &str) -> Uuid {
        store
            .create_party(name, None, None, None, None, AuditActor::default())
            .unwrap()
    }

    fn purchase_capture(
        document_id: Uuid,
        invoice: &str,
        date: &str,
        supplier: &str,
        quantity: &str,
        rate: &str,
    ) -> crate::purchase_document::PurchaseCapture {
        let snapshot = json!({
            "supplier": {
                "invoice_number": invoice,
                "bill_date": date,
                "payment_mode": "credit",
                "supplier_name": supplier
            },
            "bill": {
                "discount_mode": "percent",
                "discount_value": "0",
                "freight": "0",
                "roundoff": ""
            },
            "lines": [{
                "seq": 1,
                "barcode": "BC-P",
                "item_name": "Ledger Book",
                "group": "books",
                "hsn": "4901",
                "qty": quantity,
                "rate": rate,
                "discount_mode": "percent",
                "discount_value": "0",
                "tax_mode": "sgst_cgst",
                "sgst": "0",
                "cgst": "0",
                "igst": "0",
                "mrp": "150",
                "selling_price": "140",
                "stickers": "0"
            }]
        });
        capture_purchase_from_ui_snapshot(document_id, &snapshot).unwrap()
    }

    fn complete_purchase(
        store: &mut LocalStore,
        supplier_party: Uuid,
        item_id: Uuid,
        invoice: &str,
        date: &str,
        quantity: &str,
        rate: &str,
        payments: Vec<PurchasePaymentInput>,
    ) -> Uuid {
        let document_id = Uuid::new_v4();
        let mut capture = purchase_capture(document_id, invoice, date, "Supplier", quantity, rate);
        capture.supplier.party_id = Some(supplier_party);
        capture.lines[0].item_id = Some(item_id);
        capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
        store
            .complete_purchase_bill(CompletePurchaseBill {
                command_id: Uuid::new_v4(),
                document_id,
                expected_revision: 0,
                expected_completed_revision: 0,
                capture,
                attribution: attribution(),
                payments,
                allow_duplicate_invoice: true,
            })
            .unwrap();
        document_id
    }

    fn save_purchase_draft(store: &mut LocalStore, invoice: &str, supplier: &str) -> Uuid {
        let document_id = Uuid::new_v4();
        let capture = purchase_capture(document_id, invoice, "01/12/2026", supplier, "1", "100");
        store
            .save_purchase_capture(SavePurchaseCapture {
                command_id: Uuid::new_v4(),
                expected_revision: 0,
                capture,
                attribution: attribution(),
            })
            .unwrap();
        document_id
    }

    fn sale_capture(
        document_id: Uuid,
        number: &str,
        date: &str,
        customer: &str,
        mode: &str,
        quantity: &str,
        rate: &str,
    ) -> SaleCapture {
        let snapshot = json!({
            "customer": {
                "customer_name": customer,
                "sale_number": number,
                "bill_date": date,
                "payment_mode": mode
            },
            "bill": {
                "discount_mode": "percent",
                "discount_value": "0",
                "freight": "0",
                "roundoff": ""
            },
            "lines": [{
                "seq": 1,
                "barcode": "BC-S",
                "item_name": "Ledger Notebook",
                "group": "books",
                "qty": quantity,
                "rate": rate,
                "discount_mode": "percent",
                "discount_value": "0",
                "mrp": "150"
            }]
        });
        capture_sale_from_ui_snapshot(document_id, &snapshot).unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn complete_sale(
        store: &mut LocalStore,
        customer_party: Option<Uuid>,
        item_id: Uuid,
        number: &str,
        date: &str,
        customer: &str,
        mode: &str,
        quantity: &str,
        rate: &str,
        payments: Vec<SalePaymentInput>,
    ) -> Uuid {
        let document_id = Uuid::new_v4();
        let mut capture = sale_capture(document_id, number, date, customer, mode, quantity, rate);
        capture.customer.party_id = customer_party;
        capture.lines[0].item_id = Some(item_id);
        capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
        store
            .complete_sale_bill(CompleteSaleBill {
                command_id: Uuid::new_v4(),
                document_id,
                expected_revision: 0,
                expected_completed_revision: 0,
                capture,
                attribution: attribution(),
                payments,
                allow_duplicate_sale_number: true,
            })
            .unwrap();
        document_id
    }

    fn save_sale_draft(store: &mut LocalStore, number: &str, customer: &str) -> Uuid {
        let document_id = Uuid::new_v4();
        let capture = sale_capture(
            document_id,
            number,
            "01/12/2026",
            customer,
            "cash",
            "1",
            "100",
        );
        store
            .save_sale_capture(crate::storage::SaveSaleCapture {
                command_id: Uuid::new_v4(),
                expected_revision: 0,
                capture,
                attribution: attribution(),
            })
            .unwrap();
        document_id
    }

    fn payment_input(payment_id: Uuid, method: &str, amount: &str) -> PurchasePaymentInput {
        PurchasePaymentInput {
            payment_id,
            method: method.into(),
            amount: amount.into(),
            reference: format!("ref-{method}"),
        }
    }

    fn sale_payment_input(payment_id: Uuid, method: &str, amount: &str) -> SalePaymentInput {
        SalePaymentInput {
            payment_id,
            method: method.into(),
            amount: amount.into(),
            reference: format!("ref-{method}"),
        }
    }

    #[test]
    fn completed_purchase_shows_total_payments_and_running_balance() {
        let mut store = LocalStore::in_memory().unwrap();
        let supplier = party(&mut store, "North Books");
        let item_id = item(&store, "Ledger Book");
        complete_purchase(
            &mut store,
            supplier,
            item_id,
            "P-1",
            "01/12/2026",
            "2",
            "100",
            vec![payment_input(Uuid::new_v4(), "cash", "40")],
        );

        let book = store.ledger_book().unwrap();
        assert_eq!(book.parties.len(), 1);
        let ledger_party = &book.parties[0];
        assert_eq!(ledger_party.party_id, Some(supplier));
        assert_eq!(ledger_party.party_name, "North Books");
        assert_eq!(ledger_party.party_kind, LedgerPartyKind::Supplier);
        assert_eq!(ledger_party.entries.len(), 1);

        let entry = &ledger_party.entries[0];
        assert_eq!(entry.document_kind, LedgerDocumentKind::Purchase);
        assert_eq!(entry.reference, "P-1");
        assert_eq!(entry.bill_total, Decimal::from(200));
        assert_eq!(entry.paid, Decimal::from(40));
        assert_eq!(entry.balance, Decimal::from(160));
        assert_eq!(entry.running_balance, Decimal::from(160));
        assert_eq!(entry.payments.len(), 1);
        assert_eq!(entry.payments[0].method, "cash");
        assert_eq!(entry.payments[0].amount, Decimal::from(40));
        assert_eq!(ledger_party.closing_balance, Decimal::from(160));
        assert_eq!(book.total_payable, Decimal::from(160));
        assert_eq!(book.total_receivable, Decimal::ZERO);
        assert_eq!(book.net_balance, Decimal::from(160));
    }

    #[test]
    fn credit_sale_appears_as_a_receivable_with_payments() {
        let mut store = LocalStore::in_memory().unwrap();
        let customer = party(&mut store, "South School");
        let item_id = item(&store, "Ledger Notebook");
        complete_sale(
            &mut store,
            Some(customer),
            item_id,
            "S-1",
            "05/12/2026",
            "South School",
            "credit",
            "1",
            "150",
            vec![sale_payment_input(Uuid::new_v4(), "upi", "50")],
        );

        let book = store.ledger_book().unwrap();
        assert_eq!(book.parties.len(), 1);
        let ledger_party = &book.parties[0];
        assert_eq!(ledger_party.party_id, Some(customer));
        assert_eq!(ledger_party.party_kind, LedgerPartyKind::Customer);
        let entry = &ledger_party.entries[0];
        assert_eq!(entry.document_kind, LedgerDocumentKind::Sale);
        assert_eq!(entry.reference, "S-1");
        assert_eq!(entry.bill_total, Decimal::from(150));
        assert_eq!(entry.paid, Decimal::from(50));
        assert_eq!(entry.balance, Decimal::from(100));
        assert_eq!(entry.running_balance, Decimal::from(-100));
        assert_eq!(entry.payments[0].method, "upi");
        assert_eq!(ledger_party.closing_balance, Decimal::from(-100));
        assert_eq!(book.total_payable, Decimal::ZERO);
        assert_eq!(book.total_receivable, Decimal::from(100));
        assert_eq!(book.net_balance, Decimal::from(-100));
    }

    #[test]
    fn cash_sales_are_excluded_even_for_a_linked_customer() {
        let mut store = LocalStore::in_memory().unwrap();
        let customer = party(&mut store, "Walk-in Counter");
        let item_id = item(&store, "Ledger Notebook");
        complete_sale(
            &mut store,
            Some(customer),
            item_id,
            "S-CASH",
            "05/12/2026",
            "Walk-in Counter",
            "cash",
            "1",
            "150",
            vec![sale_payment_input(Uuid::new_v4(), "cash", "150")],
        );
        complete_sale(
            &mut store,
            None,
            item_id,
            "S-WALKIN",
            "05/12/2026",
            "",
            "cash",
            "1",
            "150",
            vec![sale_payment_input(Uuid::new_v4(), "cash", "150")],
        );

        let book = store.ledger_book().unwrap();
        assert!(book.parties.is_empty());
        assert_eq!(book.total_payable, Decimal::ZERO);
        assert_eq!(book.total_receivable, Decimal::ZERO);
    }

    #[test]
    fn running_balance_accumulates_chronologically_per_party() {
        let mut store = LocalStore::in_memory().unwrap();
        let supplier = party(&mut store, "North Books");
        let item_id = item(&store, "Ledger Book");
        complete_purchase(
            &mut store,
            supplier,
            item_id,
            "P-1",
            "01/12/2026",
            "1",
            "100",
            vec![],
        );
        complete_purchase(
            &mut store,
            supplier,
            item_id,
            "P-2",
            "02/12/2026",
            "2",
            "100",
            vec![payment_input(Uuid::new_v4(), "bank", "50")],
        );

        let book = store.ledger_book().unwrap();
        assert_eq!(book.parties.len(), 1);
        let entries = &book.parties[0].entries;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].reference, "P-1");
        assert_eq!(entries[0].running_balance, Decimal::from(100));
        assert_eq!(entries[1].reference, "P-2");
        assert_eq!(entries[1].balance, Decimal::from(150));
        assert_eq!(entries[1].running_balance, Decimal::from(250));
        assert_eq!(book.parties[0].closing_balance, Decimal::from(250));
    }

    #[test]
    fn multiple_parties_keep_independent_balances() {
        let mut store = LocalStore::in_memory().unwrap();
        let supplier_a = party(&mut store, "Alpha Books");
        let supplier_b = party(&mut store, "Beta Books");
        let customer = party(&mut store, "Gamma School");
        let item_id = item(&store, "Ledger Book");
        complete_purchase(
            &mut store,
            supplier_a,
            item_id,
            "P-A",
            "01/12/2026",
            "1",
            "100",
            vec![],
        );
        complete_purchase(
            &mut store,
            supplier_b,
            item_id,
            "P-B",
            "02/12/2026",
            "3",
            "100",
            vec![],
        );
        complete_sale(
            &mut store,
            Some(customer),
            item_id,
            "S-G",
            "03/12/2026",
            "Gamma School",
            "credit",
            "1",
            "80",
            vec![],
        );

        let book = store.ledger_book().unwrap();
        assert_eq!(book.parties.len(), 3);
        let a = book
            .parties
            .iter()
            .find(|party| party.party_id == Some(supplier_a))
            .unwrap();
        let b = book
            .parties
            .iter()
            .find(|party| party.party_id == Some(supplier_b))
            .unwrap();
        let c = book
            .parties
            .iter()
            .find(|party| party.party_id == Some(customer))
            .unwrap();
        assert_eq!(a.closing_balance, Decimal::from(100));
        assert_eq!(b.closing_balance, Decimal::from(300));
        assert_eq!(c.closing_balance, Decimal::from(-80));
        assert_eq!(book.total_payable, Decimal::from(400));
        assert_eq!(book.total_receivable, Decimal::from(80));
        assert_eq!(book.net_balance, Decimal::from(320));
    }

    #[test]
    fn draft_purchase_and_sale_bills_are_excluded() {
        let mut store = LocalStore::in_memory().unwrap();
        save_purchase_draft(&mut store, "P-DRAFT", "Draft Supplier");
        save_sale_draft(&mut store, "S-DRAFT", "Draft Customer");

        let book = store.ledger_book().unwrap();
        assert!(book.parties.is_empty());
        assert_eq!(book.net_balance, Decimal::ZERO);
    }

    #[test]
    fn a_party_on_both_sides_gets_one_combined_signed_balance() {
        let mut store = LocalStore::in_memory().unwrap();
        let both = party(&mut store, "Combined Traders");
        let item_id = item(&store, "Ledger Book");
        complete_purchase(
            &mut store,
            both,
            item_id,
            "P-C",
            "01/12/2026",
            "2",
            "100",
            vec![],
        );
        complete_sale(
            &mut store,
            Some(both),
            item_id,
            "S-C",
            "02/12/2026",
            "Combined Traders",
            "credit",
            "1",
            "50",
            vec![],
        );

        let book = store.ledger_book().unwrap();
        assert_eq!(book.parties.len(), 1);
        let ledger_party = &book.parties[0];
        assert_eq!(
            ledger_party.party_kind,
            LedgerPartyKind::SupplierAndCustomer
        );
        assert_eq!(ledger_party.closing_balance, Decimal::from(150));
        assert_eq!(ledger_party.entries.len(), 2);
        assert_eq!(ledger_party.entries[0].running_balance, Decimal::from(200));
        assert_eq!(ledger_party.entries[1].running_balance, Decimal::from(150));
    }

    #[test]
    fn unlinked_credit_sale_is_attributed_to_its_captured_customer_name() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = item(&store, "Ledger Notebook");
        complete_sale(
            &mut store,
            None,
            item_id,
            "S-TEXT",
            "05/12/2026",
            "Named Customer",
            "credit",
            "1",
            "90",
            vec![],
        );

        let book = store.ledger_book().unwrap();
        assert_eq!(book.parties.len(), 1);
        assert_eq!(book.parties[0].party_id, None);
        assert_eq!(book.parties[0].party_name, "Named Customer");
        assert_eq!(book.parties[0].party_kind, LedgerPartyKind::Customer);
        assert_eq!(book.parties[0].closing_balance, Decimal::from(-90));
    }

    #[test]
    fn payment_mode_key_is_case_insensitive_when_selecting_credit_sales() {
        let mut store = LocalStore::in_memory().unwrap();
        let customer = party(&mut store, "Case School");
        let item_id = item(&store, "Ledger Notebook");
        complete_sale(
            &mut store,
            Some(customer),
            item_id,
            "S-CASE",
            "05/12/2026",
            "Case School",
            "credit",
            "1",
            "90",
            vec![],
        );
        store
            .connection
            .execute(
                "UPDATE sale_documents SET payment_mode = 'Credit' WHERE sale_number = 'S-CASE'",
                [],
            )
            .unwrap();

        let book = store.ledger_book().unwrap();
        assert_eq!(book.parties.len(), 1);
        assert_eq!(book.parties[0].closing_balance, Decimal::from(-90));
    }

    #[test]
    fn ledger_is_derived_read_only_and_does_not_depend_on_saved_document_state() {
        // A completed bill edited afterwards keeps its last completed entry;
        // the ledger reads the completion, never recomputes from current input.
        let mut store = LocalStore::in_memory().unwrap();
        let supplier = party(&mut store, "North Books");
        let item_id = item(&store, "Ledger Book");
        let document_id = complete_purchase(
            &mut store,
            supplier,
            item_id,
            "P-EDIT",
            "01/12/2026",
            "1",
            "100",
            vec![],
        );
        let before = store.ledger_book().unwrap();
        assert_eq!(before.parties[0].entries[0].bill_total, Decimal::from(100));

        // Saving an edit without completing it must not change the ledger.
        let mut capture =
            purchase_capture(document_id, "P-EDIT", "01/12/2026", "Supplier", "3", "100");
        capture.supplier.party_id = Some(supplier);
        capture.lines[0].item_id = Some(item_id);
        capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
        store
            .save_purchase_capture(SavePurchaseCapture {
                command_id: Uuid::new_v4(),
                expected_revision: 1,
                capture,
                attribution: attribution(),
            })
            .unwrap();

        let after = store.ledger_book().unwrap();
        assert_eq!(after.parties[0].entries[0].bill_total, Decimal::from(100));
        assert_eq!(after.parties[0].entries[0].balance, Decimal::from(100));
    }

    #[test]
    fn sale_payment_mode_field_is_stored_and_read_case_insensitively() {
        // Guard the schema assumption: the column really is `payment_mode` on
        // sale_documents and stores the typed lowercase key.
        let mut store = LocalStore::in_memory().unwrap();
        let capture = sale_capture(
            Uuid::new_v4(),
            "S-MODE",
            "05/12/2026",
            "Mode School",
            "credit",
            "1",
            "10",
        );
        assert_eq!(capture.payment_mode, PaymentMode::Credit);
        store
            .save_sale_capture(crate::storage::SaveSaleCapture {
                command_id: Uuid::new_v4(),
                expected_revision: 0,
                capture,
                attribution: attribution(),
            })
            .unwrap();
        let stored: String = store
            .connection
            .query_row(
                "SELECT payment_mode FROM sale_documents WHERE sale_number = 'S-MODE'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, "credit");
    }
}
