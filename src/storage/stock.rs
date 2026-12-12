//! Per-item stock read model (`docs/sale-document-contract.md` § Read models,
//! `docs/sale-rules.md` § Valuation and stock query).
//!
//! Pure reads only: on-hand quantity comes from `item_stock`, purchased/sold
//! totals and recency come from the two stock-movement fact tables, and
//! valuation rates come ONLY from the frozen completion snapshot of the current
//! completed purchase revision — never from a recomputation through today's
//! pricing engine.
//!
//! # Document provenance
//!
//! Each row carries the document that posted its **most recent stock movement**
//! (`last_movement_kind` + `last_movement_document_id`), so the Stock page can
//! open the underlying purchase or sale without inventing a second rule. Ties
//! on the recorded revision timestamp prefer the sale document (the outflow
//! that most recently changed the available quantity), then the lower document
//! UUID for determinism. An item with no completed movement has no document to
//! open.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::*;
use crate::purchase_completion::PurchaseCompletionState;
use crate::purchase_document::PurchaseCapture;

/// One stock-view row for an active catalog item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockRow {
    pub item_id: Uuid,
    pub item_name: String,
    /// The item's single catalog barcode (`items.barcode`); `None` when blank.
    pub barcode: Option<String>,
    /// Current on-hand stock quantity as a canonical decimal string.
    ///
    /// A missing `item_stock` row reads as `"0"`, not NULL: stock rows are
    /// created by purchase/sale completions, so a missing row means the item
    /// was never touched by a completion and its true quantity is zero. This is
    /// deliberately distinct from valuation, which stays optional — only
    /// prices are unknown, never quantities.
    ///
    /// The stored quantity is what completed purchase movements added minus
    /// what completed sale movements removed; `purchased_qty` / `sold_qty`
    /// report those two sides of the same ledger.
    pub on_hand_qty: String,
    /// Net quantity received by completed purchase movements, summed from
    /// `purchase_stock_movements.quantity_delta` across all revisions.
    ///
    /// Re-completing a purchase writes only the difference, so the sum is the
    /// net purchased quantity after completed edits. Drafts never contribute.
    pub purchased_qty: String,
    /// Net quantity sold by completed sale movements, summed from
    /// `sale_stock_movements.quantity_delta` (stored negative) and reported as
    /// a positive sold quantity.
    ///
    /// Re-completing a sale writes only the difference, so the sum is the net
    /// sold quantity after completed edits. Drafts never contribute.
    pub sold_qty: String,
    /// MAX(`saved_at_ms` of the revision that posted each movement) over
    /// `purchase_stock_movements` and `sale_stock_movements`.
    ///
    /// Completions are the only movement writers, and the completing
    /// revision's `saved_at_ms` records when the movement was posted, so this
    /// is the last stock-affecting activity in local wall-clock time. `None`
    /// when the item has no movement rows (including a stock row seeded
    /// without a completion).
    pub last_movement_at_ms: Option<i64>,
    /// Kind of document that posted `last_movement_at_ms`, when any movement
    /// exists. The Stock page opens this document from a row click.
    pub last_movement_kind: Option<HistoryDocumentKind>,
    /// That document's id; `None` exactly when `last_movement_kind` is `None`.
    pub last_movement_document_id: Option<Uuid>,
    /// Quantity × the item's unit net-of-GST rate (`unit_after_discount`),
    /// as a canonical decimal string. `None` for an item never priced by a
    /// completed purchase — the UI renders "—", never zero.
    pub valuation_net: Option<String>,
    /// Quantity × the same revision's GST-inclusive rate
    /// (`unit_including_gst`), canonical decimal string. `None` when unvalued.
    pub valuation_incl: Option<String>,
    /// The purchase document whose current completed revision set the
    /// valuation, so the UI can label "valued at last purchase on <date>".
    /// `None` when unvalued.
    pub valued_by_document_id: Option<Uuid>,
    /// That purchase document's bill-date text. `None` when unvalued.
    pub valued_by_bill_date: Option<String>,
}

/// Per-item valuation source resolved from the frozen snapshot.
struct ItemValuation {
    net: Decimal,
    incl: Decimal,
    document_id: Uuid,
    bill_date: String,
}

fn exact_decimal(raw: &str, message: &'static str) -> Result<Decimal, StorageError> {
    Decimal::from_str_exact(raw.trim()).map_err(|_| StorageError::CorruptDocument(message))
}

fn canonical(value: Decimal) -> String {
    value.normalize().to_string()
}

fn checked_mul(a: Decimal, b: Decimal) -> Result<Decimal, StorageError> {
    a.checked_mul(b).ok_or(StorageError::CorruptDocument(
        "stock valuation overflows decimal range",
    ))
}

fn checked_add(a: Decimal, b: Decimal) -> Result<Decimal, StorageError> {
    a.checked_add(b).ok_or(StorageError::CorruptDocument(
        "stock valuation overflows decimal range",
    ))
}

fn checked_sub(a: Decimal, b: Decimal) -> Result<Decimal, StorageError> {
    a.checked_sub(b).ok_or(StorageError::CorruptDocument(
        "stock movement total overflows decimal range",
    ))
}

fn uuid_column(raw: &str) -> Result<Uuid, rusqlite::Error> {
    Uuid::parse_str(raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })
}

/// Resolve each item's valuation from frozen purchase-completion snapshots.
///
/// Valuation source (`docs/sale-rules.md` § Valuation and stock query): the
/// unit rates are read ONLY from the frozen completion snapshot
/// (`purchase_completions.state_json` → `snapshot.lines[].unit_after_discount`
/// / `unit_including_gst`) of the document's *current completed revision*.
/// Nothing is recomputed through the pricing engine — editing item defaults,
/// or even the stored capture text, never moves a stored valuation, and a
/// superseded revision never sets one.
///
/// "Latest completed purchase" = the completed purchase whose
/// `purchase_completions.completed_at_ms` is greatest among documents whose
/// current completed revision prices the item. The recorded completion order —
/// not the bill-date text — decides recency, so a backdated bill completed
/// later still sets the item's latest cost. Ties on `completed_at_ms` break by
/// document UUID ascending for determinism.
///
/// When one completed revision prices the item on several lines, the rate is
/// the quantity-weighted average of that revision's lines, weighted by the
/// frozen line quantities: Σ(rate × qty) / Σ(qty). Division uses
/// `Decimal`'s maximal 28-significant-digit quotient, so the average is
/// deterministic; a revision whose lines sum to zero quantity does not set a
/// valuation and the scan continues to older purchases.
///
/// With `only` set, the scan stops as soon as that one item is valued.
fn compute_valuations(
    connection: &Connection,
    only: Option<Uuid>,
) -> Result<BTreeMap<Uuid, ItemValuation>, StorageError> {
    let mut statement = connection.prepare(
        "SELECT d.id, d.bill_date, c.state_json, r.capture_json
         FROM purchase_documents AS d
         JOIN purchase_completions AS c
              ON c.document_id = d.id AND c.revision = d.current_completed_revision
         JOIN purchase_document_revisions AS r
              ON r.document_id = d.id AND r.revision = d.current_completed_revision
         ORDER BY c.completed_at_ms DESC, d.id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;

    let mut valuations = BTreeMap::new();
    for row in rows {
        let (id, bill_date, state_json, capture_json) = row?;
        if only.is_some_and(|item| valuations.contains_key(&item)) {
            break;
        }
        let document_id = uuid_column(&id)?;
        let state: PurchaseCompletionState = serde_json::from_str(&state_json)?;
        let capture: PurchaseCapture = serde_json::from_str(&capture_json)?;

        // Group the revision's frozen lines per item. Line identity is the
        // capture line_id; the frozen snapshot carries the trusted rates.
        let mut per_item: BTreeMap<Uuid, Vec<(Decimal, Decimal, Decimal)>> = BTreeMap::new();
        for line in &capture.lines {
            let Some(item_id) = line.item_id else {
                return Err(StorageError::CorruptDocument(
                    "completed purchase line has no item",
                ));
            };
            let frozen = state
                .snapshot
                .lines
                .iter()
                .find(|frozen| frozen.line_id == line.line_id)
                .ok_or(StorageError::CorruptDocument(
                    "frozen valuation line is missing",
                ))?;
            per_item.entry(item_id).or_default().push((
                exact_decimal(
                    &frozen.unit_after_discount,
                    "frozen net-of-GST rate is not an exact decimal",
                )?,
                exact_decimal(
                    &frozen.unit_including_gst,
                    "frozen GST-inclusive rate is not an exact decimal",
                )?,
                exact_decimal(
                    &frozen.quantity,
                    "frozen valuation quantity is not an exact decimal",
                )?,
            ));
        }

        for (item_id, lines) in per_item {
            if valuations.contains_key(&item_id) {
                continue;
            }
            let mut weighted_net = Decimal::ZERO;
            let mut weighted_incl = Decimal::ZERO;
            let mut weight = Decimal::ZERO;
            for (net, incl, quantity) in &lines {
                weight = checked_add(weight, *quantity)?;
                weighted_net = checked_add(weighted_net, checked_mul(*net, *quantity)?)?;
                weighted_incl = checked_add(weighted_incl, checked_mul(*incl, *quantity)?)?;
            }
            if weight.is_zero() {
                continue;
            }
            let net = weighted_net
                .checked_div(weight)
                .ok_or(StorageError::CorruptDocument(
                    "stock valuation average overflows decimal range",
                ))?;
            let incl = weighted_incl
                .checked_div(weight)
                .ok_or(StorageError::CorruptDocument(
                    "stock valuation average overflows decimal range",
                ))?;
            valuations.insert(
                item_id,
                ItemValuation {
                    net,
                    incl,
                    document_id,
                    bill_date: bill_date.clone(),
                },
            );
        }
    }
    Ok(valuations)
}

/// Net movement totals plus the most recent movement's document provenance.
#[derive(Clone, Copy, Debug, Default)]
struct MovementFacts {
    /// Running sum of `purchase_stock_movements.quantity_delta` (positive for
    /// a purchase, possibly negative after a completed edit).
    purchased: Decimal,
    /// Running sum of `sale_stock_movements.quantity_delta` (stored negative).
    sold_delta: Decimal,
    /// `(saved_at_ms, kind, document_id)` of the most recent movement.
    last: Option<(i64, HistoryDocumentKind, Uuid)>,
}

/// Whether `candidate` should replace `current` as an item's last movement.
///
/// The recorded revision timestamp decides recency. Exact timestamp ties prefer
/// the sale document (the outflow the available quantity most recently
/// reflects), then the lower document UUID so the choice is deterministic.
fn movement_is_newer(
    candidate: (i64, HistoryDocumentKind, Uuid),
    current: (i64, HistoryDocumentKind, Uuid),
) -> bool {
    if candidate.0 != current.0 {
        return candidate.0 > current.0;
    }
    if candidate.1 != current.1 {
        return candidate.1 == HistoryDocumentKind::Sale;
    }
    candidate.2 < current.2
}

fn record_movement(
    facts: &mut BTreeMap<Uuid, MovementFacts>,
    item_id: Uuid,
    candidate: (i64, HistoryDocumentKind, Uuid),
    delta: Decimal,
) -> Result<(), StorageError> {
    let entry = facts.entry(item_id).or_default();
    match candidate.1 {
        HistoryDocumentKind::Purchase => entry.purchased = checked_add(entry.purchased, delta)?,
        HistoryDocumentKind::Sale => entry.sold_delta = checked_add(entry.sold_delta, delta)?,
    }
    if entry
        .last
        .is_none_or(|current| movement_is_newer(candidate, current))
    {
        entry.last = Some(candidate);
    }
    Ok(())
}

/// Sum both movement tables per item and keep the document that posted the
/// latest movement.
///
/// A movement's timestamp is the `saved_at_ms` of the revision that posted it;
/// completions are the only writers of either movement table. Revisions are
/// additive, so summing every row gives the net purchased/sold quantity after
/// completed edits.
fn movement_facts(
    connection: &Connection,
    only: Option<Uuid>,
) -> Result<BTreeMap<Uuid, MovementFacts>, StorageError> {
    let mut facts: BTreeMap<Uuid, MovementFacts> = BTreeMap::new();

    let purchase_sql = match only {
        Some(_) => {
            "SELECT pm.item_id, pr.saved_at_ms, pm.document_id, pm.quantity_delta
             FROM purchase_stock_movements AS pm
             JOIN purchase_document_revisions AS pr
                  ON pr.document_id = pm.document_id AND pr.revision = pm.revision
             WHERE pm.item_id = ?1"
        }
        None => {
            "SELECT pm.item_id, pr.saved_at_ms, pm.document_id, pm.quantity_delta
             FROM purchase_stock_movements AS pm
             JOIN purchase_document_revisions AS pr
                  ON pr.document_id = pm.document_id AND pr.revision = pm.revision"
        }
    };
    let mut statement = connection.prepare(purchase_sql)?;
    let rows: Vec<(String, i64, String, String)> = match only {
        Some(item) => statement
            .query_map([item.to_string()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?,
        None => statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?,
    };
    for (item_id, saved_at_ms, document_id, delta) in rows {
        record_movement(
            &mut facts,
            uuid_column(&item_id)?,
            (
                saved_at_ms,
                HistoryDocumentKind::Purchase,
                uuid_column(&document_id)?,
            ),
            exact_decimal(
                &delta,
                "purchase stock movement quantity is not an exact decimal",
            )?,
        )?;
    }

    let sale_sql = match only {
        Some(_) => {
            "SELECT sm.item_id, sr.saved_at_ms, sm.document_id, sm.quantity_delta
             FROM sale_stock_movements AS sm
             JOIN sale_document_revisions AS sr
                  ON sr.document_id = sm.document_id AND sr.revision = sm.revision
             WHERE sm.item_id = ?1"
        }
        None => {
            "SELECT sm.item_id, sr.saved_at_ms, sm.document_id, sm.quantity_delta
             FROM sale_stock_movements AS sm
             JOIN sale_document_revisions AS sr
                  ON sr.document_id = sm.document_id AND sr.revision = sm.revision"
        }
    };
    let mut statement = connection.prepare(sale_sql)?;
    let rows: Vec<(String, i64, String, String)> = match only {
        Some(item) => statement
            .query_map([item.to_string()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?,
        None => statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?,
    };
    for (item_id, saved_at_ms, document_id, delta) in rows {
        record_movement(
            &mut facts,
            uuid_column(&item_id)?,
            (
                saved_at_ms,
                HistoryDocumentKind::Sale,
                uuid_column(&document_id)?,
            ),
            exact_decimal(
                &delta,
                "sale stock movement quantity is not an exact decimal",
            )?,
        )?;
    }

    Ok(facts)
}

fn stock_rows_for(
    connection: &Connection,
    only: Option<Uuid>,
) -> Result<Vec<StockRow>, StorageError> {
    let item_sql = match only {
        Some(_) => "SELECT id, name, barcode FROM items WHERE id = ?1 AND is_active = 1",
        None => {
            "SELECT id, name, barcode FROM items WHERE is_active = 1
             ORDER BY name COLLATE NOCASE, id"
        }
    };
    let mut statement = connection.prepare(item_sql)?;
    let items: Vec<(String, String, Option<String>)> = match only {
        Some(item) => statement
            .query_map([item.to_string()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?,
        None => statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?,
    };
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let mut quantities: BTreeMap<Uuid, String> = BTreeMap::new();
    {
        let sql = match only {
            Some(_) => "SELECT item_id, quantity FROM item_stock WHERE item_id = ?1",
            None => "SELECT item_id, quantity FROM item_stock",
        };
        let mut statement = connection.prepare(sql)?;
        let rows: Vec<(String, String)> = match only {
            Some(item) => statement
                .query_map([item.to_string()], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?,
            None => statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?,
        };
        for (item_id, quantity) in rows {
            quantities.insert(uuid_column(&item_id)?, quantity);
        }
    }

    let facts = movement_facts(connection, only)?;
    let valuations = compute_valuations(connection, only)?;

    let mut rows = Vec::with_capacity(items.len());
    for (id, name, barcode) in items {
        let item_id = uuid_column(&id)?;
        let on_hand_qty = quantities
            .get(&item_id)
            .cloned()
            .unwrap_or_else(|| "0".to_owned());
        let quantity_value = exact_decimal(
            &on_hand_qty,
            "stored stock quantity is not an exact decimal",
        )?;
        let movement = facts.get(&item_id);
        let purchased_qty = canonical(movement.map_or(Decimal::ZERO, |facts| facts.purchased));
        let sold_qty = canonical(checked_sub(
            Decimal::ZERO,
            movement.map_or(Decimal::ZERO, |facts| facts.sold_delta),
        )?);
        let last = movement.and_then(|facts| facts.last);
        // Current quantity × the frozen latest-completed-purchase rates. A
        // negative quantity therefore yields a negative valuation; a zero
        // quantity yields an exact "0" (only unpriced items are `None`).
        let (valuation_net, valuation_incl, valued_by_document_id, valued_by_bill_date) =
            match valuations.get(&item_id) {
                Some(source) => (
                    Some(canonical(checked_mul(quantity_value, source.net)?)),
                    Some(canonical(checked_mul(quantity_value, source.incl)?)),
                    Some(source.document_id),
                    Some(source.bill_date.clone()),
                ),
                None => (None, None, None, None),
            };
        rows.push(StockRow {
            item_id,
            item_name: name,
            barcode,
            on_hand_qty,
            purchased_qty,
            sold_qty,
            last_movement_at_ms: last.map(|(saved_at_ms, _, _)| saved_at_ms),
            last_movement_kind: last.map(|(_, kind, _)| kind),
            last_movement_document_id: last.map(|(_, _, document_id)| document_id),
            valuation_net,
            valuation_incl,
            valued_by_document_id,
            valued_by_bill_date,
        });
    }
    Ok(rows)
}

impl LocalStore {
    /// Stock rows for every active catalog item, ordered by item name
    /// (NOCASE) then id.
    ///
    /// Each row carries the current on-hand quantity (see
    /// [`StockRow::on_hand_qty`] for the missing-row rule), the purchased and
    /// sold movement totals, the last movement's timestamp and document
    /// (across both movement tables), and the dual valuation from the current
    /// completed revision of the item's latest completed purchase. Valuation
    /// reads the frozen
    /// completion snapshot only; a corrupt stored snapshot surfaces as
    /// [`StorageError::Json`] instead of silently misvaluing.
    pub fn stock_rows(&self) -> Result<Vec<StockRow>, StorageError> {
        stock_rows_for(&self.connection, None)
    }

    /// Single-item variant of [`Self::stock_rows`].
    ///
    /// `None` when the item does not exist or is inactive (the listing never
    /// contains those either). The returned row is identical to the row the
    /// full listing would contain.
    pub fn stock_row_for_item(&self, item_id: Uuid) -> Result<Option<StockRow>, StorageError> {
        Ok(stock_rows_for(&self.connection, Some(item_id))?
            .into_iter()
            .next())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::purchase_completion::CompletePurchaseBill;
    use crate::purchase_document::{
        IdentityResolution, PurchaseAttribution,
        capture_from_ui_snapshot as capture_purchase_from_ui_snapshot,
    };
    use crate::sale_completion::CompleteSaleBill;
    use crate::sale_document::capture_from_ui_snapshot as capture_sale_from_ui_snapshot;
    use rusqlite::params;
    use serde_json::json;

    fn attribution() -> PurchaseAttribution {
        PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        }
    }

    fn insert_item(store: &LocalStore, name: &str, barcode: Option<&str>) -> Uuid {
        let item_id = Uuid::new_v4();
        store
            .connection
            .execute(
                "INSERT INTO items (id, name, barcode, is_active, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, 1, 1, 1)",
                params![item_id.to_string(), name, barcode],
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

    /// One purchase completion with N frozen lines: (item, quantity, rate,
    /// sgst %, cgst %).
    fn purchase_request(
        document_id: Uuid,
        bill_date: &str,
        lines: &[(Uuid, &str, &str, &str, &str)],
    ) -> CompletePurchaseBill {
        let json_lines: Vec<serde_json::Value> = lines
            .iter()
            .enumerate()
            .map(|(index, (_, quantity, rate, sgst, cgst))| {
                json!({
                    "seq": index + 1,
                    "barcode": format!("BC-{index}"),
                    "item_name": "Valued Book",
                    "group": "books",
                    "size": "M",
                    "hsn": "4901",
                    "qty": quantity,
                    "rate": rate,
                    "discount_mode": "percent",
                    "discount_value": "0",
                    "tax_mode": "sgst_cgst",
                    "sgst": sgst,
                    "cgst": cgst,
                    "igst": "0",
                    "mrp": "150",
                    "selling_price": "140",
                    "stickers": "0"
                })
            })
            .collect();
        let snapshot = json!({
            "supplier": {
                "invoice_number": "INV-V",
                "bill_date": bill_date,
                "payment_mode": "credit",
                "supplier_name": "Vendor"
            },
            "bill": {
                "discount_mode": "percent",
                "discount_value": "0",
                "freight": "0",
                "roundoff": ""
            },
            "lines": json_lines
        });
        let mut capture = capture_purchase_from_ui_snapshot(document_id, &snapshot).unwrap();
        for (index, (item_id, ..)) in lines.iter().enumerate() {
            capture.lines[index].item_id = Some(*item_id);
            capture.lines[index].identity_resolution = IdentityResolution::ExactBarcode;
        }
        CompletePurchaseBill {
            command_id: Uuid::new_v4(),
            document_id,
            expected_revision: 0,
            expected_completed_revision: 0,
            capture,
            attribution: attribution(),
            payments: vec![],
            allow_duplicate_invoice: true,
        }
    }

    fn complete_purchase(store: &mut LocalStore, request: CompletePurchaseBill) -> Uuid {
        let document_id = request.document_id;
        store.complete_purchase_bill(request).unwrap();
        document_id
    }

    /// Re-complete an existing purchase after loading its current capture and
    /// changing the first line's rate (a completed edit).
    fn re_complete_purchase(store: &mut LocalStore, document_id: Uuid, rate: &str) {
        let loaded = store.load_purchase_document(document_id).unwrap().unwrap();
        let expected_completed = store
            .load_purchase_completion_state(document_id)
            .unwrap()
            .map(|state| state.completed_revision)
            .unwrap_or(0);
        let mut capture = loaded.document.capture.clone();
        capture.lines[0].vendor_rate = rate.to_owned();
        store
            .complete_purchase_bill(CompletePurchaseBill {
                command_id: Uuid::new_v4(),
                document_id,
                expected_revision: loaded.document.revision,
                expected_completed_revision: expected_completed,
                capture,
                attribution: attribution(),
                payments: vec![],
                allow_duplicate_invoice: true,
            })
            .unwrap();
    }

    fn complete_sale(store: &mut LocalStore, item_id: Uuid, quantity: &str, rate: &str) -> Uuid {
        let document_id = Uuid::new_v4();
        let snapshot = json!({
            "customer": {
                "customer_name": "Walk-in",
                "sale_number": "S-1",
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
                "barcode": "BC-S",
                "item_name": "Valued Book",
                "group": "books",
                "qty": quantity,
                "rate": rate,
                "discount_mode": "percent",
                "discount_value": "0",
                "mrp": "150"
            }]
        });
        let mut capture = capture_sale_from_ui_snapshot(document_id, &snapshot).unwrap();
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
                payments: vec![],
                allow_duplicate_sale_number: true,
            })
            .unwrap();
        document_id
    }

    fn row_for(store: &LocalStore, item_id: Uuid) -> StockRow {
        store
            .stock_row_for_item(item_id)
            .unwrap()
            .expect("active item should have a stock row")
    }

    #[test]
    fn stock_rows_cover_active_items_only_with_zero_for_missing_stock() {
        let store = LocalStore::in_memory().unwrap();
        let zebra = insert_item(&store, "Zebra", Some("8900001"));
        let apple = insert_item(&store, "apple", None);
        let inactive = insert_item(&store, "Hidden", None);
        store
            .connection
            .execute(
                "UPDATE items SET is_active = 0 WHERE id = ?1",
                [inactive.to_string()],
            )
            .unwrap();

        let rows = store.stock_rows().unwrap();
        // Ordered by name NOCASE ("apple" before "Zebra"); the inactive item
        // never appears.
        assert_eq!(
            rows.iter().map(|row| row.item_id).collect::<Vec<_>>(),
            vec![apple, zebra]
        );
        assert_eq!(rows[0].on_hand_qty, "0");
        assert_eq!(rows[0].purchased_qty, "0");
        assert_eq!(rows[0].sold_qty, "0");
        assert_eq!(rows[0].last_movement_kind, None);
        assert_eq!(rows[0].last_movement_document_id, None);
        assert_eq!(rows[0].barcode, None);
        assert_eq!(rows[0].last_movement_at_ms, None);
        assert_eq!(rows[0].valuation_net, None);
        assert_eq!(rows[0].valuation_incl, None);
        assert_eq!(rows[1].barcode, Some("8900001".to_owned()));

        // The single-item variant mirrors the listing and returns None for
        // unknown or inactive ids.
        assert_eq!(store.stock_row_for_item(apple).unwrap().unwrap(), rows[0]);
        assert!(store.stock_row_for_item(inactive).unwrap().is_none());
        assert!(store.stock_row_for_item(Uuid::new_v4()).unwrap().is_none());
    }

    #[test]
    fn stock_rows_read_quantity_from_item_stock() {
        let store = LocalStore::in_memory().unwrap();
        let stocked = insert_item(&store, "Stocked", None);
        let never = insert_item(&store, "Never", None);
        seed_stock(&store, stocked, "7");

        assert_eq!(row_for(&store, stocked).on_hand_qty, "7");
        assert_eq!(row_for(&store, never).on_hand_qty, "0");
    }

    #[test]
    fn stock_rows_last_movement_is_the_max_across_purchase_and_sale_movements() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Moved", Some("BC-M"));
        let purchase = purchase_request(
            Uuid::new_v4(),
            "01/12/2026",
            &[(item_id, "2", "100", "0", "0")],
        );
        let document_id = complete_purchase(&mut store, purchase);
        complete_sale(&mut store, item_id, "1", "120");

        // Pin the recorded revision timestamps so the MAX is unambiguous.
        store
            .connection
            .execute(
                "UPDATE purchase_document_revisions SET saved_at_ms = 1000
                 WHERE document_id = ?1",
                [document_id.to_string()],
            )
            .unwrap();
        store
            .connection
            .execute("UPDATE sale_document_revisions SET saved_at_ms = 2000", [])
            .unwrap();
        assert_eq!(row_for(&store, item_id).last_movement_at_ms, Some(2000));

        // The older purchase becomes the latest movement when the sale's
        // revision timestamp is rewritten behind it.
        store
            .connection
            .execute("UPDATE sale_document_revisions SET saved_at_ms = 500", [])
            .unwrap();
        assert_eq!(row_for(&store, item_id).last_movement_at_ms, Some(1000));

        // A seeded stock row without any movement has no timestamp.
        let stocked_only = insert_item(&store, "Seeded", None);
        seed_stock(&store, stocked_only, "4");
        assert_eq!(row_for(&store, stocked_only).last_movement_at_ms, None);
    }

    #[test]
    fn stock_rows_value_from_the_latest_completed_purchase_weighted_by_quantity() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Weighted", None);
        // Two lines for the same item in one revision: net 100 and 200 at
        // 12% GST (112 and 224 inclusive), quantities 3 and 1.
        let document_id = Uuid::new_v4();
        complete_purchase(
            &mut store,
            purchase_request(
                document_id,
                "01/12/2026",
                &[
                    (item_id, "3", "100", "6", "6"),
                    (item_id, "1", "200", "6", "6"),
                ],
            ),
        );
        seed_stock(&store, item_id, "10");

        let row = row_for(&store, item_id);
        // Weighted net: (3*100 + 1*200) / 4 = 125 -> 10 x 125 = 1250.
        // Weighted incl: (3*112 + 1*224) / 4 = 140 -> 10 x 140 = 1400.
        assert_eq!(row.valuation_net, Some("1250".to_owned()));
        assert_eq!(row.valuation_incl, Some("1400".to_owned()));
        assert_eq!(row.valued_by_document_id, Some(document_id));
        assert_eq!(row.valued_by_bill_date, Some("01/12/2026".to_owned()));
        assert_eq!(row.on_hand_qty, "10");
    }

    #[test]
    fn stock_rows_valuation_follows_the_current_completed_revision_after_recompletion() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Recompleted", None);
        let document_id = Uuid::new_v4();
        complete_purchase(
            &mut store,
            purchase_request(
                document_id,
                "01/12/2026",
                &[(item_id, "2", "100", "0", "0")],
            ),
        );
        seed_stock(&store, item_id, "4");
        assert_eq!(
            row_for(&store, item_id).valuation_net,
            Some("400".to_owned())
        );

        // Edit and re-complete: the new current completed revision (2) prices
        // at 200; the superseded revision must not leak through.
        re_complete_purchase(&mut store, document_id, "200");
        let row = row_for(&store, item_id);
        assert_eq!(row.valuation_net, Some("800".to_owned()));
        assert_eq!(row.valuation_incl, Some("800".to_owned()));
        assert_eq!(row.valued_by_document_id, Some(document_id));
    }

    #[test]
    fn stock_rows_valuation_follows_the_most_recent_completion_across_documents() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Multi", None);
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        complete_purchase(
            &mut store,
            purchase_request(first, "01/12/2026", &[(item_id, "1", "100", "0", "0")]),
        );
        complete_purchase(
            &mut store,
            purchase_request(second, "02/12/2026", &[(item_id, "1", "250", "0", "0")]),
        );
        // Pin the recorded completion order: first=1000, second=2000.
        store
            .connection
            .execute(
                "UPDATE purchase_completions SET completed_at_ms = 1000 WHERE document_id = ?1",
                [first.to_string()],
            )
            .unwrap();
        store
            .connection
            .execute(
                "UPDATE purchase_completions SET completed_at_ms = 2000 WHERE document_id = ?1",
                [second.to_string()],
            )
            .unwrap();
        seed_stock(&store, item_id, "3");
        assert_eq!(
            row_for(&store, item_id).valuation_net,
            Some("750".to_owned())
        );
        assert_eq!(row_for(&store, item_id).valued_by_document_id, Some(second));

        // Completing the older document again (a completed edit) makes it the
        // most recent completion and its new rate wins.
        re_complete_purchase(&mut store, first, "300");
        store
            .connection
            .execute(
                "UPDATE purchase_completions SET completed_at_ms = 3000
                 WHERE document_id = ?1 AND revision = 2",
                [first.to_string()],
            )
            .unwrap();
        let row = row_for(&store, item_id);
        assert_eq!(row.valuation_net, Some("900".to_owned()));
        assert_eq!(row.valued_by_document_id, Some(first));
    }

    #[test]
    fn stock_rows_unpriced_items_are_none_and_drafts_value_nothing() {
        let mut store = LocalStore::in_memory().unwrap();
        let never = insert_item(&store, "Never", None);
        let draft_only = insert_item(&store, "DraftOnly", None);
        // A saved (never completed) purchase draft must not value anything or
        // touch stock.
        let draft_capture = purchase_request(
            Uuid::new_v4(),
            "01/12/2026",
            &[(draft_only, "2", "100", "0", "0")],
        )
        .capture;
        store
            .save_purchase_capture(SavePurchaseCapture {
                command_id: Uuid::new_v4(),
                expected_revision: 0,
                capture: draft_capture,
                attribution: attribution(),
            })
            .unwrap();

        let rows = store.stock_rows().unwrap();
        let never_row = rows.iter().find(|row| row.item_id == never).unwrap();
        let draft_row = rows.iter().find(|row| row.item_id == draft_only).unwrap();
        assert_eq!(never_row.valuation_net, None);
        assert_eq!(never_row.valuation_incl, None);
        assert_eq!(never_row.valued_by_document_id, None);
        assert_eq!(draft_row.valuation_net, None);
        assert_eq!(draft_row.on_hand_qty, "0", "drafts never touch stock");
    }

    #[test]
    fn stock_rows_negative_quantity_yields_negative_valuation() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Oversold", None);
        complete_purchase(
            &mut store,
            purchase_request(
                Uuid::new_v4(),
                "01/12/2026",
                &[(item_id, "2", "100", "0", "0")],
            ),
        );
        complete_sale(&mut store, item_id, "5", "120");

        let row = row_for(&store, item_id);
        assert_eq!(row.on_hand_qty, "-3");
        assert_eq!(row.valuation_net, Some("-300".to_owned()));
        assert_eq!(row.valuation_incl, Some("-300".to_owned()));
    }

    #[test]
    fn stock_rows_read_the_frozen_snapshot_even_when_the_capture_text_changes() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Frozen", None);
        let document_id = Uuid::new_v4();
        complete_purchase(
            &mut store,
            purchase_request(
                document_id,
                "01/12/2026",
                &[(item_id, "2", "100", "0", "0")],
            ),
        );
        seed_stock(&store, item_id, "2");

        // Rewrite the stored capture rate without touching the frozen
        // snapshot. A recompute-through-the-engine implementation would now
        // report 999; the snapshot reader must keep reporting 100.
        let loaded = store.load_purchase_document(document_id).unwrap().unwrap();
        let mut capture = loaded.document.capture.clone();
        capture.lines[0].vendor_rate = "999".to_owned();
        store
            .connection
            .execute(
                "UPDATE purchase_document_revisions SET capture_json = ?2
                 WHERE document_id = ?1 AND revision = 1",
                params![
                    document_id.to_string(),
                    serde_json::to_string(&capture).unwrap()
                ],
            )
            .unwrap();

        let row = row_for(&store, item_id);
        assert_eq!(row.valuation_net, Some("200".to_owned()));
        assert_eq!(row.valuation_incl, Some("200".to_owned()));
    }

    /// Re-complete an existing sale after loading its current capture and
    /// changing the first line's quantity (a completed edit).
    fn re_complete_sale(store: &mut LocalStore, document_id: Uuid, quantity: &str) {
        let loaded = store.load_sale_document(document_id).unwrap().unwrap();
        let expected_completed = store
            .load_sale_completion_state(document_id)
            .unwrap()
            .map(|state| state.completed_revision)
            .unwrap_or(0);
        let mut capture = loaded.document.capture.clone();
        capture.lines[0].quantity = quantity.to_owned();
        store
            .complete_sale_bill(CompleteSaleBill {
                command_id: Uuid::new_v4(),
                document_id,
                expected_revision: loaded.document.revision,
                expected_completed_revision: expected_completed,
                capture,
                attribution: attribution(),
                payments: vec![],
                allow_duplicate_sale_number: true,
            })
            .unwrap();
    }

    #[test]
    fn stock_rows_report_purchased_sold_and_on_hand_quantities() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Ledger", Some("BC-L"));
        complete_purchase(
            &mut store,
            purchase_request(
                Uuid::new_v4(),
                "01/12/2026",
                &[(item_id, "5", "100", "0", "0")],
            ),
        );
        complete_sale(&mut store, item_id, "2", "120");

        let row = row_for(&store, item_id);
        assert_eq!(row.purchased_qty, "5");
        assert_eq!(row.sold_qty, "2");
        assert_eq!(row.on_hand_qty, "3");
        // The stored on-hand quantity is the movement ledger's difference.
        assert_eq!(
            exact_decimal(&row.purchased_qty, "purchased").unwrap()
                - exact_decimal(&row.sold_qty, "sold").unwrap(),
            exact_decimal(&row.on_hand_qty, "on hand").unwrap()
        );

        // A never-moved item reports zero on both sides, never `None`.
        let never = insert_item(&store, "Never", None);
        let never_row = row_for(&store, never);
        assert_eq!(never_row.purchased_qty, "0");
        assert_eq!(never_row.sold_qty, "0");
        assert_eq!(never_row.on_hand_qty, "0");
    }

    #[test]
    fn stock_rows_sold_qty_is_net_of_completed_sale_edits() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Edited", None);
        complete_purchase(
            &mut store,
            purchase_request(
                Uuid::new_v4(),
                "01/12/2026",
                &[(item_id, "5", "100", "0", "0")],
            ),
        );
        let sale = complete_sale(&mut store, item_id, "3", "120");
        assert_eq!(row_for(&store, item_id).sold_qty, "3");
        assert_eq!(row_for(&store, item_id).on_hand_qty, "2");

        // Reducing the sold line writes a positive reversal movement; the sum
        // of movement deltas must report the net one unit sold.
        re_complete_sale(&mut store, sale, "1");
        let row = row_for(&store, item_id);
        assert_eq!(row.purchased_qty, "5");
        assert_eq!(row.sold_qty, "1");
        assert_eq!(row.on_hand_qty, "4");
    }

    #[test]
    fn stock_rows_carry_the_document_of_the_latest_stock_movement() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Provenance", None);
        let purchase = complete_purchase(
            &mut store,
            purchase_request(
                Uuid::new_v4(),
                "01/12/2026",
                &[(item_id, "2", "100", "0", "0")],
            ),
        );
        let sale = complete_sale(&mut store, item_id, "1", "120");

        store
            .connection
            .execute(
                "UPDATE purchase_document_revisions SET saved_at_ms = 1000
                 WHERE document_id = ?1",
                [purchase.to_string()],
            )
            .unwrap();
        store
            .connection
            .execute("UPDATE sale_document_revisions SET saved_at_ms = 2000", [])
            .unwrap();
        let row = row_for(&store, item_id);
        assert_eq!(row.last_movement_at_ms, Some(2000));
        assert_eq!(row.last_movement_kind, Some(HistoryDocumentKind::Sale));
        assert_eq!(row.last_movement_document_id, Some(sale));

        // The older purchase becomes the latest movement when the sale's
        // revision timestamp is rewritten behind it.
        store
            .connection
            .execute("UPDATE sale_document_revisions SET saved_at_ms = 500", [])
            .unwrap();
        let row = row_for(&store, item_id);
        assert_eq!(row.last_movement_at_ms, Some(1000));
        assert_eq!(row.last_movement_kind, Some(HistoryDocumentKind::Purchase));
        assert_eq!(row.last_movement_document_id, Some(purchase));

        // An exact timestamp tie prefers the sale document, deterministically.
        store
            .connection
            .execute("UPDATE sale_document_revisions SET saved_at_ms = 1000", [])
            .unwrap();
        let row = row_for(&store, item_id);
        assert_eq!(row.last_movement_kind, Some(HistoryDocumentKind::Sale));
        assert_eq!(row.last_movement_document_id, Some(sale));

        // A seeded stock row without any movement has no document to open.
        let seeded = insert_item(&store, "Seeded", None);
        seed_stock(&store, seeded, "4");
        let row = row_for(&store, seeded);
        assert_eq!(row.last_movement_at_ms, None);
        assert_eq!(row.last_movement_kind, None);
        assert_eq!(row.last_movement_document_id, None);
    }
}
