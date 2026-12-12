//! Global item search and per-item movement read model.
//!
//! This is a pure read model over the catalog (`items`), the current stock
//! quantity (`item_stock`) and the two posted stock-movement fact tables
//! (`purchase_stock_movements`, `sale_stock_movements`). Nothing here prices an
//! item, posts stock, or writes to any table; the movement rows are exactly the
//! deltas recorded by completed purchase and sale bills.
//!
//! # Search rule
//!
//! * The item **name** matches as a literal, case-insensitive substring.
//! * The **barcode** matches as a literal, case-insensitive *prefix*; a scanned
//!   full barcode therefore matches its item exactly (and any longer code that
//!   begins with the same text, mirroring scanner lookup expectations).
//! * `%` and `_` are ordinary characters, escaped through `LIKE … ESCAPE '\'`,
//!   so a typed code is never silently interpreted as a wildcard.
//! * A blank query lists the active catalog by name (NOCASE), bounded by
//!   [`MAX_SEARCH_LIMIT`].
//!
//! Only `items.is_active = 1` rows are considered, matching the Stock page.
//!
//! # Quantities
//!
//! `on_hand` is read verbatim from `item_stock`; a missing row reads as `"0"`
//! (the same rule as the stock read model — a never-completed item is truly
//! empty). `sold` is the net quantity sold: the negated sum of every posted
//! `sale_stock_movements.quantity_delta` for the item. Because sales store
//! negative deltas and re-completions store only the difference, the sum is the
//! honest net sold quantity, not a line count or a re-computed bill total.

use std::collections::BTreeMap;

use rusqlite::OptionalExtension;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::*;

/// One catalog item match with its current stock position.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemSearchResult {
    pub item_id: Uuid,
    pub item_name: String,
    /// The item's single catalog barcode; `None` when blank.
    pub barcode: Option<String>,
    /// Current `item_stock.quantity` as a canonical decimal string, or `"0"`
    /// when the item has never been touched by a completion.
    pub on_hand: String,
    /// Net quantity sold across posted sale movements, canonical decimal
    /// string. `"0"` when the item has no sale movement.
    pub sold: String,
}

/// One posted stock movement for an item: the purchase or sale bill revision
/// that changed its quantity, and the signed delta that revision applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemMovement {
    pub kind: HistoryDocumentKind,
    pub document_id: Uuid,
    /// The document revision whose completion posted this delta.
    pub revision: i64,
    /// Supplier invoice number (purchase) or sale number (sale); may be blank.
    pub number: String,
    /// Live party display when linked, else the captured raw name text.
    pub party_name: Option<String>,
    pub bill_date: String,
    /// Signed quantity delta exactly as posted: purchases are positive,
    /// sales are negative.
    pub quantity_delta: String,
    /// `saved_at_ms` of the revision that posted the movement.
    pub posted_at_ms: i64,
}

fn exact_decimal(raw: &str, message: &'static str) -> Result<Decimal, StorageError> {
    Decimal::from_str_exact(raw.trim()).map_err(|_| StorageError::CorruptDocument(message))
}

fn canonical(value: Decimal) -> String {
    value.normalize().to_string()
}

fn uuid_column(raw: &str) -> Result<Uuid, rusqlite::Error> {
    Uuid::parse_str(raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })
}

/// Load `on_hand` and net `sold` for the supplied items in two set-based
/// queries, then assemble rows in the supplied order.
fn collect_rows(
    connection: &Connection,
    items: Vec<(Uuid, String, Option<String>)>,
) -> Result<Vec<ItemSearchResult>, StorageError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = items.iter().map(|(id, _, _)| id.to_string()).collect();
    let placeholders = vec!["?"; ids.len()].join(", ");

    let mut quantities: BTreeMap<Uuid, String> = BTreeMap::new();
    {
        let sql =
            format!("SELECT item_id, quantity FROM item_stock WHERE item_id IN ({placeholders})");
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(ids.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (item_id, quantity) = row?;
            quantities.insert(uuid_column(&item_id)?, quantity);
        }
    }

    let mut sold: BTreeMap<Uuid, Decimal> = BTreeMap::new();
    {
        let sql = format!(
            "SELECT item_id, quantity_delta FROM sale_stock_movements
             WHERE item_id IN ({placeholders})"
        );
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(ids.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (item_id, quantity_delta) = row?;
            let item_id = uuid_column(&item_id)?;
            let delta = exact_decimal(
                &quantity_delta,
                "stored sale stock movement is not an exact decimal",
            )?;
            let total = sold
                .get(&item_id)
                .copied()
                .unwrap_or(Decimal::ZERO)
                .checked_add(delta)
                .ok_or(StorageError::CorruptDocument(
                    "sale stock movement sum overflows decimal range",
                ))?;
            sold.insert(item_id, total);
        }
    }

    Ok(items
        .into_iter()
        .map(|(item_id, item_name, barcode)| {
            let on_hand = quantities
                .get(&item_id)
                .cloned()
                .unwrap_or_else(|| "0".to_owned());
            let net_sold = sold.get(&item_id).copied().unwrap_or(Decimal::ZERO);
            ItemSearchResult {
                item_id,
                item_name,
                barcode,
                on_hand,
                sold: canonical(-net_sold),
            }
        })
        .collect())
}

fn item_columns(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String, Option<String>)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}

impl LocalStore {
    /// Search active catalog items by name substring and/or barcode prefix.
    ///
    /// A blank `query` lists the active catalog by name. `limit` is clamped to
    /// `1..=MAX_SEARCH_LIMIT`; results are ordered by item name (NOCASE) then
    /// id, so equal names stay stable and distinct.
    pub fn search_items(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ItemSearchResult>, StorageError> {
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT) as i64;
        let trimmed = query.trim();
        let items: Vec<(String, String, Option<String>)> = if trimmed.is_empty() {
            let mut statement = self.connection.prepare(
                "SELECT id, name, barcode FROM items
                 WHERE is_active = 1
                 ORDER BY name COLLATE NOCASE, id
                 LIMIT ?1",
            )?;
            statement
                .query_map([limit], item_columns)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            let name_pattern = format!("%{}%", escape_like(trimmed));
            let barcode_pattern = format!("{}%", escape_like(trimmed));
            let mut statement = self.connection.prepare(
                "SELECT id, name, barcode FROM items
                 WHERE is_active = 1
                   AND (name COLLATE NOCASE LIKE ?1 ESCAPE '\\'
                        OR (barcode IS NOT NULL
                            AND barcode COLLATE NOCASE LIKE ?2 ESCAPE '\\'))
                 ORDER BY name COLLATE NOCASE, id
                 LIMIT ?3",
            )?;
            statement
                .query_map(params![name_pattern, barcode_pattern, limit], item_columns)?
                .collect::<Result<Vec<_>, _>>()?
        };

        let mut parsed = Vec::with_capacity(items.len());
        for (id, name, barcode) in items {
            parsed.push((uuid_column(&id)?, name, barcode));
        }
        collect_rows(&self.connection, parsed)
    }

    /// One active item's search row, used to refresh an open detail view.
    ///
    /// `None` when the item does not exist or is inactive — the same rows the
    /// listing never contains.
    pub fn item_search_row(&self, item_id: Uuid) -> Result<Option<ItemSearchResult>, StorageError> {
        let item = self
            .connection
            .query_row(
                "SELECT id, name, barcode FROM items WHERE id = ?1 AND is_active = 1",
                [item_id.to_string()],
                item_columns,
            )
            .optional()?;
        let Some((id, name, barcode)) = item else {
            return Ok(None);
        };
        let item_id = uuid_column(&id)?;
        Ok(
            collect_rows(&self.connection, vec![(item_id, name, barcode)])?
                .into_iter()
                .next(),
        )
    }

    /// Every posted stock movement for one item, newest revision first.
    ///
    /// One row per (document, completed revision) delta, joined to the live
    /// document header for the number, party display and bill date. Purchase
    /// and sale rows are unified so the caller can open either through the
    /// existing History document callback.
    pub fn item_movements(&self, item_id: Uuid) -> Result<Vec<ItemMovement>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT 'purchase' AS kind, pm.document_id AS document_id,
                    pm.revision AS revision,
                    d.supplier_invoice_number,
                    COALESCE(p.name, NULLIF(d.supplier_name_text, '')),
                    d.bill_date, pm.quantity_delta, pr.saved_at_ms AS posted_at_ms
             FROM purchase_stock_movements AS pm
             JOIN purchase_documents AS d ON d.id = pm.document_id
             JOIN purchase_document_revisions AS pr
                  ON pr.document_id = pm.document_id AND pr.revision = pm.revision
             LEFT JOIN parties AS p ON p.id = d.supplier_party_id
             WHERE pm.item_id = ?1
             UNION ALL
             SELECT 'sale', sm.document_id, sm.revision,
                    d.sale_number,
                    COALESCE(p.name, NULLIF(d.customer_name_text, '')),
                    d.bill_date, sm.quantity_delta, sr.saved_at_ms
             FROM sale_stock_movements AS sm
             JOIN sale_documents AS d ON d.id = sm.document_id
             JOIN sale_document_revisions AS sr
                  ON sr.document_id = sm.document_id AND sr.revision = sm.revision
             LEFT JOIN parties AS p ON p.id = d.customer_party_id
             WHERE sm.item_id = ?1
             ORDER BY posted_at_ms DESC, kind, document_id, revision",
        )?;
        let rows = statement.query_map([item_id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;

        let mut movements = Vec::new();
        for row in rows {
            let (
                kind,
                document_id,
                revision,
                number,
                party_name,
                bill_date,
                quantity_delta,
                posted_at_ms,
            ) = row?;
            let kind = match kind.as_str() {
                "purchase" => HistoryDocumentKind::Purchase,
                "sale" => HistoryDocumentKind::Sale,
                _ => {
                    return Err(StorageError::CorruptDocument(
                        "item movement has an unknown document kind",
                    ));
                }
            };
            let delta = exact_decimal(
                &quantity_delta,
                "stored stock movement quantity is not an exact decimal",
            )?;
            movements.push(ItemMovement {
                kind,
                document_id: uuid_column(&document_id)?,
                revision,
                number,
                party_name,
                bill_date,
                quantity_delta: canonical(delta),
                posted_at_ms,
            });
        }
        Ok(movements)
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

    fn deactivate(store: &LocalStore, item_id: Uuid) {
        store
            .connection
            .execute(
                "UPDATE items SET is_active = 0 WHERE id = ?1",
                [item_id.to_string()],
            )
            .unwrap();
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

    fn purchase_request(
        document_id: Uuid,
        bill_date: &str,
        item_id: Uuid,
        quantity: &str,
        rate: &str,
    ) -> CompletePurchaseBill {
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
            "lines": [{
                "seq": 1,
                "barcode": "BC-P",
                "item_name": "Search Book",
                "group": "books",
                "size": "M",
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
        let mut capture = capture_purchase_from_ui_snapshot(document_id, &snapshot).unwrap();
        capture.lines[0].item_id = Some(item_id);
        capture.lines[0].identity_resolution = IdentityResolution::ExactBarcode;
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
                "item_name": "Search Book",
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

    fn ids(results: &[ItemSearchResult]) -> Vec<Uuid> {
        results.iter().map(|row| row.item_id).collect()
    }

    #[test]
    fn search_matches_name_substring_and_barcode_prefix_case_insensitively() {
        let store = LocalStore::in_memory().unwrap();
        let book = insert_item(&store, "History Book", Some("890123"));
        let notebook = insert_item(&store, "history notebook", Some("HIST-99"));
        let atlas = insert_item(&store, "World Atlas", None);
        let hidden = insert_item(&store, "History Hidden", Some("890999"));
        deactivate(&store, hidden);

        // Name substring, case-insensitive, inactive items excluded.
        let rows = store.search_items("HISTORY", MAX_SEARCH_LIMIT).unwrap();
        assert_eq!(ids(&rows), vec![book, notebook]);

        // Barcode prefix (a scanned full code matches exactly).
        let rows = store.search_items("8901", MAX_SEARCH_LIMIT).unwrap();
        assert_eq!(ids(&rows), vec![book]);
        let rows = store.search_items("890123", MAX_SEARCH_LIMIT).unwrap();
        assert_eq!(ids(&rows), vec![book]);
        // A barcode *suffix* is not a match, and the item name has no "90123".
        assert!(
            store
                .search_items("90123", MAX_SEARCH_LIMIT)
                .unwrap()
                .is_empty()
        );

        // A blank query lists every active item by name (NOCASE).
        let rows = store.search_items("   ", MAX_SEARCH_LIMIT).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(!rows.iter().any(|row| row.item_id == hidden));
        assert_eq!(
            rows.iter()
                .map(|row| row.item_name.as_str())
                .collect::<Vec<_>>(),
            vec!["History Book", "history notebook", "World Atlas"]
        );

        // `%` and `_` are literals, never wildcards.
        let literal = insert_item(&store, "100% Cotton", None);
        let rows = store.search_items("%", MAX_SEARCH_LIMIT).unwrap();
        assert_eq!(ids(&rows), vec![literal]);
        assert!(
            store
                .search_items("_", MAX_SEARCH_LIMIT)
                .unwrap()
                .is_empty()
        );
        assert!(atlas != literal);
    }

    #[test]
    fn search_reports_on_hand_and_net_sold_from_posted_movements() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Search Book", Some("BC-1"));
        complete_purchase(
            &mut store,
            purchase_request(Uuid::new_v4(), "01/12/2026", item_id, "5", "100"),
        );
        complete_sale(&mut store, item_id, "2", "140");

        let row = store.item_search_row(item_id).unwrap().unwrap();
        assert_eq!(row.on_hand, "3", "purchase +5 then sale -2");
        assert_eq!(row.sold, "2", "net sold is the negated sale delta sum");

        // An item with no completion still reports its seeded stock and zero
        // sold, exactly like the stock read model's missing-row rule.
        let seeded = insert_item(&store, "Seeded", None);
        seed_stock(&store, seeded, "7");
        let row = store.item_search_row(seeded).unwrap().unwrap();
        assert_eq!(row.on_hand, "7");
        assert_eq!(row.sold, "0");

        assert!(store.item_search_row(Uuid::new_v4()).unwrap().is_none());
        deactivate(&store, seeded);
        assert!(store.item_search_row(seeded).unwrap().is_none());
    }

    #[test]
    fn item_movements_list_purchases_and_sales_newest_first_with_documents() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "Search Book", Some("BC-1"));
        let purchase = complete_purchase(
            &mut store,
            purchase_request(Uuid::new_v4(), "01/12/2026", item_id, "5", "100"),
        );
        let sale = complete_sale(&mut store, item_id, "2", "140");

        // Pin the recorded revision timestamps so ordering is unambiguous.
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

        let movements = store.item_movements(item_id).unwrap();
        assert_eq!(movements.len(), 2);

        assert_eq!(movements[0].kind, HistoryDocumentKind::Sale);
        assert_eq!(movements[0].document_id, sale);
        assert_eq!(movements[0].revision, 1);
        assert_eq!(movements[0].number, "S-1");
        assert_eq!(movements[0].party_name.as_deref(), Some("Walk-in"));
        assert_eq!(movements[0].quantity_delta, "-2");
        assert_eq!(movements[0].posted_at_ms, 2000);

        assert_eq!(movements[1].kind, HistoryDocumentKind::Purchase);
        assert_eq!(movements[1].document_id, purchase);
        assert_eq!(movements[1].number, "INV-V");
        assert_eq!(movements[1].party_name.as_deref(), Some("Vendor"));
        assert_eq!(movements[1].quantity_delta, "5");
        assert_eq!(movements[1].posted_at_ms, 1000);

        // An item no completion touched has no movement rows.
        let untouched = insert_item(&store, "Untouched", None);
        assert!(store.item_movements(untouched).unwrap().is_empty());
    }
}
