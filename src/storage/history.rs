//! Combined purchase+sale transaction history read model
//! (`docs/sale-document-contract.md` § Read models).
//!
//! One union query over `purchase_documents` and `sale_documents` — the
//! template is `search_purchase_documents_in_range`, NOT `purchase_history`
//! (which is per-revision audit history for a single document and must never
//! be used as the bill list). Legacy v1 `purchase_bills` rows are never mixed
//! in, exactly like the typed purchase search.
//!
//! This module is a pure read model plus the `history_tabs` preference CRUD:
//! it writes nothing to documents, completions, or stock.

use rusqlite::types::Value;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::*;
use crate::purchase_completion::PurchaseCompletionState;
use crate::sale_completion::SaleCompletionState;

/// Which document kinds a history view (or tab) includes.
///
/// Serialized lowercase into `history_tabs.filter_json`; the implicit
/// built-in "All" tab is exactly [`HistoryFilter::default`] and is provided by
/// the UI — it is never stored in the `history_tabs` table and cannot be
/// deleted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryKindFilter {
    #[default]
    All,
    Purchase,
    Sale,
}

/// Which completion statuses a history view (or tab) includes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryStatusFilter {
    #[default]
    All,
    Draft,
    Completed,
}

/// The typed filter payload stored in `history_tabs.filter_json`.
///
/// Every field carries a serde default so a payload written by an older build
/// (or a hand-edited one) still deserializes: missing fields fall back to the
/// All-equivalent value. Unknown *fields* are ignored (forward-compatible);
/// unknown kind/status *values* fail deserialization, which
/// [`LocalStore::list_history_tabs`] turns into the All filter plus a visible
/// `parse_warning` — never a panic, never a silently dropped tab.
///
/// Date bounds are the same inclusive day-first `dd/mm/yyyy` text the entry
/// fields use; the query is a literal, case-insensitive substring matched
/// against the number, captured/live party names, and captured/current linked
/// phone, where `%` and `_` are
/// ordinary characters (escaped `LIKE … ESCAPE`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFilter {
    #[serde(default)]
    pub kind: HistoryKindFilter,
    #[serde(default)]
    pub status: HistoryStatusFilter,
    /// Inclusive lower bill-date bound, day-first text; `None` is an open end.
    #[serde(default)]
    pub from_date: Option<String>,
    /// Inclusive upper bill-date bound, day-first text; `None` is an open end.
    #[serde(default)]
    pub to_date: Option<String>,
    /// Literal, case-insensitive substring over number, captured/live party
    /// names, and current linked party phone.
    #[serde(default)]
    pub query: Option<String>,
    /// Payment method (the stored `purchase_payments.method` /
    /// `sale_payments.method` text) that at least one active payment on the
    /// document's current/last completed revision must carry. `None` (or blank
    /// text) means any method, including bills with no payment at all.
    #[serde(default)]
    pub payment_method: Option<String>,
    /// Sale-only filter: the fiscal year start (`2025` for `25-26`) recorded on
    /// the sale document. `None` means any fiscal year. Purchases are not
    /// affected by this field, matching the sale-only period metadata.
    #[serde(default)]
    pub fiscal_year_start: Option<i32>,
    /// Sale-only filter: the internal fiscal quarter (`1..=4`; Q1 = Apr–Jun,
    /// Q2 = Jul–Sep, Q3 = Oct–Dec, Q4 = Jan–Mar). Out-of-range values are
    /// ignored rather than matching nothing. Never part of a sale number.
    #[serde(default)]
    pub quarter: Option<u8>,
}

/// The kind of one history row's document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryDocumentKind {
    Purchase,
    Sale,
}

/// History status, deliberately binary (`docs/sale-rules.md` § History).
///
/// `Completed` when `current_completed_revision IS NOT NULL`, `Draft`
/// otherwise. A completed bill that has been re-opened for editing stays
/// `Completed` — its last completed revision still stands. This is coarser
/// than the purchase search's four editing statuses on purpose: history lists
/// bills, not editing states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryStatus {
    Draft,
    Completed,
}

/// One fiscal period that exists on at least one sale document, for populating
/// the History quarter filter. Quarter is internal filtering metadata and never
/// appears in a sale number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SalePeriod {
    /// Gregorian year in which the fiscal year starts (April), e.g. `2025`.
    pub fiscal_year_start: i32,
    /// Indian fiscal quarter, `1..=4` (Q1 = Apr–Jun … Q4 = Jan–Mar).
    pub quarter: u8,
}

/// One combined history row: one per typed document, purchases and sales
/// together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRow {
    pub document_id: Uuid,
    pub kind: HistoryDocumentKind,
    /// Supplier invoice number (purchases) or sale number (sales). May be
    /// blank: drafts sit unnumbered until completion allocates/accepts one.
    pub number: String,
    /// Live party name when a party is linked, else the captured raw text
    /// (`customer_name_text` / `supplier_name_text`); `None` when both are
    /// blank. Party contacts are live/current references, never snapshots.
    pub party_name: Option<String>,
    pub bill_date: String,
    pub status: HistoryStatus,
    /// Current (latest saved) revision of the document.
    pub revision: i64,
    /// Revision of the most recent completed state, distinct from a newer
    /// editable draft revision. Adjustments must reference this revision.
    pub current_completed_revision: Option<i64>,
    /// Frozen `saved_payable` (purchases) / `saved_total` (sales) of the
    /// current revision; `None` for an unpriced draft.
    pub total: Option<String>,
    /// Amount paid per the current completion state; `None` while the bill
    /// has never been completed.
    pub paid: Option<String>,
    /// Outstanding balance per the current completion state; `None` while the
    /// bill has never been completed.
    pub balance: Option<String>,
}

/// One user-defined history filter tab (device-local preference persisted in
/// the inventory database, `history_tabs` table from migration 0006).
///
/// The implicit built-in "All" tab is rendered by the UI from
/// [`HistoryFilter::default`] and is never stored here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryTab {
    pub id: Uuid,
    /// Trimmed, non-blank label.
    pub label: String,
    pub filter: HistoryFilter,
    /// `Some` when the stored `filter_json` could not be deserialized and the
    /// tab fell back to the All-equivalent default filter. The tab is never
    /// dropped and never panics; the warning text is meant to be surfaced
    /// next to the tab. `None` on a clean read.
    pub parse_warning: Option<String>,
    /// Dense position (0-based, contiguous across all stored tabs).
    pub position: usize,
    /// Last local write to this row (`now_ms` at create/rename/reorder).
    pub updated_at_ms: i64,
}

/// Build one union branch (identical column order in both branches so the
/// outer wrapper and ORDER BY are uniform). The text clause is included only
/// when a query is bound; date clauses mirror the template's
/// `(?N IS NULL OR …)` shape. `{BILL_DATE_KEY_SQL}` references `d.bill_date`,
/// and every branch aliases its document table as `d`.
#[allow(clippy::too_many_arguments)]
fn history_branch_sql(
    documents_table: &str,
    completions_table: &str,
    payments_table: &str,
    party_column: &str,
    name_text_column: &str,
    contact_text_column: &str,
    number_column: &str,
    total_column: &str,
    kind_literal: &str,
    status: HistoryStatusFilter,
    pattern_index: Option<usize>,
    method_index: Option<usize>,
    fiscal_year_index: Option<usize>,
    quarter_index: Option<usize>,
    from_index: usize,
    to_index: usize,
) -> String {
    let status_condition = match status {
        HistoryStatusFilter::All => String::new(),
        HistoryStatusFilter::Draft => " AND d.current_completed_revision IS NULL".to_owned(),
        HistoryStatusFilter::Completed => {
            " AND d.current_completed_revision IS NOT NULL".to_owned()
        }
    };
    // Active payments are exactly the last completed revision's set: an edit
    // that has not been completed leaves the previous completion's active rows
    // untouched, and a re-completion voids the old set before inserting the new
    // one. Matching the stored method text case-insensitively keeps the derived
    // method list usable even when older rows were written with different case.
    let method_condition = match method_index {
        Some(index) => format!(
            " AND EXISTS (SELECT 1 FROM {payments} AS pay
                           WHERE pay.document_id = d.id AND pay.status = 'active'
                             AND pay.method = ?{index} COLLATE NOCASE)",
            payments = payments_table,
            index = index,
        ),
        None => String::new(),
    };
    // Sale-only fiscal period tags. Both placeholders are always bound together
    // for the sale branch (NULL means "any"), so the shared statement can bind
    // once for every branch. The purchase branch passes `None` and is never
    // restricted by these tags.
    let period_condition = match (fiscal_year_index, quarter_index) {
        (Some(year_index), Some(quarter_index)) => format!(
            " AND (?{year_index} IS NULL OR d.fiscal_year_start = ?{year_index})
              AND (?{quarter_index} IS NULL OR d.fiscal_quarter = ?{quarter_index})",
        ),
        _ => String::new(),
    };
    let text_condition = match pattern_index {
        Some(index) => format!(
            " (d.{number} COLLATE NOCASE LIKE ?{index} ESCAPE '\\'
               OR d.{name_text} COLLATE NOCASE LIKE ?{index} ESCAPE '\\'
               OR p.name COLLATE NOCASE LIKE ?{index} ESCAPE '\\'
               OR d.{contact_text} COLLATE NOCASE LIKE ?{index} ESCAPE '\\'
               OR p.phone COLLATE NOCASE LIKE ?{index} ESCAPE '\\')
             AND",
            number = number_column,
            name_text = name_text_column,
            contact_text = contact_text_column,
            index = index,
        ),
        None => String::new(),
    };
    format!(
        "SELECT d.id, '{kind}' AS kind, d.{number_sql} AS number_text,
                COALESCE(p.name, NULLIF(d.{name_sql}, '')) AS party_name,
                d.bill_date, d.current_revision AS revision, d.{total} AS total,
                d.current_completed_revision AS completed_revision, d.updated_at_ms,
                c.state_json
         FROM {documents} AS d
         LEFT JOIN parties AS p ON p.id = d.{party}
         LEFT JOIN {completions} AS c
                ON c.document_id = d.id AND c.revision = d.current_completed_revision
         WHERE {text_condition}(?{from} IS NULL OR {BILL_DATE_KEY_SQL} >= ?{from})
           AND (?{to} IS NULL OR {BILL_DATE_KEY_SQL} <= ?{to}){status}{method}{period}",
        kind = kind_literal,
        documents = documents_table,
        completions = completions_table,
        party = party_column,
        number_sql = number_column,
        name_sql = name_text_column,
        total = total_column,
        text_condition = text_condition,
        from = from_index,
        to = to_index,
        status = status_condition,
        method = method_condition,
        period = period_condition,
    )
}

impl LocalStore {
    /// Combined purchase+sale history: one row per typed document, newest
    /// first.
    ///
    /// # Ordering
    ///
    /// Deliberately identical to `search_purchase_documents_in_range`:
    /// newest-updated first (`updated_at_ms DESC`), tie-broken by document
    /// UUID so pagination is deterministic across pages. `updated_at_ms` is
    /// the wall-clock save of the document's current revision — both draft
    /// saves and completions bump it — so a re-edited old bill floats back up.
    /// Bill-date text is NOT the ordering key, and this is a database-local
    /// order, not a global or cross-device one.
    ///
    /// # Filters
    ///
    /// All [`HistoryFilter`] fields are optional and combinable. Kind and
    /// status are exact enums; the date bounds are inclusive and parsed the
    /// same way as the purchase search (`purchase_date::parse_day_first`, so
    /// ISO `yyyy-mm-dd` text also matches); blank or unrecognised bound text
    /// silently drops that bound — the template's behavior, kept verbatim so
    /// both entry paths agree. The query is a literal, case-insensitive
    /// substring over the number, captured/current party names, and
    /// captured/current party phone with `%` and `_` matched literally via
    /// `LIKE … ESCAPE '\'`. A chosen payment method
    /// (`payment_method`) keeps only documents whose current/last completed
    /// revision has at least one active payment row (`status = 'active'`) with
    /// that method; blank or `None` places no method restriction. The match is
    /// case-insensitive against the stored method text.
    ///
    /// The sale-only `fiscal_year_start`/`quarter` fields restrict only the SALE
    /// branch (quarter `1..=4` is the internal Indian fiscal quarter; an
    /// out-of-range value is ignored). Purchases are never restricted by these
    /// tags, matching the fact that fiscal period metadata exists only on sale
    /// documents. NULL period columns (blank/unparseable bill dates, old rows
    /// before backfill) remain visible whenever no period filter is supplied.
    ///
    /// # Paid/balance
    ///
    /// Parsed from the current completion's frozen `state_json`
    /// (`PurchaseCompletionState` / `SaleCompletionState`), the same way
    /// `load_purchase_completion_state` reads it; `None` for drafts. A
    /// completed-then-edited bill keeps the paid/balance of its last completed
    /// revision even while its current revision is a draft. Unparseable stored
    /// state fails the whole query with [`StorageError::Json`] rather than
    /// silently hiding amounts.
    ///
    /// # Pagination
    ///
    /// `offset` skips already-loaded rows so the UI can append another page;
    /// `limit` is clamped to `1..=MAX_SEARCH_LIMIT`. The UI detects a further
    /// page by requesting one extra row and truncating, mirroring the
    /// purchase-search page pattern.
    pub fn search_history(
        &self,
        filter: &HistoryFilter,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<HistoryRow>, StorageError> {
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT) as i64;
        let offset = offset as i64;
        let from_key = filter.from_date.as_deref().and_then(bill_date_key);
        let to_key = filter.to_date.as_deref().and_then(bill_date_key);
        let pattern = filter
            .query
            .as_deref()
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .map(|query| format!("%{}%", escape_like(query)));
        let method = filter
            .payment_method
            .as_deref()
            .map(str::trim)
            .filter(|method| !method.is_empty())
            .map(str::to_owned);
        // Sale-only fiscal period filters. An out-of-range quarter is ignored
        // instead of matching nothing.
        let fiscal_year_start = filter.fiscal_year_start;
        let quarter = filter.quarter.filter(|quarter| (1..=4).contains(quarter));
        let has_sale_branch = matches!(
            filter.kind,
            HistoryKindFilter::All | HistoryKindFilter::Sale
        );

        // Placeholder numbering: SQLite numbers ?N across the whole statement,
        // and both branches spell identical conditions, so one bound value
        // serves every branch. Bind order is query text, payment method, the
        // date bounds, then the sale-only fiscal period tags.
        let mut next_index = 1;
        let pattern_index = pattern.as_ref().map(|_| {
            let index = next_index;
            next_index += 1;
            index
        });
        let method_index = method.as_ref().map(|_| {
            let index = next_index;
            next_index += 1;
            index
        });
        let from_index = next_index;
        next_index += 1;
        let to_index = next_index;
        next_index += 1;
        // Only the sale branch references these placeholders, so only bind them
        // when a sale branch is present (a purchase-only query would otherwise
        // receive unused parameters).
        let fiscal_year_index = if has_sale_branch {
            Some(next_index)
        } else {
            None
        };
        let quarter_index = if has_sale_branch {
            Some(next_index + 1)
        } else {
            None
        };
        let mut branches = Vec::new();
        if matches!(
            filter.kind,
            HistoryKindFilter::All | HistoryKindFilter::Purchase
        ) {
            branches.push(history_branch_sql(
                "purchase_documents",
                "purchase_completions",
                "purchase_payments",
                "supplier_party_id",
                "supplier_name_text",
                "supplier_contact_text",
                "supplier_invoice_number",
                "saved_payable",
                "purchase",
                filter.status,
                pattern_index,
                method_index,
                None,
                None,
                from_index,
                to_index,
            ));
        }
        if has_sale_branch {
            branches.push(history_branch_sql(
                "sale_documents",
                "sale_completions",
                "sale_payments",
                "customer_party_id",
                "customer_name_text",
                "customer_contact_text",
                "sale_number",
                "saved_total",
                "sale",
                filter.status,
                pattern_index,
                method_index,
                fiscal_year_index,
                quarter_index,
                from_index,
                to_index,
            ));
        }

        let mut binds: Vec<Value> = Vec::new();
        if let Some(pattern) = &pattern {
            binds.push(Value::Text(pattern.clone()));
        }
        if let Some(method) = &method {
            binds.push(Value::Text(method.clone()));
        }
        binds.push(from_key.map(Value::Text).unwrap_or(Value::Null));
        binds.push(to_key.map(Value::Text).unwrap_or(Value::Null));
        if has_sale_branch {
            binds.push(
                fiscal_year_start
                    .map(|year| Value::Integer(i64::from(year)))
                    .unwrap_or(Value::Null),
            );
            binds.push(
                quarter
                    .map(|quarter| Value::Integer(i64::from(quarter)))
                    .unwrap_or(Value::Null),
            );
        }
        binds.push(Value::Integer(limit));
        binds.push(Value::Integer(offset));

        let limit_index = binds.len() - 1;
        let offset_index = binds.len();
        let sql = format!(
            "SELECT id, kind, number_text, party_name, bill_date, revision, total,
                    completed_revision, state_json
             FROM ({branches})
             ORDER BY updated_at_ms DESC, id
             LIMIT ?{limit_index} OFFSET ?{offset_index}",
            branches = branches.join(" UNION ALL "),
        );

        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(binds), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<i64>>(7)?,
                row.get::<_, Option<String>>(8)?,
            ))
        })?;

        let mut results = Vec::new();
        for row in rows {
            let (
                id,
                kind,
                number,
                party_name,
                bill_date,
                revision,
                total,
                completed_revision,
                state_json,
            ) = row?;
            let document_id = Uuid::parse_str(&id).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            let kind = match kind.as_str() {
                "purchase" => HistoryDocumentKind::Purchase,
                "sale" => HistoryDocumentKind::Sale,
                _ => {
                    return Err(StorageError::CorruptDocument(
                        "history row has an unknown document kind",
                    ));
                }
            };
            let (paid, balance) = match (&kind, state_json) {
                (HistoryDocumentKind::Purchase, Some(raw)) => {
                    let state: PurchaseCompletionState = serde_json::from_str(&raw)?;
                    (Some(state.paid), Some(state.balance))
                }
                (HistoryDocumentKind::Sale, Some(raw)) => {
                    let state: SaleCompletionState = serde_json::from_str(&raw)?;
                    (Some(state.paid), Some(state.balance))
                }
                (_, None) => (None, None),
            };
            let status = if completed_revision.is_some() {
                HistoryStatus::Completed
            } else {
                HistoryStatus::Draft
            };
            results.push(HistoryRow {
                document_id,
                kind,
                number,
                party_name,
                bill_date,
                status,
                revision,
                current_completed_revision: completed_revision,
                total,
                paid,
                balance,
            });
        }
        Ok(results)
    }

    /// Distinct payment-method labels stored on active purchase and sale
    /// payments, for the History payment-method filter.
    ///
    /// Derived from the stored `method` text — never a hard-coded list — so the
    /// UI offers exactly the methods this database has recorded. Case variants
    /// collapse to one label because [`Self::search_history`] matches
    /// case-insensitively. Voided payments and blank method text are excluded,
    /// mirroring the filter's `status = 'active'` rule.
    pub fn history_payment_methods(&self) -> Result<Vec<String>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT method FROM (
                 SELECT method FROM purchase_payments WHERE status = 'active'
                 UNION ALL
                 SELECT method FROM sale_payments WHERE status = 'active'
             )
             WHERE length(trim(method)) > 0
             GROUP BY method COLLATE NOCASE
             ORDER BY method COLLATE NOCASE",
        )?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut methods = Vec::new();
        for row in rows {
            methods.push(row?);
        }
        Ok(methods)
    }

    /// Distinct fiscal periods present on sale documents, for the History
    /// quarter filter.
    ///
    /// Derived from the stored `fiscal_year_start`/`fiscal_quarter` columns
    /// (written from each sale's bill date and backfilled for pre-v7 rows).
    /// Rows with a blank/unparseable bill date carry NULL period columns and
    /// are omitted here; they stay visible in history whenever no period filter
    /// is applied. Ordered by fiscal year descending, then quarter ascending, so
    /// the newest period is first. The quarter is internal metadata and never
    /// appears in a sale number.
    pub fn history_sale_periods(&self) -> Result<Vec<SalePeriod>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT fiscal_year_start, fiscal_quarter
             FROM sale_documents
             WHERE fiscal_year_start IS NOT NULL AND fiscal_quarter IS NOT NULL
             GROUP BY fiscal_year_start, fiscal_quarter
             ORDER BY fiscal_year_start DESC, fiscal_quarter ASC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(SalePeriod {
                fiscal_year_start: row.get::<_, i32>(0)?,
                quarter: row.get::<_, u8>(1)?,
            })
        })?;
        let mut periods = Vec::new();
        for row in rows {
            periods.push(row?);
        }
        Ok(periods)
    }

    /// Create a history tab, appending it after every existing tab with a
    /// dense position. The label is trimmed and must not be blank.
    pub fn create_history_tab(
        &mut self,
        label: &str,
        filter: HistoryFilter,
    ) -> Result<HistoryTab, StorageError> {
        let label = label.trim().to_owned();
        if label.is_empty() {
            return Err(StorageError::InvalidInput("history tab label is required"));
        }
        let filter_json = serde_json::to_string(&filter)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let position: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM history_tabs",
            [],
            |row| row.get(0),
        )?;
        let id = Uuid::new_v4();
        let now = now_ms();
        transaction.execute(
            "INSERT INTO history_tabs (id, label, filter_json, position, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id.to_string(), label, filter_json, position, now],
        )?;
        transaction.commit()?;
        Ok(HistoryTab {
            id,
            label,
            filter,
            parse_warning: None,
            position: usize::try_from(position)
                .map_err(|_| StorageError::CorruptDocument("history tab position is negative"))?,
            updated_at_ms: now,
        })
    }

    /// Rename one history tab. Unknown ids fail with
    /// [`StorageError::DocumentNotFound`].
    pub fn rename_history_tab(&mut self, tab_id: Uuid, label: &str) -> Result<(), StorageError> {
        let label = label.trim().to_owned();
        if label.is_empty() {
            return Err(StorageError::InvalidInput("history tab label is required"));
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = transaction.execute(
            "UPDATE history_tabs SET label = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![tab_id.to_string(), label, now_ms()],
        )?;
        if updated == 0 {
            return Err(StorageError::DocumentNotFound("history tab was not found"));
        }
        transaction.commit()?;
        Ok(())
    }

    /// Replace one history tab's filter with a newly typed one. Unknown ids
    /// fail with [`StorageError::DocumentNotFound`].
    pub fn update_history_tab_filter(
        &mut self,
        tab_id: Uuid,
        filter: HistoryFilter,
    ) -> Result<(), StorageError> {
        let filter_json = serde_json::to_string(&filter)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = transaction.execute(
            "UPDATE history_tabs SET filter_json = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![tab_id.to_string(), filter_json, now_ms()],
        )?;
        if updated == 0 {
            return Err(StorageError::DocumentNotFound("history tab was not found"));
        }
        transaction.commit()?;
        Ok(())
    }

    /// Move one history tab to `position` (clamped to the current range) and
    /// rewrite every tab's position densely so the ordering invariant
    /// (`position` values are contiguous 0-based) always holds. Unknown ids
    /// fail with [`StorageError::DocumentNotFound`].
    pub fn set_history_tab_position(
        &mut self,
        tab_id: Uuid,
        position: usize,
    ) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids: Vec<String> = {
            let mut statement =
                transaction.prepare("SELECT id FROM history_tabs ORDER BY position")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let Some(current) = ids.iter().position(|id| id == &tab_id.to_string()) else {
            return Err(StorageError::DocumentNotFound("history tab was not found"));
        };
        let target = position.min(ids.len() - 1);
        if target != current {
            let mut ordered = ids;
            let moved = ordered.remove(current);
            ordered.insert(target, moved);
            let now = now_ms();
            for (index, id) in ordered.iter().enumerate() {
                transaction.execute(
                    "UPDATE history_tabs SET position = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    params![id, index as i64, now],
                )?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Delete one history tab and renumber the remaining tabs densely. The
    /// implicit "All" tab is not stored, so it can never be deleted here.
    /// Unknown ids fail with [`StorageError::DocumentNotFound`].
    pub fn delete_history_tab(&mut self, tab_id: Uuid) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let deleted = transaction.execute(
            "DELETE FROM history_tabs WHERE id = ?1",
            [tab_id.to_string()],
        )?;
        if deleted == 0 {
            return Err(StorageError::DocumentNotFound("history tab was not found"));
        }
        let ids: Vec<String> = {
            let mut statement =
                transaction.prepare("SELECT id FROM history_tabs ORDER BY position")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for (position, id) in ids.iter().enumerate() {
            transaction.execute(
                "UPDATE history_tabs SET position = ?2 WHERE id = ?1",
                params![id, position as i64],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// List every stored history tab ordered by position.
    ///
    /// Corrupt stored filter behavior (chosen, documented): a row whose
    /// `filter_json` cannot deserialize — corrupt text, or a kind/status value
    /// this build does not know — is returned with the All-equivalent
    /// [`HistoryFilter::default`] and a human-readable `parse_warning`
    /// describing the reset. Tabs are never dropped and never panic; unknown
    /// *fields* in the JSON are forward-compatible and do not warn (serde
    /// ignores them). Positions and labels are returned untouched either way.
    pub fn list_history_tabs(&self) -> Result<Vec<HistoryTab>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT id, label, filter_json, position, updated_at_ms
             FROM history_tabs
             ORDER BY position, id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;

        let mut tabs = Vec::new();
        for row in rows {
            let (id, label, filter_json, position, updated_at_ms) = row?;
            let tab_id = Uuid::parse_str(&id).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            let (filter, parse_warning) = match serde_json::from_str::<HistoryFilter>(&filter_json)
            {
                Ok(filter) => (filter, None),
                Err(error) => (
                    HistoryFilter::default(),
                    Some(format!(
                        "saved filter could not be read and was reset to All: {error}"
                    )),
                ),
            };
            tabs.push(HistoryTab {
                id: tab_id,
                label,
                filter,
                parse_warning,
                position: usize::try_from(position).map_err(|_| {
                    StorageError::CorruptDocument("history tab position is negative")
                })?,
                updated_at_ms,
            });
        }
        Ok(tabs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::purchase_completion::{CompletePurchaseBill, PurchasePaymentInput};
    use crate::purchase_document::{
        IdentityResolution, SavePurchaseCapture,
        capture_from_ui_snapshot as capture_purchase_from_ui_snapshot,
    };
    use crate::sale_completion::SalePaymentInput;
    use crate::sale_document::capture_from_ui_snapshot as capture_sale_from_ui_snapshot;
    use rusqlite::params;
    use serde_json::json;

    fn attribution() -> crate::purchase_document::PurchaseAttribution {
        crate::purchase_document::PurchaseAttribution {
            user_id: None,
            device_id: None,
            client_ip: None,
        }
    }

    /// Insert a catalog item directly (no Add-command flow needed here).
    fn insert_item(store: &LocalStore, name: &str, barcode: Option<&str>) -> Uuid {
        let item_id = Uuid::new_v4();
        store
            .connection
            .execute(
                "INSERT INTO items (id, name, barcode, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, 1, 1)",
                params![item_id.to_string(), name, barcode],
            )
            .unwrap();
        item_id
    }

    fn purchase_draft(
        store: &mut LocalStore,
        invoice: &str,
        date: &str,
        supplier: &str,
        party: Option<Uuid>,
    ) -> Uuid {
        let snapshot = json!({
            "supplier": {
                "invoice_number": invoice,
                "bill_date": date,
                "payment_mode": "cash",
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
                "barcode": "BC-H",
                "item_name": "History Book",
                "group": "books",
                "size": "M",
                "hsn": "4901",
                "qty": "2",
                "rate": "100",
                "discount_mode": "percent",
                "discount_value": "0",
                "tax_mode": "sgst_cgst",
                "sgst": "6",
                "cgst": "6",
                "igst": "0",
                "mrp": "150",
                "selling_price": "140",
                "stickers": "0"
            }]
        });
        let mut capture = capture_purchase_from_ui_snapshot(Uuid::new_v4(), &snapshot).unwrap();
        capture.supplier.party_id = party;
        store
            .save_purchase_capture(SavePurchaseCapture {
                command_id: Uuid::new_v4(),
                expected_revision: 0,
                capture,
                attribution: attribution(),
            })
            .unwrap();
        // save_purchase_capture returns the receipt; recover the id by
        // searching for the invoice text.
        let id: String = store
            .connection
            .query_row(
                "SELECT id FROM purchase_documents WHERE supplier_invoice_number = ?1",
                [invoice],
                |row| row.get(0),
            )
            .unwrap();
        Uuid::parse_str(&id).unwrap()
    }

    fn sale_draft(
        store: &mut LocalStore,
        number: &str,
        date: &str,
        customer: &str,
        party: Option<Uuid>,
    ) -> Uuid {
        let snapshot = json!({
            "customer": {
                "customer_name": customer,
                "sale_number": number,
                "bill_date": date,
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
                "item_name": "History Notebook",
                "group": "books",
                "qty": "2",
                "rate": "100",
                "discount_mode": "percent",
                "discount_value": "0",
                "mrp": "150"
            }]
        });
        let mut capture = capture_sale_from_ui_snapshot(Uuid::new_v4(), &snapshot).unwrap();
        capture.customer.party_id = party;
        store
            .save_sale_capture(SaveSaleCapture {
                command_id: Uuid::new_v4(),
                expected_revision: 0,
                capture,
                attribution: attribution(),
            })
            .unwrap();
        let id: String = store
            .connection
            .query_row(
                "SELECT id FROM sale_documents WHERE sale_number = ?1",
                [number],
                |row| row.get(0),
            )
            .unwrap();
        Uuid::parse_str(&id).unwrap()
    }

    /// Complete a purchase bill with one linked line (qty/rate given).
    fn complete_purchase(
        store: &mut LocalStore,
        document_id: Uuid,
        item_id: Uuid,
        quantity: &str,
        rate: &str,
        payments: Vec<PurchasePaymentInput>,
    ) -> crate::purchase_completion::CompletePurchaseReceipt {
        let (current_revision, current_completed, invoice, bill_date, supplier_name): (
            i64,
            Option<i64>,
            String,
            String,
            String,
        ) = store
            .connection
            .query_row(
                "SELECT current_revision, current_completed_revision,
                        supplier_invoice_number, bill_date, supplier_name_text
                 FROM purchase_documents WHERE id = ?1",
                [document_id.to_string()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        let snapshot = json!({
            "supplier": {
                "invoice_number": invoice,
                "bill_date": bill_date,
                "payment_mode": "credit",
                "supplier_name": supplier_name
            },
            "bill": {
                "discount_mode": "percent",
                "discount_value": "0",
                "freight": "0",
                "roundoff": ""
            },
            "lines": [{
                "seq": 1,
                "barcode": "BC-H",
                "item_name": "History Book",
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
        store
            .complete_purchase_bill(CompletePurchaseBill {
                command_id: Uuid::new_v4(),
                document_id,
                expected_revision: current_revision,
                expected_completed_revision: current_completed.unwrap_or(0),
                capture,
                attribution: attribution(),
                payments,
                allow_duplicate_invoice: true,
            })
            .unwrap()
    }

    fn complete_sale(
        store: &mut LocalStore,
        document_id: Uuid,
        item_id: Uuid,
        quantity: &str,
        rate: &str,
        payments: Vec<SalePaymentInput>,
    ) -> crate::sale_completion::CompleteSaleReceipt {
        let (current_revision, current_completed, sale_number, bill_date, customer_name): (
            i64,
            Option<i64>,
            String,
            String,
            String,
        ) = store
            .connection
            .query_row(
                "SELECT current_revision, current_completed_revision,
                        sale_number, bill_date, customer_name_text
                 FROM sale_documents WHERE id = ?1",
                [document_id.to_string()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        let snapshot = json!({
            "customer": {
                "customer_name": customer_name,
                "sale_number": sale_number,
                "bill_date": bill_date,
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
                "item_name": "History Notebook",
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
            .complete_sale_bill(crate::sale_completion::CompleteSaleBill {
                command_id: Uuid::new_v4(),
                document_id,
                expected_revision: current_revision,
                expected_completed_revision: current_completed.unwrap_or(0),
                capture,
                attribution: attribution(),
                payments,
                allow_duplicate_sale_number: false,
            })
            .unwrap()
    }

    fn purchase_payment(method: &str, amount: &str) -> PurchasePaymentInput {
        PurchasePaymentInput {
            payment_id: Uuid::new_v4(),
            method: method.into(),
            amount: amount.into(),
            reference: String::new(),
        }
    }

    fn sale_payment(method: &str, amount: &str) -> SalePaymentInput {
        SalePaymentInput {
            payment_id: Uuid::new_v4(),
            method: method.into(),
            amount: amount.into(),
            reference: String::new(),
        }
    }

    fn set_updated_at_ms(store: &LocalStore, sql_table: &str, id: Uuid, value: i64) {
        store
            .connection
            .execute(
                &format!("UPDATE {sql_table} SET updated_at_ms = ?1 WHERE id = ?2"),
                params![value, id.to_string()],
            )
            .unwrap();
    }

    fn rows_of(store: &LocalStore, filter: &HistoryFilter) -> Vec<HistoryRow> {
        store.search_history(filter, 0, 100).unwrap()
    }

    #[test]
    fn history_lists_purchases_and_sales_newest_updated_first() {
        let mut store = LocalStore::in_memory().unwrap();
        let purchase_id = purchase_draft(&mut store, "P-1", "01/12/2026", "Vendor", None);
        let sale_id = sale_draft(&mut store, "S-1", "15/12/2026", "Walk-in", None);
        // Same wall-clock tick would tie on updated_at_ms; force distinct
        // values so the ordering (not the tie-break) is what is under test.
        set_updated_at_ms(&store, "purchase_documents", purchase_id, 100);
        set_updated_at_ms(&store, "sale_documents", sale_id, 200);

        let rows = rows_of(&store, &HistoryFilter::default());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, HistoryDocumentKind::Sale);
        assert_eq!(rows[0].document_id, sale_id);
        assert_eq!(rows[0].number, "S-1");
        assert_eq!(rows[0].status, HistoryStatus::Draft);
        assert_eq!(rows[1].kind, HistoryDocumentKind::Purchase);
        assert_eq!(rows[1].document_id, purchase_id);
        assert_eq!(rows[1].number, "P-1");

        // Reverse the timestamps and the order reverses with them.
        set_updated_at_ms(&store, "purchase_documents", purchase_id, 300);
        let rows = rows_of(&store, &HistoryFilter::default());
        assert_eq!(rows[0].kind, HistoryDocumentKind::Purchase);

        // An unpriced draft (no priceable line) has a NULL total.
        let snapshot = json!({
            "customer": {
                "customer_name": "Walk-in",
                "sale_number": "S-EMPTY",
                "bill_date": "02/12/2026",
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
                "barcode": "BC-E",
                "item_name": "Unpriced Thing",
                "group": "books",
                "qty": "",
                "rate": "",
                "discount_mode": "percent",
                "discount_value": "0",
                "mrp": ""
            }]
        });
        store
            .save_sale_capture(SaveSaleCapture {
                command_id: Uuid::new_v4(),
                expected_revision: 0,
                capture: capture_sale_from_ui_snapshot(Uuid::new_v4(), &snapshot).unwrap(),
                attribution: attribution(),
            })
            .unwrap();
        let rows = rows_of(&store, &HistoryFilter::default());
        assert_eq!(rows.len(), 3);
        let unpriced = rows
            .iter()
            .find(|row| row.number == "S-EMPTY")
            .expect("unpriced draft listed");
        assert_eq!(unpriced.total, None);
        assert_eq!(unpriced.paid, None);
        assert_eq!(unpriced.balance, None);
    }

    #[test]
    fn history_kind_and_status_filters_select_exactly_the_matching_documents() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "History Book", None);
        let draft_purchase = purchase_draft(&mut store, "P-DRAFT", "01/12/2026", "Vendor", None);
        let sale_id = sale_draft(&mut store, "S-1", "05/12/2026", "Walk-in", None);
        let completed_purchase = purchase_draft(&mut store, "P-DONE", "10/12/2026", "Vendor", None);
        complete_purchase(&mut store, completed_purchase, item_id, "2", "100", vec![]);

        let mut kind = HistoryFilter::default();
        kind.kind = HistoryKindFilter::Purchase;
        let purchases = rows_of(&store, &kind);
        assert_eq!(purchases.len(), 2);
        assert!(
            purchases
                .iter()
                .all(|row| row.kind == HistoryDocumentKind::Purchase)
        );

        kind.kind = HistoryKindFilter::Sale;
        let sales = rows_of(&store, &kind);
        assert_eq!(sales.len(), 1);
        assert_eq!(sales[0].document_id, sale_id);

        let mut status = HistoryFilter::default();
        status.status = HistoryStatusFilter::Draft;
        let drafts = rows_of(&store, &status);
        assert_eq!(drafts.len(), 2);
        assert!(drafts.iter().all(|row| row.status == HistoryStatus::Draft));
        assert!(drafts.iter().any(|row| row.document_id == draft_purchase));

        status.status = HistoryStatusFilter::Completed;
        let completed = rows_of(&store, &status);
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].document_id, completed_purchase);
        assert_eq!(completed[0].status, HistoryStatus::Completed);
        assert_eq!(completed[0].total, Some("200".to_owned()));
    }

    #[test]
    fn history_payment_method_filter_matches_any_active_payment_and_only_matching_bills() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "History Book", None);

        // Completed bills with an active payment set...
        let cheque_purchase = purchase_draft(&mut store, "P-CHEQUE", "01/12/2026", "Vendor", None);
        complete_purchase(
            &mut store,
            cheque_purchase,
            item_id,
            "1",
            "100",
            vec![purchase_payment("Cheque", "100")],
        );
        let mixed_purchase = purchase_draft(&mut store, "P-MIX", "02/12/2026", "Vendor", None);
        complete_purchase(
            &mut store,
            mixed_purchase,
            item_id,
            "1",
            "100",
            vec![
                purchase_payment("Cash", "50"),
                purchase_payment("UPI", "50"),
            ],
        );
        let upi_sale = sale_draft(&mut store, "S-UPI", "03/12/2026", "Walk-in", None);
        complete_sale(
            &mut store,
            upi_sale,
            item_id,
            "1",
            "100",
            vec![sale_payment("UPI", "100")],
        );
        // ...completed with no payments and a never-completed draft.
        let unpaid_sale = sale_draft(&mut store, "S-UNPAID", "04/12/2026", "Walk-in", None);
        complete_sale(&mut store, unpaid_sale, item_id, "1", "50", vec![]);
        let _draft_sale = sale_draft(&mut store, "S-DRAFT", "05/12/2026", "Walk-in", None);

        let numbers_for = |store: &LocalStore, method: Option<&str>| {
            let mut filter = HistoryFilter::default();
            filter.payment_method = method.map(str::to_owned);
            let mut numbers = rows_of(store, &filter)
                .into_iter()
                .map(|row| row.number)
                .collect::<Vec<_>>();
            numbers.sort();
            numbers
        };

        // No method (and blank text) places no restriction: bills without any
        // payment match only this case.
        assert_eq!(numbers_for(&store, None).len(), 5);
        assert_eq!(numbers_for(&store, Some("  ")).len(), 5);
        let all = numbers_for(&store, None);
        assert!(all.contains(&"S-UNPAID".to_owned()));
        assert!(all.contains(&"S-DRAFT".to_owned()));

        // A bill matches when ANY active payment carries the method, and the
        // stored text is compared case-insensitively. Bills with no payment
        // (S-UNPAID, S-DRAFT) never match a concrete method.
        assert_eq!(
            numbers_for(&store, Some("cheque")),
            vec!["P-CHEQUE".to_owned()]
        );
        assert_eq!(
            numbers_for(&store, Some("ChEqUe")),
            vec!["P-CHEQUE".to_owned()]
        );
        assert_eq!(numbers_for(&store, Some("cash")), vec!["P-MIX".to_owned()]);
        assert_eq!(
            numbers_for(&store, Some("upi")),
            vec!["P-MIX".to_owned(), "S-UPI".to_owned()]
        );
        // A method no active payment uses matches nothing.
        assert!(numbers_for(&store, Some("card")).is_empty());

        // The derived list is exactly the active stored methods, distinct and
        // case-insensitively ordered.
        let mut methods = store
            .history_payment_methods()
            .unwrap()
            .into_iter()
            .map(|method| method.to_ascii_lowercase())
            .collect::<Vec<_>>();
        methods.sort();
        assert_eq!(
            methods,
            vec!["cash".to_owned(), "cheque".to_owned(), "upi".to_owned()]
        );

        // Re-completing replaces the active payment set (void + reinsert), so
        // the old method stops matching and leaves the derived list.
        complete_purchase(
            &mut store,
            cheque_purchase,
            item_id,
            "1",
            "100",
            vec![purchase_payment("Card", "100")],
        );
        assert!(numbers_for(&store, Some("cheque")).is_empty());
        assert_eq!(
            numbers_for(&store, Some("card")),
            vec!["P-CHEQUE".to_owned()]
        );
        assert_eq!(numbers_for(&store, Some("cash")), vec!["P-MIX".to_owned()]);
        let mut methods = store
            .history_payment_methods()
            .unwrap()
            .into_iter()
            .map(|method| method.to_ascii_lowercase())
            .collect::<Vec<_>>();
        methods.sort();
        assert_eq!(
            methods,
            vec!["card".to_owned(), "cash".to_owned(), "upi".to_owned()]
        );
    }

    #[test]
    fn history_completed_bill_edited_afterwards_stays_completed_with_old_paid_and_balance() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "History Book", None);
        let document_id = purchase_draft(&mut store, "P-EDIT", "10/12/2026", "Vendor", None);
        complete_purchase(
            &mut store,
            document_id,
            item_id,
            "2",
            "100",
            vec![PurchasePaymentInput {
                payment_id: Uuid::new_v4(),
                method: "Cash".into(),
                amount: "100".into(),
                reference: "receipt".into(),
            }],
        );

        // Edit the completed bill into a new draft revision with a different
        // priced total.
        let loaded = store.load_purchase_document(document_id).unwrap().unwrap();
        let mut edit = loaded.document.capture.clone();
        edit.lines[0].quantity = "5".to_owned();
        store
            .save_purchase_capture(SavePurchaseCapture {
                command_id: Uuid::new_v4(),
                expected_revision: loaded.document.revision,
                capture: edit,
                attribution: attribution(),
            })
            .unwrap();

        let rows = rows_of(&store, &HistoryFilter::default());
        let row = rows
            .iter()
            .find(|row| row.document_id == document_id)
            .unwrap();
        assert_eq!(row.status, HistoryStatus::Completed);
        assert_eq!(row.revision, 3);
        assert_eq!(row.current_completed_revision, Some(2));
        // Total follows the current (edited) revision; paid/balance stay the
        // last completed revision's frozen state.
        assert_eq!(row.total, Some("500".to_owned()));
        assert_eq!(row.paid, Some("100".to_owned()));
        assert_eq!(row.balance, Some("100".to_owned()));
    }

    #[test]
    fn history_date_range_is_inclusive_and_skips_blank_or_undated_bills() {
        let mut store = LocalStore::in_memory().unwrap();
        purchase_draft(&mut store, "P-LOW", "01/12/2026", "Vendor", None);
        purchase_draft(&mut store, "P-HIGH", "15/12/2026", "Vendor", None);
        purchase_draft(&mut store, "P-UNDATED", "", "Vendor", None);

        let mut ranged = HistoryFilter::default();
        ranged.from_date = Some("01/12/2026".into());
        ranged.to_date = Some("15/12/2026".into());
        let rows = rows_of(&store, &ranged);
        assert_eq!(
            rows.iter()
                .map(|row| row.number.as_str())
                .collect::<Vec<_>>(),
            vec!["P-HIGH", "P-LOW"],
            "both ends inclusive; the blank-date bill is excluded"
        );

        ranged.from_date = Some("02/12/2026".into());
        let rows = rows_of(&store, &ranged);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].number, "P-HIGH");

        // ISO date text parses too, matching the purchase search behavior.
        ranged.from_date = Some("2026-12-10".into());
        ranged.to_date = None;
        let rows = rows_of(&store, &ranged);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].number, "P-HIGH");

        // Unparseable bound text drops that bound (template behavior), so the
        // undated bill comes back as well.
        ranged.from_date = Some("not-a-date".into());
        let rows = rows_of(&store, &ranged);
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn history_text_query_matches_numbers_and_parties_with_literal_percent_and_underscore() {
        let mut store = LocalStore::in_memory().unwrap();
        let party_id = store
            .create_party(
                "Alpha Traders",
                None,
                Some("9876543210"),
                None,
                None,
                AuditActor::default(),
            )
            .unwrap();
        store
            .connection
            .execute(
                "UPDATE parties SET phone = '+91 98765_43210' WHERE id = ?1",
                [party_id.to_string()],
            )
            .unwrap();
        purchase_draft(&mut store, "A_B", "01/12/2026", "Vendor", None);
        purchase_draft(&mut store, "100%", "02/12/2026", "Vendor", None);
        purchase_draft(&mut store, "PLAIN", "03/12/2026", "Beta Store", None);
        purchase_draft(
            &mut store,
            "P-LINKED",
            "04/12/2026",
            "Alpha Traders",
            Some(party_id),
        );
        store
            .connection
            .execute(
                "UPDATE purchase_documents SET supplier_contact_text = 'Old 555% Contact'
             WHERE supplier_invoice_number = 'P-LINKED'",
                [],
            )
            .unwrap();

        let query = |store: &LocalStore, text: &str| {
            let mut filter = HistoryFilter::default();
            filter.query = Some(text.to_owned());
            rows_of(store, &filter)
        };

        // `%` and `_` are literal characters, never wildcards.
        let rows = query(&store, "A_B");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].number, "A_B");
        let rows = query(&store, "100%");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].number, "100%");

        // Case-insensitive substring over the number.
        let rows = query(&store, "plain");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].number, "PLAIN");

        // Substring over the raw captured supplier text when unlinked.
        let rows = query(&store, "beta");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].party_name, Some("Beta Store".to_owned()));

        // The linked party matches by its LIVE name.
        let rows = query(&store, "alpha tra");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].number, "P-LINKED");

        // Both captured contact text and the live linked phone are searchable;
        // percent/underscore retain literal substring semantics.
        assert_eq!(query(&store, "555%")[0].number, "P-LINKED");
        assert_eq!(query(&store, "98765_43210")[0].number, "P-LINKED");
        assert!(query(&store, "98765X43210").is_empty());

        // Blank query matches everything.
        assert_eq!(query(&store, "").len(), 4);
    }

    #[test]
    fn history_party_name_is_live_for_linked_and_raw_text_for_unlinked_both_kinds() {
        let mut store = LocalStore::in_memory().unwrap();
        let party_id = store
            .create_party("North Books", None, None, None, None, AuditActor::default())
            .unwrap();
        let linked_purchase = purchase_draft(
            &mut store,
            "P-LIVE",
            "01/12/2026",
            "North Books",
            Some(party_id),
        );
        purchase_draft(&mut store, "P-RAW", "02/12/2026", "Gamma Store", None);
        let linked_sale = sale_draft(
            &mut store,
            "S-LIVE",
            "03/12/2026",
            "North Books",
            Some(party_id),
        );
        sale_draft(&mut store, "S-RAW", "04/12/2026", "Delta Walk-in", None);
        // A purchase with neither a party nor any captured name text.
        purchase_draft(&mut store, "P-BLANK", "05/12/2026", "", None);

        // Party rows are live references: renaming the party changes the
        // display on both kinds.
        store
            .connection
            .execute(
                "UPDATE parties SET name = 'North Books Renamed' WHERE id = ?1",
                params![party_id.to_string()],
            )
            .unwrap();
        let rows = rows_of(&store, &HistoryFilter::default());
        let find = |id: Uuid| {
            rows.iter()
                .find(|row| row.document_id == id)
                .unwrap()
                .clone()
        };
        assert_eq!(
            find(linked_purchase).party_name,
            Some("North Books Renamed".to_owned())
        );
        assert_eq!(
            find(linked_sale).party_name,
            Some("North Books Renamed".to_owned())
        );

        // Unlinked documents fall back to their captured raw text.
        assert_eq!(
            find(
                rows_of(&store, &HistoryFilter::default())
                    .iter()
                    .find(|row| row.number == "P-RAW")
                    .unwrap()
                    .document_id
            )
            .party_name,
            Some("Gamma Store".to_owned())
        );
        let sale_raw = rows.iter().find(|row| row.number == "S-RAW").unwrap();
        assert_eq!(sale_raw.party_name, Some("Delta Walk-in".to_owned()));

        // Display stays live, but captured names remain discoverable too.
        for needle in ["North Books", "Renamed"] {
            let filter = HistoryFilter {
                query: Some(needle.into()),
                ..HistoryFilter::default()
            };
            assert_eq!(rows_of(&store, &filter).len(), 2);
        }

        // Both blank resolves to None, not an empty string.
        let blank = rows.iter().find(|row| row.number == "P-BLANK").unwrap();
        assert_eq!(blank.party_name, None);
    }

    #[test]
    fn history_sale_contact_and_phone_search_is_live_literal_and_keeps_captured_fields() {
        let mut store = LocalStore::in_memory().unwrap();
        let party = store
            .create_party(
                "Current Shop",
                None,
                Some("9876543210"),
                None,
                None,
                AuditActor::default(),
            )
            .unwrap();
        store
            .connection
            .execute(
                "UPDATE parties SET phone = '080_555%' WHERE id = ?1",
                [party.to_string()],
            )
            .unwrap();
        let id = sale_draft(
            &mut store,
            "S-CONTACT",
            "03/12/2026",
            "Captured Customer",
            Some(party),
        );
        store
            .connection
            .execute(
                "UPDATE sale_documents SET customer_contact_text = 'Old\\Phone%_' WHERE id = ?1",
                [id.to_string()],
            )
            .unwrap();
        let matches = |needle: &str| {
            rows_of(
                &store,
                &HistoryFilter {
                    query: Some(needle.into()),
                    ..HistoryFilter::default()
                },
            )
        };
        for needle in [
            "captured customer",
            "current shop",
            "080_555%",
            "Old\\Phone%_",
        ] {
            let rows = matches(needle);
            assert_eq!(rows.len(), 1, "{needle}");
            assert_eq!(rows[0].document_id, id);
            assert_eq!(rows[0].current_completed_revision, None);
        }
        assert!(matches("080X555").is_empty());
        store
            .connection
            .execute(
                "UPDATE parties SET phone = '022-NEW' WHERE id = ?1",
                [party.to_string()],
            )
            .unwrap();
        assert!(matches("080_555%").is_empty());
        assert_eq!(matches("022-new").len(), 1);
        assert_eq!(matches("Old\\Phone%_").len(), 1);
    }

    #[test]
    fn history_sale_latest_draft_retains_separate_completed_revision() {
        let mut store = LocalStore::in_memory().unwrap();
        let item = insert_item(&store, "History sale item", None);
        let id = sale_draft(&mut store, "S-EDIT", "03/12/2026", "Customer", None);
        complete_sale(&mut store, id, item, "2", "100", vec![]);
        let loaded = store.load_sale_document(id).unwrap().unwrap();
        let mut capture = loaded.document.capture.clone();
        capture.lines[0].quantity = "1".into();
        store
            .save_sale_capture(SaveSaleCapture {
                command_id: Uuid::new_v4(),
                expected_revision: loaded.document.revision,
                capture,
                attribution: attribution(),
            })
            .unwrap();
        let rows = rows_of(&store, &HistoryFilter::default());
        let row = rows.iter().find(|row| row.document_id == id).unwrap();
        assert_eq!(row.revision, 3);
        assert_eq!(row.current_completed_revision, Some(2));
        assert_eq!(row.status, HistoryStatus::Completed);
    }

    #[test]
    fn history_paid_and_balance_come_from_completion_state_and_are_null_for_drafts() {
        let mut store = LocalStore::in_memory().unwrap();
        let item_id = insert_item(&store, "History Book", None);
        let purchase_id = purchase_draft(&mut store, "P-PAID", "01/12/2026", "Vendor", None);
        complete_purchase(
            &mut store,
            purchase_id,
            item_id,
            "2",
            "100",
            vec![PurchasePaymentInput {
                payment_id: Uuid::new_v4(),
                method: "Cash".into(),
                amount: "100".into(),
                reference: "receipt".into(),
            }],
        );
        let sale_id = sale_draft(&mut store, "S-PAID", "02/12/2026", "Walk-in", None);
        complete_sale(
            &mut store,
            sale_id,
            item_id,
            "3",
            "50",
            vec![SalePaymentInput {
                payment_id: Uuid::new_v4(),
                method: "UPI".into(),
                amount: "50".into(),
                reference: "upi-1".into(),
            }],
        );
        let unpaid_sale = sale_draft(&mut store, "S-UNPAID", "03/12/2026", "Walk-in", None);
        complete_sale(&mut store, unpaid_sale, item_id, "1", "40", vec![]);

        let rows = rows_of(&store, &HistoryFilter::default());
        let find = |number: &str| {
            rows.iter()
                .find(|row| row.number == number)
                .unwrap_or_else(|| panic!("{number} should be listed"))
        };

        // Purchase: payable 200 (2 x 100, no GST in this fixture), paid 100.
        let purchase = find("P-PAID");
        assert_eq!(purchase.total, Some("200".to_owned()));
        assert_eq!(purchase.paid, Some("100".to_owned()));
        assert_eq!(purchase.balance, Some("100".to_owned()));

        // Sale with a partial payment: total 150, paid 50, balance 100.
        let sale = find("S-PAID");
        assert_eq!(sale.kind, HistoryDocumentKind::Sale);
        assert_eq!(sale.total, Some("150".to_owned()));
        assert_eq!(sale.paid, Some("50".to_owned()));
        assert_eq!(sale.balance, Some("100".to_owned()));

        // Completed with no payments: paid and balance are explicit "0"/total.
        let unpaid = find("S-UNPAID");
        assert_eq!(unpaid.total, Some("40".to_owned()));
        assert_eq!(unpaid.paid, Some("0".to_owned()));
        assert_eq!(unpaid.balance, Some("40".to_owned()));

        // Drafts: priced total but no paid/balance.
        let fresh_sale = sale_draft(&mut store, "S-FRESH", "06/12/2026", "Walk-in", None);
        let rows = rows_of(&store, &HistoryFilter::default());
        let draft = rows
            .iter()
            .find(|row| row.document_id == fresh_sale)
            .unwrap();
        assert_eq!(draft.status, HistoryStatus::Draft);
        assert_eq!(draft.total, Some("200".to_owned()));
        assert_eq!(draft.paid, None);
        assert_eq!(draft.balance, None);
    }

    #[test]
    fn history_pagination_pages_are_bounded_and_limit_is_clamped() {
        let mut store = LocalStore::in_memory().unwrap();
        let mut ids = Vec::new();
        for index in 0..5 {
            let id = purchase_draft(
                &mut store,
                &format!("P-{index}"),
                "01/12/2026",
                "Vendor",
                None,
            );
            set_updated_at_ms(&store, "purchase_documents", id, 100 + index);
            ids.push(id);
        }

        // Page consumption shape: request page_size + 1 and truncate.
        let page = store
            .search_history(&HistoryFilter::default(), 0, 3)
            .unwrap();
        assert_eq!(page.len(), 3);
        assert_eq!(page[0].document_id, ids[4]);
        let has_more = store
            .search_history(&HistoryFilter::default(), 3, 3)
            .unwrap();
        assert_eq!(has_more.len(), 2);
        let tail = store
            .search_history(&HistoryFilter::default(), 5, 3)
            .unwrap();
        assert!(tail.is_empty(), "offset past the end is empty");

        // limit 0 clamps to one row; oversize limits clamp to the cap.
        let clamped = store
            .search_history(&HistoryFilter::default(), 0, 0)
            .unwrap();
        assert_eq!(clamped.len(), 1);
        let all = store
            .search_history(&HistoryFilter::default(), 0, 10_000)
            .unwrap();
        assert_eq!(all.len(), 5);
    }

    #[test]
    fn history_tabs_crud_renumber_and_reorder_densely() {
        let mut store = LocalStore::in_memory().unwrap();
        let mut filter = HistoryFilter::default();
        filter.kind = HistoryKindFilter::Sale;
        let a = store
            .create_history_tab("  Alpha  ", HistoryFilter::default())
            .unwrap();
        let b = store.create_history_tab("Beta", filter.clone()).unwrap();
        let c = store
            .create_history_tab("Gamma", HistoryFilter::default())
            .unwrap();

        // Label is trimmed on create; positions are dense from zero.
        let tabs = store.list_history_tabs().unwrap();
        assert_eq!(
            tabs.iter()
                .map(|tab| tab.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Alpha", "Beta", "Gamma"]
        );
        assert_eq!(
            tabs.iter().map(|tab| tab.position).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert!(tabs.iter().all(|tab| tab.parse_warning.is_none()));
        assert!(tabs.iter().all(|tab| tab.updated_at_ms > 0));
        assert_eq!(tabs[1].filter, filter);

        // Rename and replace a filter.
        store.rename_history_tab(b.id, "Beta Renamed").unwrap();
        let mut replaced = HistoryFilter::default();
        replaced.status = HistoryStatusFilter::Completed;
        replaced.from_date = Some("01/12/2026".into());
        replaced.query = Some("north".into());
        store
            .update_history_tab_filter(a.id, replaced.clone())
            .unwrap();
        let tabs = store.list_history_tabs().unwrap();
        assert_eq!(tabs[0].filter, replaced);
        assert_eq!(tabs[1].label, "Beta Renamed");

        // Reorder: move Gamma to the front; every position stays dense.
        store.set_history_tab_position(c.id, 0).unwrap();
        let tabs = store.list_history_tabs().unwrap();
        assert_eq!(
            tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![c.id, a.id, b.id]
        );
        assert_eq!(
            tabs.iter().map(|tab| tab.position).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );

        // Clamping: moving a tab past the end lands on the last slot.
        store.set_history_tab_position(c.id, 99).unwrap();
        let tabs = store.list_history_tabs().unwrap();
        assert_eq!(
            tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![a.id, b.id, c.id]
        );

        // Deleting the middle tab renumbers the rest densely.
        store.delete_history_tab(b.id).unwrap();
        let tabs = store.list_history_tabs().unwrap();
        assert_eq!(
            tabs.iter()
                .map(|tab| (tab.id, tab.position))
                .collect::<Vec<_>>(),
            vec![(a.id, 0), (c.id, 1)]
        );

        // Errors: blank labels and unknown ids.
        assert!(matches!(
            store.create_history_tab("   ", HistoryFilter::default()),
            Err(StorageError::InvalidInput("history tab label is required"))
        ));
        assert!(matches!(
            store.rename_history_tab(a.id, "  "),
            Err(StorageError::InvalidInput("history tab label is required"))
        ));
        let unknown = Uuid::new_v4();
        assert!(matches!(
            store.rename_history_tab(unknown, "Nope"),
            Err(StorageError::DocumentNotFound("history tab was not found"))
        ));
        assert!(matches!(
            store.update_history_tab_filter(unknown, HistoryFilter::default()),
            Err(StorageError::DocumentNotFound("history tab was not found"))
        ));
        assert!(matches!(
            store.set_history_tab_position(unknown, 0),
            Err(StorageError::DocumentNotFound("history tab was not found"))
        ));
        assert!(matches!(
            store.delete_history_tab(unknown),
            Err(StorageError::DocumentNotFound("history tab was not found"))
        ));
        assert_eq!(store.list_history_tabs().unwrap().len(), 2);
    }

    #[test]
    fn history_tabs_corrupt_filter_json_falls_back_to_all_with_a_visible_warning() {
        let mut store = LocalStore::in_memory().unwrap();
        let mut filter = HistoryFilter::default();
        filter.kind = HistoryKindFilter::Purchase;
        let tab = store.create_history_tab("Purchases", filter).unwrap();

        // Corrupt JSON: the tab survives with the All filter and a warning.
        store
            .connection
            .execute(
                "UPDATE history_tabs SET filter_json = 'not-json' WHERE id = ?1",
                params![tab.id.to_string()],
            )
            .unwrap();
        let tabs = store.list_history_tabs().unwrap();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, tab.id);
        assert_eq!(tabs[0].label, "Purchases");
        assert_eq!(tabs[0].filter, HistoryFilter::default());
        assert_eq!(tabs[0].position, 0);
        let warning = tabs[0]
            .parse_warning
            .as_deref()
            .expect("warning must surface");
        assert!(
            warning.contains("reset to All"),
            "unexpected warning: {warning}"
        );

        // A known schema with an unknown enum value behaves the same way.
        store
            .connection
            .execute(
                "UPDATE history_tabs SET filter_json = '{\"kind\":\"mystery\"}' WHERE id = ?1",
                params![tab.id.to_string()],
            )
            .unwrap();
        let tabs = store.list_history_tabs().unwrap();
        assert_eq!(tabs[0].filter, HistoryFilter::default());
        assert!(tabs[0].parse_warning.is_some());

        // An empty object is valid and clean: every field defaults, no warning.
        store
            .connection
            .execute(
                "UPDATE history_tabs SET filter_json = '{}' WHERE id = ?1",
                params![tab.id.to_string()],
            )
            .unwrap();
        let tabs = store.list_history_tabs().unwrap();
        assert_eq!(tabs[0].filter, HistoryFilter::default());
        assert!(tabs[0].parse_warning.is_none());

        // Unknown fields are forward-compatible and do not warn.
        store
            .connection
            .execute(
                "UPDATE history_tabs SET filter_json = '{\"kind\":\"sale\",\"future_field\":7}' WHERE id = ?1",
                params![tab.id.to_string()],
            )
            .unwrap();
        let tabs = store.list_history_tabs().unwrap();
        assert_eq!(tabs[0].filter.kind, HistoryKindFilter::Sale);
        assert!(tabs[0].parse_warning.is_none());
    }

    #[test]
    fn history_filter_serialization_round_trips_and_defaults_missing_fields() {
        let mut filter = HistoryFilter::default();
        filter.kind = HistoryKindFilter::Sale;
        filter.status = HistoryStatusFilter::Completed;
        filter.from_date = Some("01/12/2026".into());
        filter.to_date = Some("15/12/2026".into());
        filter.query = Some("north".into());
        filter.payment_method = Some("UPI".into());
        filter.fiscal_year_start = Some(2025);
        filter.quarter = Some(4);
        let text = serde_json::to_string(&filter).unwrap();
        assert_eq!(
            serde_json::from_str::<HistoryFilter>(&text).unwrap(),
            filter
        );
        let restored = serde_json::from_str::<HistoryFilter>(&text).unwrap();
        assert_eq!(restored.payment_method, Some("UPI".to_owned()));
        assert_eq!(restored.fiscal_year_start, Some(2025));
        assert_eq!(restored.quarter, Some(4));

        // Every field is optional: `{}` is the All-equivalent filter.
        assert_eq!(
            serde_json::from_str::<HistoryFilter>("{}").unwrap(),
            HistoryFilter::default()
        );
        let partial: HistoryFilter =
            serde_json::from_str("{\"kind\":\"purchase\",\"query\":\"a_b\"}").unwrap();
        assert_eq!(partial.kind, HistoryKindFilter::Purchase);
        assert_eq!(partial.status, HistoryStatusFilter::All);
        assert_eq!(partial.from_date, None);
        assert_eq!(partial.query, Some("a_b".to_owned()));
        assert_eq!(partial.payment_method, None);
        assert_eq!(partial.fiscal_year_start, None);
        assert_eq!(partial.quarter, None);
    }

    #[test]
    fn history_sale_fiscal_year_and_quarter_filters_apply_only_to_sales() {
        let mut store = LocalStore::in_memory().unwrap();
        sale_draft(&mut store, "S-25-Q1", "15/05/2025", "Walk-in", None);
        sale_draft(&mut store, "S-25-Q2", "15/08/2025", "Walk-in", None);
        sale_draft(&mut store, "S-25-Q4", "15/02/2026", "Walk-in", None);
        sale_draft(&mut store, "S-26-Q1", "15/05/2026", "Walk-in", None);
        purchase_draft(&mut store, "P-2025", "15/05/2025", "Vendor", None);

        let numbers = |store: &LocalStore, filter: &HistoryFilter| {
            let mut numbers = rows_of(store, filter)
                .into_iter()
                .map(|row| row.number)
                .collect::<Vec<_>>();
            numbers.sort();
            numbers
        };

        // Fiscal-year-only over sales.
        let mut filter = HistoryFilter::default();
        filter.kind = HistoryKindFilter::Sale;
        filter.fiscal_year_start = Some(2025);
        assert_eq!(
            numbers(&store, &filter),
            vec!["S-25-Q1", "S-25-Q2", "S-25-Q4"]
        );

        // Fiscal year + quarter narrows further; the sequence is never used
        // for filtering, and Q1 spans April–June only.
        filter.quarter = Some(1);
        assert_eq!(numbers(&store, &filter), vec!["S-25-Q1"]);

        // An out-of-range quarter is ignored rather than matching nothing.
        filter.quarter = Some(9);
        assert_eq!(
            numbers(&store, &filter),
            vec!["S-25-Q1", "S-25-Q2", "S-25-Q4"]
        );

        // Sale-only: with kind=All the unfiltered purchase stays visible while
        // sales are restricted by the fiscal tags.
        let mut all = filter.clone();
        all.kind = HistoryKindFilter::All;
        all.quarter = Some(2);
        assert_eq!(numbers(&store, &all), vec!["P-2025", "S-25-Q2"]);

        // An absent fiscal year constrains only the quarter across all years.
        let mut any_year = HistoryFilter::default();
        any_year.kind = HistoryKindFilter::Sale;
        any_year.quarter = Some(1);
        assert_eq!(numbers(&store, &any_year), vec!["S-25-Q1", "S-26-Q1"]);
    }

    #[test]
    fn history_sale_periods_lists_distinct_present_periods_newest_first() {
        let mut store = LocalStore::in_memory().unwrap();
        sale_draft(&mut store, "S-25-Q1-A", "01/04/2025", "Walk-in", None);
        sale_draft(&mut store, "S-25-Q1-B", "30/06/2025", "Walk-in", None);
        sale_draft(&mut store, "S-25-Q2", "01/07/2025", "Walk-in", None);
        sale_draft(&mut store, "S-25-Q4", "15/01/2026", "Walk-in", None);
        sale_draft(&mut store, "S-26-Q1", "01/04/2026", "Walk-in", None);
        sale_draft(&mut store, "S-BLANK", "", "Walk-in", None);
        purchase_draft(&mut store, "P-IGNORED", "15/05/2025", "Vendor", None);

        let periods = store.history_sale_periods().unwrap();
        assert_eq!(
            periods,
            vec![
                SalePeriod {
                    fiscal_year_start: 2026,
                    quarter: 1
                },
                SalePeriod {
                    fiscal_year_start: 2025,
                    quarter: 1
                },
                SalePeriod {
                    fiscal_year_start: 2025,
                    quarter: 2
                },
                SalePeriod {
                    fiscal_year_start: 2025,
                    quarter: 4
                },
            ],
            "distinct sale-only periods, newest fiscal year first; blank dates omitted"
        );

        // The blank-date sale still appears in history when no period filter is
        // applied, so NULL period columns never hide old/odd rows.
        let rows = rows_of(&store, &HistoryFilter::default());
        assert!(
            rows.iter().any(|row| row.number == "S-BLANK"),
            "a sale without a parseable bill date must remain listed"
        );
    }
}
