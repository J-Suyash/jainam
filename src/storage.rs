use std::error::Error;
use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::purchase_date;
use crate::purchase_document::{
    self, AttributionSnapshot, CalculationSnapshot, CaptureError, ChangeScope, CompletenessIssue,
    DocumentChange, IdentityResolution, LoadedPurchaseDocument, PartyDisplay, PurchaseAttribution,
    PurchaseCapture, PurchaseHistoryOperation, PurchaseSearchResult, SavePurchaseCapture,
    SavedPurchaseDocument, SavedPurchaseReceipt,
};

mod adjustment_lookup;
pub use adjustment_lookup::BillSuggestion;
pub mod commercial;
mod completion;
mod history;
mod invoice;
pub mod item_search;
mod ledger;
mod sale;
mod stock;
mod sync;

pub use history::{
    HistoryDocumentKind, HistoryFilter, HistoryKindFilter, HistoryRow, HistoryStatusFilter,
    HistoryTab, SalePeriod,
};
pub use invoice::InvoiceReader;
pub use item_search::{ItemMovement, ItemSearchResult};
pub use ledger::{
    LedgerBook, LedgerDocumentKind, LedgerEntry, LedgerParty, LedgerPartyKind, LedgerPayment,
};
pub use sale::{
    LoadedSaleDocument, SALE_COMPLETION_PENDING_OPERATION_SCHEMA, SALE_PENDING_OPERATION_SCHEMA,
    SaleSearchResult, SaveSaleCapture, SavedSaleDocument, SavedSaleReceipt,
};
pub use stock::StockRow;
pub use sync::{PendingSyncOperation, SyncCatalogItem, SyncConflictRecord};
pub use sync::{SUPPLIER_NAMESPACE, deterministic_supplier_id};

// The generated-barcode number space and formatter live in the pure domain
// module; storage re-exports them so existing callers keep one import path.
pub use crate::purchase_document::{BARCODE_NUMBER_MAX, BARCODE_NUMBER_MIN, generated_barcode};

/// Current inventory schema version. Version 1 is the legacy draft schema from
/// `0001_initial.sql`; version 2 adds typed purchase documents; version 3 adds
/// the explicit idempotent Add-item command with local sequential barcodes;
/// version 4 adds local completion, stock/payment/supplier/GST facts and item
/// defaults; version 5 adds the offline sync seen/conflict/state tables;
/// version 6 adds typed sale documents (no GST), sale completion/payment/stock
/// facts and history filter tabs; version 7 adds nullable fiscal-year/quarter
/// metadata on `sale_documents` for fiscal-year sale numbers and period
/// filtering; version 8 adds the internal commercial evidence/recognition kernel
/// plus the ordinary sync transport journal. The ordered migration runner
/// preserves existing legacy rows.
pub const SCHEMA_VERSION: i64 = 8;
const INITIAL_SCHEMA: &str = include_str!("../migrations/0001_initial.sql");
const V2_SCHEMA: &str = include_str!("../migrations/0002_purchase_documents.sql");
const V3_SCHEMA: &str = include_str!("../migrations/0003_purchase_item_commands.sql");
const V4_SCHEMA: &str = include_str!("../migrations/0004_purchase_completion.sql");
const V5_SCHEMA: &str = include_str!("../migrations/0005_sync.sql");
const V6_SCHEMA: &str = include_str!("../migrations/0006_sales.sql");
const V7_SCHEMA: &str = include_str!("../migrations/0007_sale_number_period.sql");
const V8_SCHEMA: &str = include_str!("../migrations/0008_commercial_kernel.sql");

const V4_TABLES: [&str; 24] = [
    "app_users",
    "audit_events",
    "devices",
    "item_groups",
    "item_stock",
    "items",
    "parties",
    "purchase_bills",
    "purchase_commands",
    "purchase_completion_commands",
    "purchase_completions",
    "purchase_document_changes",
    "purchase_document_revisions",
    "purchase_documents",
    "purchase_gst_register",
    "purchase_item_commands",
    "purchase_lines",
    "purchase_payments",
    "purchase_pending_operations",
    "purchase_sequence_counters",
    "purchase_stock_movements",
    "purchase_supplier_movements",
    "stores",
    "sync_outbox",
];

/// Exact table set owned by schema version 5, sorted.
const V5_TABLES: [&str; 27] = [
    "app_users",
    "audit_events",
    "devices",
    "item_groups",
    "item_stock",
    "items",
    "parties",
    "purchase_bills",
    "purchase_commands",
    "purchase_completion_commands",
    "purchase_completions",
    "purchase_document_changes",
    "purchase_document_revisions",
    "purchase_documents",
    "purchase_gst_register",
    "purchase_item_commands",
    "purchase_lines",
    "purchase_payments",
    "purchase_pending_operations",
    "purchase_sequence_counters",
    "purchase_stock_movements",
    "purchase_supplier_movements",
    "stores",
    "sync_conflicts",
    "sync_outbox",
    "sync_seen_ops",
    "sync_state",
];

/// Exact table set owned by schema version 6, sorted. Version 6 adds the sale
/// document/completion/payment/stock fact tables and `history_tabs`; there is
/// deliberately no `sale_gst_register`.
const V6_TABLES: [&str; 38] = [
    "app_users",
    "audit_events",
    "devices",
    "history_tabs",
    "item_groups",
    "item_stock",
    "items",
    "parties",
    "purchase_bills",
    "purchase_commands",
    "purchase_completion_commands",
    "purchase_completions",
    "purchase_document_changes",
    "purchase_document_revisions",
    "purchase_documents",
    "purchase_gst_register",
    "purchase_item_commands",
    "purchase_lines",
    "purchase_payments",
    "purchase_pending_operations",
    "purchase_sequence_counters",
    "purchase_stock_movements",
    "purchase_supplier_movements",
    "sale_commands",
    "sale_completion_commands",
    "sale_completions",
    "sale_document_changes",
    "sale_document_revisions",
    "sale_documents",
    "sale_payments",
    "sale_pending_operations",
    "sale_sequence_counters",
    "sale_stock_movements",
    "stores",
    "sync_conflicts",
    "sync_outbox",
    "sync_seen_ops",
    "sync_state",
];

/// Exact table set owned by schema version 7. Version 7 only adds nullable
/// columns and an index to `sale_documents`, so the sorted table-name
/// fingerprint is identical to version 6; the distinction is carried by the
/// `user_version` stamp (and a column-presence guard for an unstamped file).
const V7_TABLES: [&str; 38] = V6_TABLES;

const V8_ADDED_TABLES: &[&str] = &[
    "commercial_operations",
    "commercial_sequences",
    "commercial_replay_receipts",
    "commercial_draft_documents",
    "commercial_draft_revisions",
    "commercial_promises",
    "commercial_money_facts",
    "commercial_claims",
    "commercial_fact_links",
    "commercial_claim_decisions",
    "commercial_recognized_notes",
    "commercial_recognized_numbers",
    "commercial_recognized_entries",
    "commercial_recognized_reversals",
    "commercial_adjustment_cancellations",
    "commercial_counters",
    "commercial_number_sequences",
    "commercial_action_dependencies",
    "commercial_action_resources",
    "commercial_resource_heads",
    "commercial_cases",
    "commercial_case_resources",
    "commercial_case_events",
    "commercial_outbox",
    "commercial_publish_outbox",
    "commercial_inbox",
    "commercial_transport_progress",
    "commercial_bundles",
    "sync_transport_queue",
    "sync_transport_dependencies",
    "sync_transport_publications",
    "sync_transport_inbox",
    "sync_transport_progress",
];

const SEQUENCE_COUNTER_NAME: &str = "purchase_operation";
/// Marker stored on each serialized pending operation body.
pub const PENDING_OPERATION_SCHEMA: &str = "purchase_document.v2";
/// Bounded result count for typed-document search.
pub const MAX_SEARCH_LIMIT: usize = 100;

/// SQL expression that turns the stored day-first (`dd/mm/yyyy`) or legacy ISO
/// bill-date text into a sortable `yyyymmdd` key. Blank or unrecognised text
/// yields `NULL`, so it is excluded only when an explicit range is requested.
const BILL_DATE_KEY_SQL: &str = "
    CASE
        WHEN d.bill_date GLOB '[0-9][0-9]/[0-9][0-9]/[0-9][0-9][0-9][0-9]'
            THEN substr(d.bill_date, 7, 4) || substr(d.bill_date, 4, 2) || substr(d.bill_date, 1, 2)
        WHEN d.bill_date GLOB '[0-9][0-9].[0-9][0-9].[0-9][0-9][0-9][0-9]'
            THEN substr(d.bill_date, 7, 4) || substr(d.bill_date, 4, 2) || substr(d.bill_date, 1, 2)
        WHEN d.bill_date GLOB '[0-9][0-9]-[0-9][0-9]-[0-9][0-9][0-9][0-9]'
            THEN substr(d.bill_date, 7, 4) || substr(d.bill_date, 4, 2) || substr(d.bill_date, 1, 2)
        WHEN d.bill_date GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'
            THEN substr(d.bill_date, 1, 4) || substr(d.bill_date, 6, 2) || substr(d.bill_date, 9, 2)
        ELSE NULL
    END
";

const BUSY_TIMEOUT_MS: i64 = 3000;

/// Exact table set owned by schema version 1, sorted.
const V1_TABLES: [&str; 10] = [
    "app_users",
    "audit_events",
    "devices",
    "item_groups",
    "items",
    "parties",
    "purchase_bills",
    "purchase_lines",
    "stores",
    "sync_outbox",
];

/// Exact table set owned by schema version 2, sorted.
const V2_TABLES: [&str; 16] = [
    "app_users",
    "audit_events",
    "devices",
    "item_groups",
    "items",
    "parties",
    "purchase_bills",
    "purchase_commands",
    "purchase_document_changes",
    "purchase_document_revisions",
    "purchase_documents",
    "purchase_lines",
    "purchase_pending_operations",
    "purchase_sequence_counters",
    "stores",
    "sync_outbox",
];

/// Exact table set owned by schema version 3, sorted.
const V3_TABLES: [&str; 17] = [
    "app_users",
    "audit_events",
    "devices",
    "item_groups",
    "items",
    "parties",
    "purchase_bills",
    "purchase_commands",
    "purchase_document_changes",
    "purchase_document_revisions",
    "purchase_documents",
    "purchase_item_commands",
    "purchase_lines",
    "purchase_pending_operations",
    "purchase_sequence_counters",
    "stores",
    "sync_outbox",
];

#[derive(Debug)]
pub enum StorageError {
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    FutureSchema(i64),
    ForeignDatabase,
    Busy,
    InvalidInput(&'static str),
    BillNotFound,
    BillNotDraft,
    ItemNotFound,
    DocumentNotFound(&'static str),
    StaleRevision {
        document_id: Uuid,
        expected_revision: i64,
        current_revision: i64,
    },
    CommandReused {
        command_id: Uuid,
    },
    UnknownLinkedIdentity {
        kind: &'static str,
        id: Uuid,
    },
    RegistrationConflict {
        kind: &'static str,
        id: Uuid,
    },
    Capture(CaptureError),
    CorruptDocument(&'static str),
    /// The local `J100000..=J999999` number space has no unused code left.
    BarcodeSpaceExhausted,
    DuplicateInvoiceConfirmationRequired {
        warnings: Vec<String>,
    },
    StaleCompletion {
        expected_completed_revision: i64,
        current_completed_revision: i64,
    },
    CompletionValidation(String),
    /// B1 does not yet expose guarded bill re-completion with external facts.
    /// Existing command retries remain valid; new edits must not bypass it.
    CommercialGuardRequired,
    /// A sync/catalog replication conflict. The message is a stable explanation
    /// for the conflict log; the caller decides whether to retry or surface it.
    SyncConflict(String),
    /// The operation's base content differs from this replica even though the
    /// revision number matches. This is the branch-divergence guard.
    SyncDiverged(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateInvoiceConfirmationRequired { warnings } => write!(
                formatter,
                "{}; confirm completion to continue",
                warnings.join(" ")
            ),
            Self::StaleCompletion {
                expected_completed_revision,
                current_completed_revision,
            } => write!(
                formatter,
                "completed revision conflict: expected {expected_completed_revision}, current {current_completed_revision}; reopen and review"
            ),
            Self::CompletionValidation(message) => formatter.write_str(message),
            Self::CommercialGuardRequired => formatter.write_str(
                "bill has external commercial settlements; guarded correction is not yet available",
            ),
            Self::SyncConflict(message) => {
                write!(formatter, "sync conflict: {message}")
            }
            Self::SyncDiverged(message) => {
                write!(formatter, "sync branch diverged: {message}")
            }
            Self::Sqlite(error) => write!(formatter, "database error: {error}"),
            Self::Json(error) => write!(formatter, "serialization error: {error}"),
            Self::FutureSchema(version) => write!(
                formatter,
                "database schema version {version} is newer than this app supports"
            ),
            Self::ForeignDatabase => {
                formatter.write_str("database is not a Jainam inventory database")
            }
            Self::Busy => formatter.write_str("database is busy; try again"),
            Self::InvalidInput(message) => formatter.write_str(message),
            Self::BillNotFound => formatter.write_str("purchase bill was not found"),
            Self::BillNotDraft => formatter.write_str("items can only be added to a draft bill"),
            Self::ItemNotFound => formatter.write_str("item was not found"),
            Self::DocumentNotFound(message) => formatter.write_str(message),
            Self::StaleRevision {
                expected_revision,
                current_revision,
                ..
            } => write!(
                formatter,
                "document revision conflict: expected revision {expected_revision}, current revision {current_revision}"
            ),
            Self::CommandReused { command_id } => write!(
                formatter,
                "command {command_id} was already used with a different request"
            ),
            Self::UnknownLinkedIdentity { kind, id } => {
                write!(formatter, "unknown linked {kind} {id}")
            }
            Self::RegistrationConflict { kind, id } => write!(
                formatter,
                "{kind} {id} is already registered with different attributes"
            ),
            Self::Capture(error) => write!(formatter, "{error}"),
            Self::CorruptDocument(reason) => {
                write!(formatter, "saved purchase document is malformed: {reason}")
            }
            Self::BarcodeSpaceExhausted => write!(
                formatter,
                "no unused local barcode remains in J100000-J999999"
            ),
        }
    }
}

impl Error for StorageError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Capture(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(value: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(error, _) = &value {
            if error.code == rusqlite::ErrorCode::DatabaseBusy
                || error.code == rusqlite::ErrorCode::DatabaseLocked
            {
                return Self::Busy;
            }
        }
        Self::Sqlite(value)
    }
}

impl From<serde_json::Error> for StorageError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

impl From<CaptureError> for StorageError {
    fn from(value: CaptureError) -> Self {
        Self::Capture(value)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AuditActor {
    pub user_id: Option<Uuid>,
    pub device_id: Option<Uuid>,
}

#[derive(Clone, Debug)]
pub enum ItemSelection {
    Existing(Uuid),
    New(NewItem),
}

#[derive(Clone, Debug)]
pub struct NewItem {
    pub name: String,
    pub group_name: Option<String>,
    pub barcode: Option<String>,
    pub hsn_code: Option<String>,
}

#[derive(Clone, Debug)]
pub struct BillSearchResult {
    pub id: Uuid,
    pub supplier_invoice_number: String,
    pub supplier_name: Option<String>,
    pub status: String,
}

/// Bootstrap result for an explicitly registered actor. A registered actor is a
/// foreign-key target for attribution, never proof of authentication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredActor {
    pub user_id: Uuid,
    pub login_name: String,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredDevice {
    pub device_id: Uuid,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredStore {
    pub store_id: Uuid,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredGroup {
    pub group_id: Uuid,
    pub name: String,
}

/// One read-only supplier suggestion. Duplicate names/identities are preserved;
/// no price or balances are supplied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogPartyMatch {
    pub party_id: Uuid,
    pub name: String,
    pub phone: String,
    pub address: String,
    pub gstin: String,
    pub email: String,
}

/// One read-only item suggestion. Duplicate names with distinct barcodes stay
/// distinct because no row is merged or de-duplicated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogItemMatch {
    pub item_id: Uuid,
    pub name: String,
    pub barcode: String,
    pub hsn_code: String,
    pub group_name: String,
    /// Stored MRP default from the item master; blank when never recorded.
    pub default_mrp: String,
    /// Stored selling-price default from the item master; blank when never
    /// recorded.
    pub default_selling_price: String,
}

/// Explicit **Add item** command. This is the only path that creates a catalog
/// item master; typing, autosave and draft save never call it.
///
/// `barcode: None` (or blank) asks the store to pick the next local sequential
/// `J` + six-digit code from the items table. A supplied barcode is used
/// verbatim, so typed/scanned/manual codes are preserved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePurchaseItemOnAdd {
    pub command_id: Uuid,
    pub device_id: Uuid,
    pub name: String,
    pub group_name: Option<String>,
    pub barcode: Option<String>,
    pub hsn_code: Option<String>,
}

/// Result of an explicit Add command. `created` is `false` when an exact
/// supplied barcode linked to an existing item or when the command replayed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedPurchaseItem {
    pub item_id: Uuid,
    pub name: String,
    pub group_name: String,
    pub barcode: Option<String>,
    pub hsn_code: Option<String>,
    pub identity_resolution: IdentityResolution,
    pub created: bool,
    /// Advisory only. Same-named distinct products are allowed and warned about.
    pub warnings: Vec<String>,
}

pub struct LocalStore {
    connection: Connection,
}

impl LocalStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = path.as_ref();
        let file_backed = path != Path::new(":memory:");
        let store = Self::from_connection(Connection::open(path)?, file_backed)?;
        if file_backed {
            restrict_inventory_permissions(path);
        }
        Ok(store)
    }

    pub fn in_memory() -> Result<Self, StorageError> {
        Self::from_connection(Connection::open(":memory:")?, false)
    }

    fn from_connection(
        mut connection: Connection,
        file_backed: bool,
    ) -> Result<Self, StorageError> {
        connection.execute_batch(&format!(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = {BUSY_TIMEOUT_MS};"
        ))?;
        if file_backed {
            // Every schema upgrade snapshots the existing file first, named
            // with the release version, before touching the active database.
            if let Some(path) = connection.path() {
                backup_database_before_migration(Path::new(path), &connection)?;
            }
        }
        migrate(&mut connection)?;

        // Journal decision: local single-host file databases use write-ahead
        // logging for better reader/writer concurrency. This is deliberately
        // applied only after the file is confirmed to be ours, so a rejected
        // foreign/newer database is never mutated. WAL assumes a local file;
        // placing the database on a network/shared share is unsupported and not
        // claimed. An in-memory database has no journal mode to change.
        if file_backed {
            let _ = connection.query_row("PRAGMA journal_mode = WAL;", [], |_row| Ok(()));
        }

        Ok(Self { connection })
    }

    pub fn schema_version(&self) -> Result<i64, StorageError> {
        Ok(self
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    /// SQLite's structural integrity check, used by headless diagnostics and
    /// pre-update validation. Read-only; returns `"ok"` for a healthy file.
    pub fn integrity_check(&self) -> Result<String, StorageError> {
        Ok(self
            .connection
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))?)
    }

    pub fn create_party(
        &mut self,
        name: &str,
        address: Option<&str>,
        phone: Option<&str>,
        gstin: Option<&str>,
        email: Option<&str>,
        actor: AuditActor,
    ) -> Result<Uuid, StorageError> {
        let now = now_ms();
        let transaction = self.connection.transaction()?;
        let supplier = crate::purchase_document::SupplierCapture {
            party_id: None,
            name: name.into(),
            address: address.unwrap_or("").into(),
            contact: phone.unwrap_or("").into(),
            gstin: gstin.unwrap_or("").into(),
            email: email.unwrap_or("").into(),
        };
        let id = Self::create_party_in_tx(&transaction, &supplier, actor, now)?;
        transaction.commit()?;
        Ok(id)
    }

    fn create_party_in_tx(
        transaction: &Transaction<'_>,
        supplier: &crate::purchase_document::SupplierCapture,
        actor: AuditActor,
        now: i64,
    ) -> Result<Uuid, StorageError> {
        let name = supplier.name.trim();
        if name.is_empty() {
            return Err(StorageError::InvalidInput("party name is required"));
        }
        let contacts = crate::supplier_validation::validate_contacts(
            &supplier.contact,
            &supplier.gstin,
            &supplier.email,
        )
        .map_err(|error| StorageError::CompletionValidation(error.to_string()))?;
        let id = Uuid::new_v4();
        transaction.execute(
            "INSERT INTO parties
                (id, name, address, phone, gstin, email, created_at_ms, updated_at_ms,
                 created_by_user_id, updated_by_user_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?8)",
            params![
                id.to_string(),
                name,
                supplier.address.trim(),
                contacts.phone,
                contacts.gstin,
                contacts.email,
                now,
                actor.user_id.map(|value| value.to_string()),
            ],
        )?;
        record_event(
            transaction,
            "party",
            id,
            "created",
            1,
            "party created",
            now,
            actor,
        )?;
        Ok(id)
    }

    pub fn create_draft_bill(
        &mut self,
        supplier_party_id: Option<Uuid>,
        store_id: Option<Uuid>,
        supplier_invoice_number: Option<&str>,
        bill_date: Option<&str>,
        actor: AuditActor,
    ) -> Result<Uuid, StorageError> {
        let id = Uuid::new_v4();
        let now = now_ms();
        let invoice_number = supplier_invoice_number
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO purchase_bills
                (id, store_id, supplier_party_id, supplier_invoice_number, bill_date,
                 status, created_at_ms, updated_at_ms, created_by_user_id,
                 updated_by_user_id, created_on_device_id, updated_on_device_id)
             VALUES (?1, ?2, ?3, ?4, ?5, 'draft', ?6, ?6, ?7, ?7, ?8, ?8)",
            params![
                id.to_string(),
                store_id.map(|value| value.to_string()),
                supplier_party_id.map(|value| value.to_string()),
                invoice_number,
                bill_date,
                now,
                actor.user_id.map(|value| value.to_string()),
                actor.device_id.map(|value| value.to_string()),
            ],
        )?;
        record_event(
            &transaction,
            "purchase_bill",
            id,
            "draft_created",
            1,
            "purchase bill draft created",
            now,
            actor,
        )?;
        transaction.commit()?;
        Ok(id)
    }

    /// Adds one line and any newly selected item/group in one local transaction.
    /// This deliberately creates no stock or ledger movement.
    pub fn add_draft_line(
        &mut self,
        bill_id: Uuid,
        item: ItemSelection,
        quantity_input: &str,
        sticker_quantity: Option<i64>,
        actor: AuditActor,
    ) -> Result<Uuid, StorageError> {
        if quantity_input.trim().is_empty() {
            return Err(StorageError::InvalidInput("quantity is required"));
        }
        if sticker_quantity.is_some_and(|quantity| quantity < 0) {
            return Err(StorageError::InvalidInput(
                "sticker quantity cannot be negative",
            ));
        }

        let now = now_ms();
        let transaction = self.connection.transaction()?;
        let status = transaction
            .query_row(
                "SELECT status FROM purchase_bills WHERE id = ?1",
                [bill_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        match status.as_deref() {
            None => return Err(StorageError::BillNotFound),
            Some("draft") => {}
            Some(_) => return Err(StorageError::BillNotDraft),
        }

        let (item_id, item_name, barcode, hsn_code) = match item {
            ItemSelection::Existing(item_id) => {
                let snapshot = transaction
                    .query_row(
                        "SELECT name, barcode, hsn_code
                         FROM items WHERE id = ?1",
                        [item_id.to_string()],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, Option<String>>(1)?,
                                row.get::<_, Option<String>>(2)?,
                            ))
                        },
                    )
                    .optional()?
                    .ok_or(StorageError::ItemNotFound)?;
                (item_id, snapshot.0, snapshot.1, snapshot.2)
            }
            ItemSelection::New(new_item) => {
                let name = new_item.name.trim();
                if name.is_empty() {
                    return Err(StorageError::InvalidInput("item name is required"));
                }

                let group_id =
                    ensure_group(&transaction, new_item.group_name.as_deref(), now, actor)?;
                let item_id = Uuid::new_v4();
                let barcode = clean_optional(new_item.barcode);
                let hsn_code = clean_optional(new_item.hsn_code);
                transaction.execute(
                    "INSERT INTO items
                        (id, name, item_group_id, barcode, hsn_code,
                         created_at_ms, updated_at_ms, created_by_user_id, updated_by_user_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?7)",
                    params![
                        item_id.to_string(),
                        name,
                        group_id.map(|value| value.to_string()),
                        barcode,
                        hsn_code,
                        now,
                        actor.user_id.map(|value| value.to_string()),
                    ],
                )?;
                record_event(
                    &transaction,
                    "item",
                    item_id,
                    "created_from_purchase_draft",
                    1,
                    "item created while adding a draft line",
                    now,
                    actor,
                )?;
                (item_id, name.to_owned(), barcode, hsn_code)
            }
        };

        let line_number: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(line_number), 0) + 1
             FROM purchase_lines WHERE purchase_bill_id = ?1",
            [bill_id.to_string()],
            |row| row.get(0),
        )?;
        let line_id = Uuid::new_v4();
        transaction.execute(
            "INSERT INTO purchase_lines
                (id, purchase_bill_id, line_number, item_id, item_name_snapshot,
                 barcode_snapshot, hsn_code_snapshot, quantity_input, sticker_quantity,
                 created_at_ms, created_by_user_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                line_id.to_string(),
                bill_id.to_string(),
                line_number,
                item_id.to_string(),
                item_name,
                barcode,
                hsn_code,
                quantity_input.trim(),
                sticker_quantity,
                now,
                actor.user_id.map(|value| value.to_string()),
            ],
        )?;

        transaction.execute(
            "UPDATE purchase_bills
             SET revision = revision + 1, updated_at_ms = ?2,
                 updated_by_user_id = ?3, updated_on_device_id = ?4
             WHERE id = ?1 AND status = 'draft'",
            params![
                bill_id.to_string(),
                now,
                actor.user_id.map(|value| value.to_string()),
                actor.device_id.map(|value| value.to_string()),
            ],
        )?;
        let revision: i64 = transaction.query_row(
            "SELECT revision FROM purchase_bills WHERE id = ?1",
            [bill_id.to_string()],
            |row| row.get(0),
        )?;
        record_event(
            &transaction,
            "purchase_bill",
            bill_id,
            "draft_line_added",
            revision,
            &format!("line_id={line_id}"),
            now,
            actor,
        )?;
        transaction.commit()?;
        Ok(line_id)
    }

    /// Legacy v1 invoice search. `%` and `_` are treated as ordinary invoice
    /// characters, not wildcards. This is separate from the v2 typed-document
    /// search and does not mix legacy rows into it.
    pub fn search_bills_by_invoice(
        &self,
        invoice_fragment: &str,
    ) -> Result<Vec<BillSearchResult>, StorageError> {
        let pattern = format!("%{}%", escape_like(invoice_fragment.trim()));
        let mut statement = self.connection.prepare(
            "SELECT b.id, b.supplier_invoice_number, p.name, b.status
             FROM purchase_bills AS b
             LEFT JOIN parties AS p ON p.id = b.supplier_party_id
             WHERE b.supplier_invoice_number COLLATE NOCASE LIKE ?1 ESCAPE '\\'
             ORDER BY b.updated_at_ms DESC, b.id",
        )?;
        let rows = statement.query_map([pattern], |row| {
            let id: String = row.get(0)?;
            Ok(BillSearchResult {
                id: Uuid::parse_str(&id).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
                supplier_invoice_number: row.get(1)?,
                supplier_name: row.get(2)?,
                status: row.get(3)?,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    // -----------------------------------------------------------------
    // Typed purchase documents (v2)
    // -----------------------------------------------------------------

    /// Saves one raw capture as an immutable revision inside a single immediate
    /// transaction. The caller's command id and canonical request provide
    /// idempotency; the expected revision guards against stale writers; the
    /// local sequence is allocated from a dedicated counter row in the same
    /// transaction, so a rolled-back save leaves it unchanged.
    pub fn save_purchase_capture(
        &mut self,
        request: SavePurchaseCapture,
    ) -> Result<SavedPurchaseReceipt, StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let receipt = Self::save_purchase_capture_in_tx(&transaction, request)?;
        transaction.commit()?;
        Ok(receipt)
    }

    /// Shared append seam: the caller owns the encompassing transaction.
    fn save_purchase_capture_in_tx(
        transaction: &Transaction<'_>,
        request: SavePurchaseCapture,
    ) -> Result<SavedPurchaseReceipt, StorageError> {
        commercial::guard_legacy_command_id(transaction, request.command_id)?;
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
                "SELECT 1 FROM purchase_completion_commands WHERE command_id = ?1",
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
                 FROM purchase_commands WHERE command_id = ?1",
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
            let receipt: SavedPurchaseReceipt =
                serde_json::from_str(&stored_receipt).map_err(|_| {
                    StorageError::CorruptDocument("stored command receipt is not valid JSON")
                })?;
            // No writes occurred; the immediate transaction is dropped.
            return Ok(receipt);
        }

        // 2. Price the capture, or preserve it as an incomplete draft.
        let (snapshot, issues) = match purchase_document::compute_calculation(&request.capture) {
            Ok(snapshot) => (Some(snapshot), Vec::new()),
            Err(issues) => (None, issues),
        };

        // 3. Compare the expected revision.
        let current_revision: Option<i64> = transaction
            .query_row(
                "SELECT current_revision FROM purchase_documents WHERE id = ?1",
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
                        "purchase document was not found",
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

        // 4. Validate existing catalog links. A save never creates or updates a
        //    master row, and a name is never resolved to an item implicitly.
        if let Some(party_id) = request.capture.supplier.party_id {
            ensure_party_exists(transaction, party_id)?;
        }
        for line in &request.capture.lines {
            if let Some(item_id) = line.item_id {
                ensure_item_exists(transaction, item_id)?;
            }
        }

        // 5. Snapshot attribution from registered rows; unknown ids are rejected.
        let attribution = resolve_attribution(transaction, &request.attribution)?;

        // 6. Allocate the database-local operation sequence.
        let local_sequence: i64 = transaction.query_row(
            "SELECT next_value FROM purchase_sequence_counters WHERE counter_name = ?1",
            [SEQUENCE_COUNTER_NAME],
            |row| row.get(0),
        )?;
        transaction.execute(
            "UPDATE purchase_sequence_counters
             SET next_value = next_value + 1
             WHERE counter_name = ?1",
            [SEQUENCE_COUNTER_NAME],
        )?;

        // 7. Upsert the current document row.
        let saved_payable = snapshot
            .as_ref()
            .map(|snapshot| snapshot.bill.payable.clone());
        let capture = &request.capture;
        let supplier = &capture.supplier;
        if parent_revision.is_none() {
            transaction.execute(
                "INSERT INTO purchase_documents
                    (id, supplier_party_id, supplier_invoice_number, bill_date, payment_mode,
                     supplier_name_text, supplier_contact_text, supplier_address_text,
                     supplier_gstin_text, supplier_email_text, current_revision, saved_payable,
                     created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)",
                params![
                    document_id.to_string(),
                    supplier.party_id.map(|id| id.to_string()),
                    capture.supplier_invoice_number.as_str(),
                    capture.bill_date.as_str(),
                    capture.payment_mode.as_key(),
                    supplier.name.as_str(),
                    supplier.contact.as_str(),
                    supplier.address.as_str(),
                    supplier.gstin.as_str(),
                    supplier.email.as_str(),
                    new_revision,
                    saved_payable.as_deref(),
                    now,
                ],
            )?;
        } else {
            transaction.execute(
                "UPDATE purchase_documents SET
                    supplier_party_id = ?2,
                    supplier_invoice_number = ?3,
                    bill_date = ?4,
                    payment_mode = ?5,
                    supplier_name_text = ?6,
                    supplier_contact_text = ?7,
                    supplier_address_text = ?8,
                    supplier_gstin_text = ?9,
                    supplier_email_text = ?10,
                    current_revision = ?11,
                    saved_payable = ?12,
                    updated_at_ms = ?13
                 WHERE id = ?1",
                params![
                    document_id.to_string(),
                    supplier.party_id.map(|id| id.to_string()),
                    capture.supplier_invoice_number.as_str(),
                    capture.bill_date.as_str(),
                    capture.payment_mode.as_key(),
                    supplier.name.as_str(),
                    supplier.contact.as_str(),
                    supplier.address.as_str(),
                    supplier.gstin.as_str(),
                    supplier.email.as_str(),
                    new_revision,
                    saved_payable.as_deref(),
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
            "INSERT INTO purchase_document_revisions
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
            Some(parent) => Some(load_capture(transaction, document_id, parent)?),
            None => None,
        };
        for change in purchase_document::document_changes(previous_capture.as_ref(), capture) {
            insert_change(transaction, document_id, new_revision, &change)?;
        }

        // 10. Build the receipt and advisory duplicate warnings.
        let duplicate_invoice_warnings = duplicate_warnings(
            transaction,
            document_id,
            capture.supplier_invoice_number.as_str(),
        )?;
        let receipt = SavedPurchaseReceipt {
            command_id: request.command_id,
            document_id,
            revision: new_revision,
            parent_revision,
            local_sequence,
            issues,
            duplicate_invoice_warnings,
        };
        let receipt_json = serde_json::to_string(&receipt)?;

        // 11. Command receipt for idempotency.
        transaction.execute(
            "INSERT INTO purchase_commands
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

        // 12. Serialized pending operation (foundation only, no wire protocol).
        transaction.execute(
            "INSERT INTO purchase_pending_operations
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
                PENDING_OPERATION_SCHEMA,
                request.command_id.to_string(),
                canonical.as_str(),
                receipt_json.as_str(),
                now,
            ],
        )?;

        Ok(receipt)
    }

    /// Loads the current revision and resolves the party display live from the
    /// parties table. Historical line values are never rewritten.
    ///
    /// The document row, its current revision row and the linked party row are
    /// read in one statement, so a concurrent save or party edit cannot make the
    /// returned document and party display disagree within this read.
    pub fn load_purchase_document(
        &self,
        document_id: Uuid,
    ) -> Result<Option<LoadedPurchaseDocument>, StorageError> {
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
                 FROM purchase_documents AS d
                 LEFT JOIN purchase_document_revisions AS r
                   ON r.document_id = d.id AND r.revision = d.current_revision
                 LEFT JOIN parties AS p ON p.id = d.supplier_party_id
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
        let document = revision_from_parts(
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
        // The capture keeps its frozen supplier text; only the displayed party
        // is live. A linked id with a missing row degrades to the captured text.
        let party_display = match (document.capture.supplier.party_id, linked_party_id) {
            (Some(party_id), Some(_)) => PartyDisplay::Linked {
                party_id,
                name: linked_party_name.unwrap_or_default(),
                address: linked_party_address,
                phone: linked_party_phone,
                gstin: linked_party_gstin,
                email: linked_party_email,
            },
            _ => PartyDisplay::Unresolved {
                entered_name: document.capture.supplier.name.clone(),
            },
        };
        Ok(Some(LoadedPurchaseDocument {
            document,
            party_display,
        }))
    }

    /// Reads one frozen revision exactly as stored; nothing is recomputed.
    pub fn load_purchase_revision(
        &self,
        document_id: Uuid,
        revision: i64,
    ) -> Result<Option<SavedPurchaseDocument>, StorageError> {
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
                 FROM purchase_document_revisions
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
        revision_from_parts(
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

    /// v2 typed-document search only. The fragment matches literally and
    /// case-insensitively over number, captured supplier name/contact and current
    /// linked party name/phone; `%` and `_` are ordinary characters. Legacy v1 bill
    /// rows are never mixed in.
    pub fn search_purchase_documents(
        &self,
        invoice_fragment: &str,
        limit: usize,
    ) -> Result<Vec<PurchaseSearchResult>, StorageError> {
        self.search_purchase_documents_in_range(invoice_fragment, None, None, 0, limit)
    }

    /// Paged typed-document search with an optional inclusive bill-date range.
    ///
    /// `from_date`/`to_date` are day-first `dd/mm/yyyy` text (or `None` for an
    /// open end). Ordering is newest-updated first. `offset` skips already-loaded
    /// rows so the UI can append another page.
    pub fn search_purchase_documents_in_range(
        &self,
        invoice_fragment: &str,
        from_date: Option<&str>,
        to_date: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<PurchaseSearchResult>, StorageError> {
        self.search_purchase_documents_filtered(
            invoice_fragment,
            from_date,
            to_date,
            offset,
            limit,
            false,
        )
    }

    /// Completed purchase source lookup filters drafts before limiting results.
    pub fn search_completed_purchase_documents(
        &self,
        fragment: &str,
        limit: usize,
    ) -> Result<Vec<PurchaseSearchResult>, StorageError> {
        self.search_purchase_documents_filtered(fragment, None, None, 0, limit, true)
    }

    fn search_purchase_documents_filtered(
        &self,
        invoice_fragment: &str,
        from_date: Option<&str>,
        to_date: Option<&str>,
        offset: usize,
        limit: usize,
        completed_only: bool,
    ) -> Result<Vec<PurchaseSearchResult>, StorageError> {
        let pattern = format!("%{}%", escape_like(invoice_fragment.trim()));
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT) as i64;
        let offset = offset as i64;
        let from_key = from_date.and_then(bill_date_key);
        let to_key = to_date.and_then(bill_date_key);
        let sql = format!(
            "SELECT d.id, d.supplier_invoice_number,
                    COALESCE(p.name, NULLIF(d.supplier_name_text, '')),
                    d.bill_date, d.current_revision, d.saved_payable,
                    d.current_completed_revision, d.payment_mode
             FROM purchase_documents AS d
             LEFT JOIN parties AS p ON p.id = d.supplier_party_id
             WHERE (d.supplier_invoice_number COLLATE NOCASE LIKE ?1 ESCAPE '\\'
                  OR d.supplier_name_text COLLATE NOCASE LIKE ?1 ESCAPE '\\'
                  OR d.supplier_contact_text COLLATE NOCASE LIKE ?1 ESCAPE '\\'
                  OR COALESCE(p.name, '') COLLATE NOCASE LIKE ?1 ESCAPE '\\'
                  OR COALESCE(p.phone, '') COLLATE NOCASE LIKE ?1 ESCAPE '\\')
               AND (?2 IS NULL OR {BILL_DATE_KEY_SQL} >= ?2)
                AND (?3 IS NULL OR {BILL_DATE_KEY_SQL} <= ?3)
                AND (?6 = 0 OR d.current_completed_revision IS NOT NULL)
             ORDER BY d.updated_at_ms DESC, d.id
             LIMIT ?4 OFFSET ?5"
        );
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement.query_map(
            params![pattern, from_key, to_key, limit, offset, completed_only],
            |row| {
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
            },
        )?;

        let mut results = Vec::new();
        for row in rows {
            let (
                id,
                supplier_invoice_number,
                supplier_name,
                bill_date,
                revision,
                saved_payable,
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
            } else if saved_payable.is_some() {
                "priced"
            } else {
                "incomplete"
            };
            results.push(PurchaseSearchResult {
                document_id,
                supplier_invoice_number,
                supplier_name,
                bill_date,
                payment_mode,
                status: status.to_owned(),
                revision,
                saved_payable,
            });
        }
        Ok(results)
    }

    /// Today's date on the database host, in the same day-first text the bill
    /// date field stores. Using SQLite keeps the value in local time without a
    /// new date dependency in the application.
    pub fn today_local_date(&self) -> Result<String, StorageError> {
        let text: String = self.connection.query_row(
            "SELECT strftime('%d/%m/%Y', 'now', 'localtime')",
            [],
            |row| row.get(0),
        )?;
        Ok(text)
    }

    /// Append-only history for one document, oldest revision first.
    pub fn purchase_history(
        &self,
        document_id: Uuid,
    ) -> Result<Vec<PurchaseHistoryOperation>, StorageError> {
        let exists: Option<i64> = self
            .connection
            .query_row(
                "SELECT current_revision FROM purchase_documents WHERE id = ?1",
                [document_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(StorageError::DocumentNotFound(
                "purchase document was not found",
            ));
        }

        type HistoryRow = (
            i64,
            Option<i64>,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let mut statement = self.connection.prepare(
            "SELECT revision, parent_revision, saved_at_ms, actor_user_id, actor_display_name,
                    device_id, device_display_name, client_ip
             FROM purchase_document_revisions
             WHERE document_id = ?1
             ORDER BY revision ASC",
        )?;
        let rows = statement.query_map([document_id.to_string()], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ))
        })?;

        let mut operations = Vec::new();
        for row in rows {
            let (
                revision,
                parent_revision,
                occurred_at_ms,
                actor_user_id,
                actor_display_name,
                device_id,
                device_display_name,
                client_ip,
            ): HistoryRow = row?;
            let attribution = AttributionSnapshot {
                user_id: parse_optional_uuid(actor_user_id)?,
                user_display_name: actor_display_name,
                device_id: parse_optional_uuid(device_id)?,
                device_display_name,
                client_ip,
            };
            let changes = self.load_changes(document_id, revision)?;
            let completion: Option<Option<i64>> = self.connection.query_row(
                "SELECT base_completed_revision FROM purchase_completions WHERE document_id=?1 AND revision=?2",
                params![document_id.to_string(),revision], |row| row.get(0),
            ).optional()?;
            operations.push(PurchaseHistoryOperation {
                document_id,
                revision,
                parent_revision,
                operation: if let Some(base) = completion {
                    if base.is_some() {
                        "completed_edit".to_owned()
                    } else {
                        "complete".to_owned()
                    }
                } else if parent_revision.is_none() {
                    "create".to_owned()
                } else {
                    "edit".to_owned()
                },
                occurred_at_ms,
                attribution,
                changes,
            });
        }
        Ok(operations)
    }

    /// Explicitly register an actor as a foreign-key target for attribution.
    /// This is not a credential and never logs anyone in. Re-registering the
    /// same id with identical attributes returns the existing row; a conflict is
    /// rejected rather than silently overwritten.
    pub fn register_purchase_actor(
        &mut self,
        user_id: Uuid,
        login_name: &str,
        display_name: &str,
    ) -> Result<RegisteredActor, StorageError> {
        let login_name = login_name.trim();
        let display_name = display_name.trim();
        if user_id.is_nil() {
            return Err(StorageError::InvalidInput("actor id is required"));
        }
        if login_name.is_empty() {
            return Err(StorageError::InvalidInput("actor login name is required"));
        }
        if display_name.is_empty() {
            return Err(StorageError::InvalidInput("actor display name is required"));
        }

        let transaction = self.connection.transaction()?;
        let existing: Option<(String, String)> = transaction
            .query_row(
                "SELECT login_name, display_name FROM app_users WHERE id = ?1",
                [user_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((stored_login, stored_display)) = existing {
            if stored_login.eq_ignore_ascii_case(login_name) && stored_display == display_name {
                transaction.commit()?;
                return Ok(RegisteredActor {
                    user_id,
                    login_name: stored_login,
                    display_name: stored_display,
                });
            }
            return Err(StorageError::RegistrationConflict {
                kind: "actor",
                id: user_id,
            });
        }

        // `app_users.login_name` is unique (NOCASE). A different id already
        // holding this login name is a typed conflict, not a raw SQL error.
        let login_owner: Option<String> = transaction
            .query_row(
                "SELECT id FROM app_users WHERE login_name = ?1 COLLATE NOCASE",
                [login_name],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(owner) = login_owner {
            let id = Uuid::parse_str(&owner).unwrap_or(user_id);
            return Err(StorageError::RegistrationConflict { kind: "actor", id });
        }

        transaction.execute(
            "INSERT INTO app_users (id, login_name, display_name, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![user_id.to_string(), login_name, display_name, now_ms()],
        )?;
        transaction.commit()?;
        Ok(RegisteredActor {
            user_id,
            login_name: login_name.to_owned(),
            display_name: display_name.to_owned(),
        })
    }

    pub fn register_purchase_device(
        &mut self,
        device_id: Uuid,
        display_name: &str,
    ) -> Result<RegisteredDevice, StorageError> {
        let display_name = display_name.trim();
        if device_id.is_nil() {
            return Err(StorageError::InvalidInput("device id is required"));
        }
        if display_name.is_empty() {
            return Err(StorageError::InvalidInput(
                "device display name is required",
            ));
        }

        let transaction = self.connection.transaction()?;
        let existing: Option<String> = transaction
            .query_row(
                "SELECT display_name FROM devices WHERE id = ?1",
                [device_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(stored) = existing {
            if stored == display_name {
                transaction.commit()?;
                return Ok(RegisteredDevice {
                    device_id,
                    display_name: stored,
                });
            }
            return Err(StorageError::RegistrationConflict {
                kind: "device",
                id: device_id,
            });
        }
        transaction.execute(
            "INSERT INTO devices (id, display_name, created_at_ms) VALUES (?1, ?2, ?3)",
            params![device_id.to_string(), display_name, now_ms()],
        )?;
        transaction.commit()?;
        Ok(RegisteredDevice {
            device_id,
            display_name: display_name.to_owned(),
        })
    }

    pub fn register_purchase_store(
        &mut self,
        store_id: Uuid,
        display_name: &str,
    ) -> Result<RegisteredStore, StorageError> {
        let display_name = display_name.trim();
        if store_id.is_nil() {
            return Err(StorageError::InvalidInput("store id is required"));
        }
        if display_name.is_empty() {
            return Err(StorageError::InvalidInput("store display name is required"));
        }

        let transaction = self.connection.transaction()?;
        let existing: Option<String> = transaction
            .query_row(
                "SELECT name FROM stores WHERE id = ?1",
                [store_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(stored) = existing {
            if stored.eq_ignore_ascii_case(display_name) {
                transaction.commit()?;
                return Ok(RegisteredStore {
                    store_id,
                    display_name: stored,
                });
            }
            return Err(StorageError::RegistrationConflict {
                kind: "store",
                id: store_id,
            });
        }
        let conflicting_id: Option<String> = transaction
            .query_row(
                "SELECT id FROM stores WHERE name = ?1 COLLATE NOCASE",
                [display_name],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(conflicting_id) = conflicting_id {
            let id = Uuid::parse_str(&conflicting_id).unwrap_or(store_id);
            return Err(StorageError::RegistrationConflict { kind: "store", id });
        }
        transaction.execute(
            "INSERT INTO stores (id, name, created_at_ms) VALUES (?1, ?2, ?3)",
            params![store_id.to_string(), display_name, now_ms()],
        )?;
        transaction.commit()?;
        Ok(RegisteredStore {
            store_id,
            display_name: display_name.to_owned(),
        })
    }

    /// Explicitly seed the built-in item groups. Idempotent; never invoked as a
    /// side effect of saving a purchase.
    pub fn seed_default_purchase_groups(&mut self) -> Result<Vec<RegisteredGroup>, StorageError> {
        const DEFAULTS: [&str; 4] = ["Books", "Stationery", "Uniforms", "General"];
        let transaction = self.connection.transaction()?;
        let now = now_ms();
        let mut groups = Vec::with_capacity(DEFAULTS.len());
        for name in DEFAULTS {
            let existing: Option<String> = transaction
                .query_row(
                    "SELECT id FROM item_groups WHERE name = ?1 COLLATE NOCASE",
                    [name],
                    |row| row.get(0),
                )
                .optional()?;
            let group_id = match existing {
                Some(id) => Uuid::parse_str(&id).map_err(|_| {
                    StorageError::CorruptDocument("stored item group id is not a UUID")
                })?,
                None => {
                    let id = Uuid::new_v4();
                    transaction.execute(
                        "INSERT INTO item_groups (id, name, is_builtin, created_at_ms)
                         VALUES (?1, ?2, 1, ?3)",
                        params![id.to_string(), name, now],
                    )?;
                    id
                }
            };
            groups.push(RegisteredGroup {
                group_id,
                name: name.to_owned(),
            });
        }
        transaction.commit()?;
        Ok(groups)
    }

    // -----------------------------------------------------------------
    // Read-only catalog suggestions (no writes, no prices)
    // -----------------------------------------------------------------

    /// Bounded, read-only supplier search for the purchase page.
    ///
    /// The query is split on whitespace; every token must appear (as a
    /// case-insensitive literal substring) in at least one current party field.
    /// `%` and `_` are ordinary characters. Duplicate identities are preserved
    /// and no balances or prices are supplied.
    pub fn search_purchase_parties(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<CatalogPartyMatch>, StorageError> {
        let tokens = catalog_tokens(query);
        let limit = limit.min(MAX_SEARCH_LIMIT);
        if tokens.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let (conditions, patterns) = catalog_conditions(
            &tokens,
            &[
                "name",
                "COALESCE(phone, '')",
                "COALESCE(address, '')",
                "COALESCE(gstin, '')",
                "COALESCE(email, '')",
            ],
        );
        let sql = format!(
            "SELECT id, name, COALESCE(phone, ''), COALESCE(address, ''),
                    COALESCE(gstin, ''), COALESCE(email, '')
             FROM parties
             WHERE {}
             ORDER BY name COLLATE NOCASE, id
             LIMIT {}",
            conditions.join(" AND "),
            limit,
        );
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(patterns.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        let mut matches = Vec::new();
        for row in rows {
            let (id, name, phone, address, gstin, email) = row?;
            matches.push(CatalogPartyMatch {
                party_id: parse_uuid_column(&id)?,
                name,
                phone,
                address,
                gstin,
                email,
            });
        }
        Ok(matches)
    }

    /// Bounded, read-only item search for the purchase page.
    ///
    /// Tokens are ANDed across the current item name, barcode, HSN code and
    /// group name. `%` and `_` are ordinary characters, duplicate identities stay
    /// distinct, and no master row is created or updated. The item's stored
    /// MRP/selling-price defaults come back read-only so selecting a
    /// suggestion can prefill the editor; blank means nothing is stored.
    pub fn search_purchase_items(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<CatalogItemMatch>, StorageError> {
        let tokens = catalog_tokens(query);
        let result_limit = limit.min(MAX_SEARCH_LIMIT);
        if tokens.is_empty() || result_limit == 0 {
            return Ok(Vec::new());
        }
        let (conditions, patterns) = catalog_conditions(
            &tokens,
            &[
                "i.name",
                "COALESCE(i.barcode, '')",
                "COALESCE(i.hsn_code, '')",
                "COALESCE(g.name, '')",
            ],
        );
        let sql = format!(
            "SELECT i.id, i.name, COALESCE(i.barcode, ''), COALESCE(i.hsn_code, ''),
                    COALESCE(g.name, ''), COALESCE(i.default_mrp, ''),
                    COALESCE(i.default_selling_price, '')
             FROM items AS i
             LEFT JOIN item_groups AS g ON g.id = i.item_group_id
             WHERE {}
             ORDER BY i.name COLLATE NOCASE, i.id",
            conditions.join(" AND "),
        );
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(patterns.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?;
        let mut matches = Vec::new();
        for row in rows {
            let (id, name, barcode, hsn_code, group_name, default_mrp, default_selling_price) =
                row?;
            let candidate = CatalogItemMatch {
                item_id: parse_uuid_column(&id)?,
                name,
                barcode,
                hsn_code,
                group_name,
                default_mrp,
                default_selling_price,
            };
            if item_matches_catalog_query(&candidate, &tokens) {
                matches.push(candidate);
                if matches.len() == result_limit {
                    break;
                }
            }
        }
        Ok(matches)
    }

    // -----------------------------------------------------------------
    // Explicit Add-item command (v3)
    // -----------------------------------------------------------------

    /// Explicit **Add item** command. Idempotent on `command_id`; a repeated
    /// command with the same request returns the original receipt without a
    /// second effect, and a reused command with a different request is rejected.
    ///
    /// A supplied barcode (typed/scanned/manual, any format) that exactly matches
    /// an existing item links to that item instead of creating a duplicate. With
    /// no supplied barcode, the next local sequential `J` + six-digit code is
    /// chosen from this database's `items` table, starting at `J100000` and
    /// stopping with `BarcodeSpaceExhausted` after `J999999`.
    ///
    /// Allocation is local-only. There is no server/network/device coordination
    /// and no cross-device duplicate detection; the owner accepted responsibility
    /// for duplicate codes across devices. `items.barcode UNIQUE` still prevents
    /// duplicates inside this database.
    ///
    /// Item, group, audit event and command receipt are written in one immediate
    /// transaction. No rate/MRP/selling default is touched here.
    pub fn create_purchase_item_on_add(
        &mut self,
        request: CreatePurchaseItemOnAdd,
    ) -> Result<CreatedPurchaseItem, StorageError> {
        if request.command_id.is_nil() {
            return Err(StorageError::InvalidInput("command id is required"));
        }
        if request.device_id.is_nil() {
            return Err(StorageError::InvalidInput("device id is required"));
        }
        let name = request.name.trim().to_owned();
        if name.is_empty() {
            return Err(StorageError::InvalidInput("item name is required"));
        }
        let canonical = serde_json::to_string(&request)?;

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        commercial::guard_legacy_command_id(&transaction, request.command_id)?;

        // 1. Replay a previously accepted Add command with the identical request.
        let existing: Option<(String, String)> = transaction
            .query_row(
                "SELECT request_canonical, receipt_json
                 FROM purchase_item_commands WHERE command_id = ?1",
                [request.command_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((stored_request, stored_receipt)) = existing {
            if stored_request != canonical {
                return Err(StorageError::CommandReused {
                    command_id: request.command_id,
                });
            }
            let receipt: CreatedPurchaseItem =
                serde_json::from_str(&stored_receipt).map_err(|_| {
                    StorageError::CorruptDocument("stored item command receipt is not valid JSON")
                })?;
            return Ok(receipt);
        }

        // 2. Attribute the command to a real registered device; the actor user is
        //    honestly absent, never fabricated.
        ensure_device_exists(&transaction, request.device_id)?;
        let actor = AuditActor {
            user_id: None,
            device_id: Some(request.device_id),
        };
        let group_name = clean_optional(request.group_name.clone());
        let supplied_barcode = clean_optional(request.barcode.clone());
        let hsn_code = clean_optional(request.hsn_code.clone());
        let now = now_ms();

        let created = match supplied_barcode {
            Some(barcode) => {
                let linked: Option<String> = transaction
                    .query_row(
                        "SELECT id FROM items WHERE barcode = ?1",
                        [barcode.as_str()],
                        |row| row.get(0),
                    )
                    .optional()?;
                match linked {
                    Some(linked_id) => {
                        let item_id = parse_uuid_column(&linked_id)?;
                        let (stored_name, stored_hsn, stored_group, stored_barcode) =
                            item_add_display(&transaction, item_id)?;
                        CreatedPurchaseItem {
                            item_id,
                            name: stored_name,
                            group_name: stored_group,
                            barcode: stored_barcode,
                            hsn_code: stored_hsn,
                            identity_resolution: IdentityResolution::ExactBarcode,
                            created: false,
                            warnings: Vec::new(),
                        }
                    }
                    None => create_new_item_master(
                        &transaction,
                        &name,
                        group_name.as_deref(),
                        Some(barcode),
                        hsn_code,
                        now,
                        actor,
                    )?,
                }
            }
            None => {
                let number = next_local_barcode_number(&transaction)?;
                let generated =
                    generated_barcode(number).ok_or(StorageError::BarcodeSpaceExhausted)?;
                create_new_item_master(
                    &transaction,
                    &name,
                    group_name.as_deref(),
                    Some(generated),
                    hsn_code,
                    now,
                    actor,
                )?
            }
        };

        let receipt_json = serde_json::to_string(&created)?;
        transaction.execute(
            "INSERT INTO purchase_item_commands
                (command_id, request_canonical, item_id, receipt_json, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                request.command_id.to_string(),
                canonical,
                created.item_id.to_string(),
                receipt_json,
                now,
            ],
        )?;
        transaction.commit()?;
        Ok(created)
    }

    fn load_changes(
        &self,
        document_id: Uuid,
        revision: i64,
    ) -> Result<Vec<DocumentChange>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT scope, line_id, field, before_value, after_value
             FROM purchase_document_changes
             WHERE document_id = ?1 AND revision = ?2
             ORDER BY change_id ASC",
        )?;
        let rows = statement.query_map(params![document_id.to_string(), revision], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })?;
        let mut changes = Vec::new();
        for row in rows {
            let (scope, line_id, field, before, after) = row?;
            let scope = ChangeScope::from_key(&scope).ok_or(StorageError::CorruptDocument(
                "stored change scope is unknown",
            ))?;
            changes.push(DocumentChange {
                scope,
                line_id: parse_optional_uuid(line_id)?,
                field,
                before,
                after,
            });
        }
        Ok(changes)
    }
    /// Rename an item master in place, keeping its id, barcode, group and recorded
    /// history. Historical purchase lines keep their stored name snapshots; only
    /// the catalog row and future suggestions show the new name. Fails when the
    /// item does not exist or another catalog item already uses the new name.
    ///
    /// Placed inside the [`LocalStore`] impl: this is a plain command, not part of
    /// the completion transaction.
    pub fn rename_purchase_item(
        &mut self,
        item_id: Uuid,
        new_name: &str,
        actor: AuditActor,
    ) -> Result<(), StorageError> {
        let name = new_name.trim();
        if name.is_empty() {
            return Err(StorageError::InvalidInput("item name cannot be empty"));
        }
        let now = now_ms();
        let transaction = self.connection.transaction()?;
        let revision: i64 = transaction
            .query_row(
                "SELECT revision FROM items WHERE id = ?1",
                [item_id.to_string()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StorageError::ItemNotFound)?;
        let name_conflict: Option<String> = transaction
            .query_row(
                "SELECT id FROM items WHERE name = ?1 COLLATE NOCASE AND id <> ?2 LIMIT 1",
                params![name, item_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if name_conflict.is_some() {
            return Err(StorageError::InvalidInput(
                "another catalog item already uses this name",
            ));
        }
        transaction.execute(
            "UPDATE items SET name = ?2, revision = revision + 1, updated_at_ms = ?3,
            updated_by_user_id = ?4
         WHERE id = ?1",
            params![
                item_id.to_string(),
                name,
                now,
                actor.user_id.map(|value| value.to_string()),
            ],
        )?;
        record_event(
            &transaction,
            "item",
            item_id,
            "renamed",
            revision + 1,
            &format!("item renamed to {name} (was revision {revision})"),
            now,
            actor,
        )?;
        transaction.commit()?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------------

/// Resolve the effective schema version from the `user_version` stamp and the
/// actual table set. Shared by the in-transaction migration path and the
/// pre-migration backup probe so both always agree.
fn resolve_schema_version(stamped_version: i64, tables: &[String]) -> Result<i64, StorageError> {
    // Resolve the effective version. An unstamped database (user_version = 0)
    // that already carries an exact known table fingerprint is treated as that
    // version and migrated forward, so legacy databases created without a
    // user_version stamp are not locked out.
    if stamped_version == 0 {
        if tables.is_empty() {
            return Ok(0);
        } else if tables.len() == V7_TABLES.len() + V8_ADDED_TABLES.len()
            && contains_schema(tables, &V7_TABLES)
            && contains_schema(tables, V8_ADDED_TABLES)
        {
            return Ok(8);
        } else if is_schema(tables, &V1_TABLES) {
            return Ok(1);
        } else if is_schema(tables, &V2_TABLES) {
            return Ok(2);
        } else if is_schema(tables, &V3_TABLES) {
            return Ok(3);
        } else if is_schema(tables, &V4_TABLES) {
            return Ok(4);
        } else if is_schema(tables, &V5_TABLES) {
            return Ok(5);
        } else if is_schema(tables, &V6_TABLES) {
            // Version 7 adds only columns/indexes, so an unstamped file with
            // this table fingerprint is treated as v6 and the v7 step (guarded
            // by a column-existence check) brings it forward safely.
            return Ok(6);
        } else if is_schema(tables, &V7_TABLES) {
            return Ok(7);
        } else {
            return Err(StorageError::ForeignDatabase);
        }
    }
    // A stamped version is trusted for forward migration, but it must still
    // contain all core tables for that version. Additional legacy tables are
    // tolerated: an earlier build created barcode-reservation tables that a
    // later build no longer uses. Requiring an exact table set would reject
    // the application's own older databases and could tempt a destructive
    // reset. Unknown unstamped layouts remain foreign and are never written.
    let has_core = match stamped_version {
        1 => contains_schema(tables, &V1_TABLES),
        2 => contains_schema(tables, &V2_TABLES),
        3 => contains_schema(tables, &V3_TABLES),
        4 => contains_schema(tables, &V4_TABLES),
        5 => contains_schema(tables, &V5_TABLES),
        6 => contains_schema(tables, &V6_TABLES),
        7 => contains_schema(tables, &V7_TABLES),
        8 => contains_schema(tables, &V7_TABLES) && contains_schema(tables, V8_ADDED_TABLES),
        _ => false,
    };
    if !has_core {
        return Err(StorageError::ForeignDatabase);
    }
    Ok(stamped_version)
}

/// Snapshot an existing, older-schema database before migrating it in place.
///
/// The active database file keeps its static name; the pre-migration copy is
/// named with the release version performing the upgrade (for example
/// `inventory.backup-v1.0.2.sqlite3`), so every schema migration has an
/// exact pre-migration snapshot and no schema change can ever lose data. When
/// the snapshot cannot be written, opening is refused: an un-backup-able
/// migration must not run.
fn backup_database_before_migration(
    path: &Path,
    connection: &Connection,
) -> Result<(), StorageError> {
    let stamped_version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let tables = user_tables(connection)?;
    let version = match resolve_schema_version(stamped_version, &tables) {
        Ok(version) => version,
        // A foreign layout or a newer stamp is rejected by `migrate` without
        // any mutation; no snapshot is needed or taken here.
        Err(_) => return Ok(()),
    };
    if version == 0 || version >= SCHEMA_VERSION {
        // A fresh file needs no snapshot and an already-current file needs no
        // migration, so no copy is taken.
        return Ok(());
    }

    let app_version = env!("CARGO_PKG_VERSION");
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("inventory");
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("sqlite3");
    let backup_base = path.with_file_name(format!("{stem}.backup-v{app_version}.{extension}"));
    let mut backup_path = backup_base.clone();
    let mut copy_index = 0u32;
    while backup_path.exists() {
        // Never overwrite an earlier snapshot: repeated migrations of the same
        // file (or retried launches) each keep their own copy.
        copy_index += 1;
        backup_path = path.with_file_name(format!(
            "{stem}.backup-v{app_version}.{copy_index}.{extension}"
        ));
    }

    let backup_target = backup_path.to_string_lossy().replace('\'', "''");
    // `VACUUM INTO` writes a consistent, compacted snapshot of the committed
    // content (including what is currently in the WAL) without modifying the
    // source database.
    connection.execute(&format!("VACUUM INTO '{backup_target}'"), [])?;
    crate::logging::info(format!(
        "pre-migration backup written: schema {version} -> {SCHEMA_VERSION}, snapshot at {}",
        backup_path.display()
    ));
    Ok(())
}

fn migrate(connection: &mut Connection) -> Result<(), StorageError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let stamped_version: i64 =
        transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;

    if stamped_version > SCHEMA_VERSION {
        return Err(StorageError::FutureSchema(stamped_version));
    }

    let tables = user_tables(&transaction)?;

    let version = resolve_schema_version(stamped_version, &tables)?;

    if version < SCHEMA_VERSION {
        crate::logging::info(format!(
            "schema migration {version} -> {SCHEMA_VERSION} (legacy tables are retained)"
        ));
    }
    if version < 1 {
        transaction.execute_batch(INITIAL_SCHEMA)?;
    }
    if version < 2 {
        transaction.execute_batch(V2_SCHEMA)?;
    }
    if version < 3 {
        transaction.execute_batch(V3_SCHEMA)?;
    }
    if version < 4 {
        transaction.execute_batch(V4_SCHEMA)?;
    }
    if version < 5 {
        transaction.execute_batch(V5_SCHEMA)?;
    }
    if version < 6 {
        transaction.execute_batch(V6_SCHEMA)?;
    }
    if version < 7 {
        // Version 7 is column-additive. Guard on the column so an unstamped
        // file that already carries the v7 columns (indistinguishable from v6
        // by table fingerprint alone) is not altered twice.
        let has_fiscal_year: bool = transaction.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('sale_documents')
             WHERE name = 'fiscal_year_start'",
            [],
            |row| Ok(row.get::<_, i64>(0)? > 0),
        )?;
        if !has_fiscal_year {
            transaction.execute_batch(V7_SCHEMA)?;
        }
        // Backfill existing rows from the stored bill-date text so completed
        // sales are period-filterable immediately after the upgrade. Blank or
        // unparseable dates stay NULL and remain visible without a period
        // filter.
        backfill_sale_periods(&transaction)?;
    }
    if version < 8 {
        transaction.execute_batch(V8_SCHEMA)?;
    }
    transaction.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;

    transaction.commit()?;
    Ok(())
}

/// Populate `sale_documents.fiscal_year_start`/`fiscal_quarter` from the stored
/// bill-date text during the v7 migration.
///
/// Derivation goes through the same day-first parser the entry fields use, so
/// canonical `dd/mm/yyyy` and legacy ISO `yyyy-mm-dd` both work. Rows whose
/// bill date is blank or unrecognised keep NULL columns; they remain visible in
/// history whenever no fiscal period filter is applied. The update runs inside
/// the migration transaction, so a failed upgrade leaves the old database
/// unchanged.
fn backfill_sale_periods(connection: &Connection) -> Result<(), StorageError> {
    let updates = {
        let mut statement = connection.prepare(
            "SELECT id, bill_date FROM sale_documents
             WHERE fiscal_year_start IS NULL OR fiscal_quarter IS NULL",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut updates = Vec::new();
        for row in rows {
            let (id, bill_date) = row?;
            if let Ok(date) = purchase_date::parse_day_first(&bill_date) {
                let period = crate::sale_number::fiscal_period(date);
                updates.push((id, period));
            }
        }
        updates
    };
    for (id, period) in updates {
        connection.execute(
            "UPDATE sale_documents
             SET fiscal_year_start = ?2, fiscal_quarter = ?3
             WHERE id = ?1",
            params![id, i64::from(period.start_year), i64::from(period.quarter)],
        )?;
    }
    Ok(())
}

fn user_tables(connection: &Connection) -> Result<Vec<String>, StorageError> {
    let mut statement = connection.prepare(
        "SELECT name FROM sqlite_master
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
         ORDER BY name",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut tables = Vec::new();
    for row in rows {
        tables.push(row?);
    }
    Ok(tables)
}

fn is_schema(tables: &[String], expected: &[&str]) -> bool {
    tables.len() == expected.len()
        && tables
            .iter()
            .zip(expected.iter())
            .all(|(actual, wanted)| actual == wanted)
}

/// Every core table exists. Used only for databases carrying our version stamp;
/// obsolete tables from earlier builds are allowed to remain.
fn contains_schema(tables: &[String], expected: &[&str]) -> bool {
    expected
        .iter()
        .all(|wanted| tables.iter().any(|actual| actual == wanted))
}

// ---------------------------------------------------------------------------
// Save helpers
// ---------------------------------------------------------------------------

fn ensure_party_exists(connection: &Connection, party_id: Uuid) -> Result<(), StorageError> {
    let exists: Option<i64> = connection
        .query_row(
            "SELECT 1 FROM parties WHERE id = ?1",
            [party_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(StorageError::UnknownLinkedIdentity {
            kind: "party",
            id: party_id,
        });
    }
    Ok(())
}

fn ensure_item_exists(connection: &Connection, item_id: Uuid) -> Result<(), StorageError> {
    let exists: Option<i64> = connection
        .query_row(
            "SELECT 1 FROM items WHERE id = ?1",
            [item_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(StorageError::UnknownLinkedIdentity {
            kind: "item",
            id: item_id,
        });
    }
    Ok(())
}

fn resolve_attribution(
    connection: &Connection,
    attribution: &PurchaseAttribution,
) -> Result<AttributionSnapshot, StorageError> {
    let user_display_name = match attribution.user_id {
        None => None,
        Some(id) => Some(
            connection
                .query_row(
                    "SELECT display_name FROM app_users WHERE id = ?1",
                    [id.to_string()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or(StorageError::UnknownLinkedIdentity { kind: "actor", id })?,
        ),
    };
    let device_display_name = match attribution.device_id {
        None => None,
        Some(id) => Some(
            connection
                .query_row(
                    "SELECT display_name FROM devices WHERE id = ?1",
                    [id.to_string()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or(StorageError::UnknownLinkedIdentity { kind: "device", id })?,
        ),
    };
    let client_ip = attribution
        .client_ip
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Ok(AttributionSnapshot {
        user_id: attribution.user_id,
        user_display_name,
        device_id: attribution.device_id,
        device_display_name,
        client_ip,
    })
}

fn load_capture(
    connection: &Connection,
    document_id: Uuid,
    revision: i64,
) -> Result<PurchaseCapture, StorageError> {
    let capture_json: Option<String> = connection
        .query_row(
            "SELECT capture_json FROM purchase_document_revisions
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

fn insert_change(
    connection: &Connection,
    document_id: Uuid,
    revision: i64,
    change: &DocumentChange,
) -> Result<(), StorageError> {
    connection.execute(
        "INSERT INTO purchase_document_changes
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

/// Advisory duplicate supplier-invoice warnings.
///
/// The business rule warns on an invoice number reused across **any** saved
/// bill, so this intentionally counts both v2 typed documents and legacy v1
/// `purchase_bills` rows. That is deliberately broader than
/// `search_purchase_documents`, which stays v2-only.
///
/// Both the stored value and the query are trimmed before comparison, while the
/// raw capture keeps its original text untouched.
fn duplicate_warnings(
    connection: &Connection,
    document_id: Uuid,
    invoice: &str,
) -> Result<Vec<String>, StorageError> {
    let invoice = invoice.trim();
    if invoice.is_empty() {
        return Ok(Vec::new());
    }
    let typed: i64 = connection.query_row(
        "SELECT COUNT(*) FROM purchase_documents
         WHERE id <> ?1 AND trim(supplier_invoice_number) <> ''
           AND trim(supplier_invoice_number) = ?2 COLLATE NOCASE",
        params![document_id.to_string(), invoice],
        |row| row.get(0),
    )?;
    let legacy: i64 = connection.query_row(
        "SELECT COUNT(*) FROM purchase_bills
         WHERE supplier_invoice_number IS NOT NULL
           AND trim(supplier_invoice_number) <> ''
           AND trim(supplier_invoice_number) = ?1 COLLATE NOCASE",
        [invoice],
        |row| row.get(0),
    )?;
    let total = typed + legacy;
    if total == 0 {
        return Ok(Vec::new());
    }
    Ok(vec![format!(
        "{total} other saved purchase(s) already use supplier invoice {invoice:?}; duplicates are allowed but may need review"
    )])
}

fn parse_optional_uuid(value: Option<String>) -> Result<Option<Uuid>, StorageError> {
    match value {
        None => Ok(None),
        Some(text) => Uuid::parse_str(&text)
            .map(Some)
            .map_err(|_| StorageError::CorruptDocument("stored id is not a UUID")),
    }
}

/// Rebuild one stored revision from raw columns. Shared by the single-revision
/// read and the current-document read so both decode identically.
#[allow(clippy::too_many_arguments)]
fn revision_from_parts(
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
) -> Result<SavedPurchaseDocument, StorageError> {
    let capture: PurchaseCapture = serde_json::from_str(&capture_json)
        .map_err(|_| StorageError::CorruptDocument("capture is not valid JSON"))?;
    let calculation: Option<CalculationSnapshot> = match &snapshot_json {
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
    Ok(SavedPurchaseDocument {
        capture,
        calculation,
        issues,
        revision,
        parent_revision,
        attribution,
        saved_at_ms,
    })
}

fn escape_like(fragment: &str) -> String {
    let mut escaped = String::with_capacity(fragment.len());
    for character in fragment.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '%' => escaped.push_str("\\%"),
            '_' => escaped.push_str("\\_"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Sortable `yyyymmdd` key for a day-first date; `None` when the text is blank
/// or not a real calendar date.
fn bill_date_key(raw: &str) -> Option<String> {
    purchase_date::parse_day_first(raw)
        .ok()
        .map(|date| format!("{:04}{:02}{:02}", date.year, date.month, date.day))
}

// ---------------------------------------------------------------------------
// Catalog search and Add-item helpers
// ---------------------------------------------------------------------------

fn catalog_tokens(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|token| token.to_lowercase())
        .collect()
}

/// Build one ANDed `(field LIKE ? ESCAPE '\' OR ...)` group per token, plus the
/// matching bind patterns in iteration order. `%` and `_` in a token are escaped
/// so they are matched literally rather than as wildcards.
fn catalog_conditions(tokens: &[String], fields: &[&str]) -> (Vec<String>, Vec<String>) {
    let mut conditions = Vec::with_capacity(tokens.len());
    let mut patterns = Vec::with_capacity(tokens.len() * fields.len());
    for token in tokens {
        let pattern = format!("%{}%", escape_like(token));
        let clauses: Vec<String> = fields
            .iter()
            .map(|field| format!("{field} LIKE ? ESCAPE '\\'"))
            .collect();
        conditions.push(format!("({})", clauses.join(" OR ")));
        for _ in fields {
            patterns.push(pattern.clone());
        }
    }
    (conditions, patterns)
}

/// A multi-word autocomplete query matches distinct word prefixes. Without
/// this second-stage check, `MTG M` incorrectly finds `MTG ENGLISH OLYMPIAD`
/// because both SQL substring clauses reuse the `M` inside `MTG`. Single-word
/// search retains the existing substring behavior; multi-word name/group terms
/// each consume a separate word, while barcode and HSN remain searchable.
fn item_matches_catalog_query(item: &CatalogItemMatch, query: &[String]) -> bool {
    catalog_item_query_matches(
        &query.join(" "),
        &[&item.name, &item.barcode, &item.hsn_code, &item.group_name],
    )
}

/// Shared item autocomplete matcher used by storage and both entry pages.
/// One term remains a case-insensitive substring search. For multiple terms,
/// each term must prefix a distinct name/group word. Barcode/HSN are whole
/// code terms, eligible only when the term contains a digit or punctuation,
/// or equals the complete code. Thus a partial brand letter cannot consume a
/// second copy of the name through its barcode. Terms are processed
/// longest-first; prefix match sets are nested or
/// disjoint, so this greedy assignment is complete and cannot backtrack.
pub fn catalog_item_query_matches(query: &str, fields: &[&str; 4]) -> bool {
    let tokens: Vec<String> = catalog_tokens(query);
    if tokens.is_empty() {
        return false;
    }
    if tokens.len() == 1 {
        return fields
            .iter()
            .any(|field| field.to_lowercase().contains(&tokens[0]));
    }

    let mut words: Vec<String> = [fields[0], fields[3]]
        .into_iter()
        .flat_map(|field| {
            field
                .split(|character: char| !character.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .map(str::to_lowercase)
        })
        .collect();
    let mut codes: Vec<String> = [fields[1], fields[2]]
        .into_iter()
        .filter(|code| !code.trim().is_empty())
        .map(|code| code.trim().to_lowercase())
        .collect();
    let mut terms = tokens;
    terms.sort_by_key(|term| std::cmp::Reverse(term.chars().count()));
    for term in terms {
        if let Some(index) = words.iter().position(|word| word.starts_with(&term)) {
            words.swap_remove(index);
        } else if let Some(index) = codes.iter().position(|code| {
            code == &term || (term.chars().any(|c| !c.is_alphabetic()) && code.starts_with(&term))
        }) {
            codes.swap_remove(index);
        } else {
            return false;
        }
    }
    true
}

fn parse_uuid_column(value: &str) -> Result<Uuid, StorageError> {
    Uuid::parse_str(value).map_err(|_| StorageError::CorruptDocument("stored id is not a UUID"))
}

fn ensure_device_exists(connection: &Connection, device_id: Uuid) -> Result<(), StorageError> {
    let exists: Option<i64> = connection
        .query_row(
            "SELECT 1 FROM devices WHERE id = ?1",
            [device_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(StorageError::UnknownLinkedIdentity {
            kind: "device",
            id: device_id,
        });
    }
    Ok(())
}

/// Live name/HSN/group/barcode of an existing item, used when a supplied
/// barcode links to it instead of creating a duplicate.
fn item_add_display(
    connection: &Connection,
    item_id: Uuid,
) -> Result<(String, Option<String>, String, Option<String>), StorageError> {
    connection
        .query_row(
            "SELECT i.name, i.hsn_code, COALESCE(g.name, ''), i.barcode
             FROM items AS i
             LEFT JOIN item_groups AS g ON g.id = i.item_group_id
             WHERE i.id = ?1",
            [item_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .ok_or(StorageError::ItemNotFound)
}

fn duplicate_name_warning(
    connection: &Connection,
    name: &str,
) -> Result<Option<String>, StorageError> {
    let count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM items WHERE trim(name) = ?1 COLLATE NOCASE",
        [name],
        |row| row.get(0),
    )?;
    if count == 0 {
        return Ok(None);
    }
    Ok(Some(format!(
        "{count} existing item(s) already use the name {name:?}; same names are allowed but confirm this is a different product"
    )))
}

/// Next local sequential reserved number, computed only from this database's
/// `items` table. No server, block or cross-device coordination: the owner
/// accepted responsibility for duplicate codes across devices.
///
/// Valid local codes are `J` + exactly six digits in `J100000..=J999999`
/// (case-insensitive prefix because the column is NOCASE). The first unused code
/// is `J100000`; otherwise it is the highest local code plus one. The caller
/// inserts the item in the same immediate transaction, so the chosen number
/// cannot race another writer on this connection.
fn next_local_barcode_number(connection: &Connection) -> Result<i64, StorageError> {
    let highest: Option<i64> = connection.query_row(
        "SELECT MAX(CAST(substr(barcode, 2) AS INTEGER))
         FROM items
         WHERE length(barcode) = 7
           AND barcode LIKE 'J%'
           AND substr(barcode, 2) GLOB '[0-9][0-9][0-9][0-9][0-9][0-9]'
           AND CAST(substr(barcode, 2) AS INTEGER) BETWEEN ?1 AND ?2",
        params![BARCODE_NUMBER_MIN, BARCODE_NUMBER_MAX],
        |row| row.get(0),
    )?;
    let next = highest.map_or(BARCODE_NUMBER_MIN, |value| value + 1);
    if next > BARCODE_NUMBER_MAX {
        return Err(StorageError::BarcodeSpaceExhausted);
    }
    Ok(next)
}

fn create_new_item_master(
    transaction: &Transaction<'_>,
    name: &str,
    group_name: Option<&str>,
    barcode: Option<String>,
    hsn_code: Option<String>,
    now: i64,
    actor: AuditActor,
) -> Result<CreatedPurchaseItem, StorageError> {
    let mut warnings = Vec::new();
    if let Some(warning) = duplicate_name_warning(transaction, name)? {
        warnings.push(warning);
    }
    let group_id = ensure_group(transaction, group_name, now, actor)?;
    let resolved_group = match group_id {
        Some(id) => transaction.query_row(
            "SELECT name FROM item_groups WHERE id = ?1",
            [id.to_string()],
            |row| row.get::<_, String>(0),
        )?,
        None => String::new(),
    };
    let item_id = Uuid::new_v4();
    transaction.execute(
        "INSERT INTO items
            (id, name, item_group_id, barcode, hsn_code,
             created_at_ms, updated_at_ms, created_by_user_id, updated_by_user_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, NULL, NULL)",
        params![
            item_id.to_string(),
            name,
            group_id.map(|id| id.to_string()),
            barcode.as_deref(),
            hsn_code.as_deref(),
            now,
        ],
    )?;
    record_event(
        transaction,
        "item",
        item_id,
        "created_on_add",
        1,
        "item master created by explicit Add",
        now,
        actor,
    )?;
    Ok(CreatedPurchaseItem {
        item_id,
        name: name.to_owned(),
        group_name: resolved_group,
        barcode,
        hsn_code,
        identity_resolution: IdentityResolution::CreatedOnAdd,
        created: true,
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Legacy v1 helpers
// ---------------------------------------------------------------------------

fn ensure_group(
    transaction: &Transaction<'_>,
    name: Option<&str>,
    now: i64,
    actor: AuditActor,
) -> Result<Option<Uuid>, StorageError> {
    let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
        return Ok(None);
    };

    let existing = transaction
        .query_row(
            "SELECT id FROM item_groups WHERE name = ?1 COLLATE NOCASE",
            [name],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Uuid::parse_str(&id).map(Some).map_err(|error| {
            StorageError::Sqlite(rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
        });
    }

    let id = Uuid::new_v4();
    transaction.execute(
        "INSERT INTO item_groups
            (id, name, is_builtin, created_at_ms, created_by_user_id)
         VALUES (?1, ?2, 0, ?3, ?4)",
        params![
            id.to_string(),
            name,
            now,
            actor.user_id.map(|value| value.to_string()),
        ],
    )?;
    record_event(
        transaction,
        "item_group",
        id,
        "created",
        1,
        "custom item group created",
        now,
        actor,
    )?;
    Ok(Some(id))
}

fn record_event(
    transaction: &Transaction<'_>,
    entity_type: &str,
    entity_id: Uuid,
    event_type: &str,
    revision: i64,
    details: &str,
    occurred_at_ms: i64,
    actor: AuditActor,
) -> Result<(), StorageError> {
    let event_id = Uuid::new_v4();
    transaction.execute(
        "INSERT INTO audit_events
            (id, entity_type, entity_id, event_type, revision, details,
             occurred_at_ms, actor_user_id, device_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            event_id.to_string(),
            entity_type,
            entity_id.to_string(),
            event_type,
            revision,
            details,
            occurred_at_ms,
            actor.user_id.map(|value| value.to_string()),
            actor.device_id.map(|value| value.to_string()),
        ],
    )?;
    transaction.execute(
        "INSERT INTO sync_outbox (id, audit_event_id, created_at_ms)
         VALUES (?1, ?2, ?3)",
        params![
            Uuid::new_v4().to_string(),
            event_id.to_string(),
            occurred_at_ms
        ],
    )?;
    Ok(())
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

fn restrict_inventory_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AuditActor, CreatePurchaseItemOnAdd, INITIAL_SCHEMA, ItemSelection, LocalStore, NewItem,
        SCHEMA_VERSION, StorageError, V2_SCHEMA, V3_SCHEMA, V4_SCHEMA, V5_SCHEMA, V6_SCHEMA,
    };
    use crate::purchase_document::{
        PurchaseAttribution, SavePurchaseCapture, capture_from_ui_snapshot,
    };
    use rusqlite::params;
    use serde_json::json;
    use std::path::Path;
    use uuid::Uuid;

    #[test]
    fn migrates_database_and_persists_draft_line_without_stock_posting() {
        let mut store = LocalStore::in_memory().expect("database should initialize");
        let party_id = store
            .create_party("North Books", None, None, None, None, AuditActor::default())
            .expect("party should save");
        let bill_id = store
            .create_draft_bill(
                Some(party_id),
                None,
                Some("AB-1234"),
                Some("2026-12-05"),
                AuditActor::default(),
            )
            .expect("draft should save");

        let line_id = store
            .add_draft_line(
                bill_id,
                ItemSelection::New(NewItem {
                    name: "Class 8 Mathematics".to_owned(),
                    group_name: Some("Books".to_owned()),
                    barcode: Some("890000000001".to_owned()),
                    hsn_code: None,
                }),
                "5",
                Some(5),
                AuditActor::default(),
            )
            .expect("draft line should save");

        let status: String = store
            .connection
            .query_row(
                "SELECT status FROM purchase_bills WHERE id = ?1",
                [bill_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let line_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM purchase_lines WHERE id = ?1",
                [line_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let event_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE entity_id = ?1",
                [bill_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(status, "draft");
        assert_eq!(line_count, 1);
        assert_eq!(event_count, 2);
    }

    #[test]
    fn adding_line_is_atomic_when_new_barcode_conflicts() {
        let mut store = LocalStore::in_memory().unwrap();
        let bill_id = store
            .create_draft_bill(None, None, None, None, AuditActor::default())
            .unwrap();
        store
            .add_draft_line(
                bill_id,
                ItemSelection::New(NewItem {
                    name: "First item".into(),
                    group_name: None,
                    barcode: Some("DUPLICATE".into()),
                    hsn_code: None,
                }),
                "1",
                None,
                AuditActor::default(),
            )
            .unwrap();

        let result = store.add_draft_line(
            bill_id,
            ItemSelection::New(NewItem {
                name: "Rejected item".into(),
                group_name: Some("Temporary group".into()),
                barcode: Some("duplicate".into()),
                hsn_code: None,
            }),
            "1",
            None,
            AuditActor::default(),
        );

        assert!(matches!(result, Err(StorageError::Sqlite(_))));
        let item_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM items WHERE name = 'Rejected item'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let group_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM item_groups WHERE name = 'Temporary group'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let line_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM purchase_lines WHERE purchase_bill_id = ?1",
                [bill_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(item_count, 0);
        assert_eq!(group_count, 0);
        assert_eq!(line_count, 1);
    }

    #[test]
    fn invoice_search_returns_vendor_for_duplicate_numbers() {
        let mut store = LocalStore::in_memory().unwrap();
        let first_party = store
            .create_party("North Books", None, None, None, None, AuditActor::default())
            .unwrap();
        let second_party = store
            .create_party("South Books", None, None, None, None, AuditActor::default())
            .unwrap();
        store
            .create_draft_bill(
                Some(first_party),
                None,
                Some("INV-1234"),
                None,
                AuditActor::default(),
            )
            .unwrap();
        store
            .create_draft_bill(
                Some(second_party),
                None,
                Some("inv-1234"),
                None,
                AuditActor::default(),
            )
            .unwrap();

        let results = store.search_bills_by_invoice("1234").unwrap();

        assert_eq!(results.len(), 2);
        assert!(
            results
                .iter()
                .any(|result| result.supplier_name.as_deref() == Some("North Books"))
        );
        assert!(
            results
                .iter()
                .any(|result| result.supplier_name.as_deref() == Some("South Books"))
        );
    }

    #[test]
    fn typed_purchase_search_matches_captured_and_current_name_and_phone_literally() {
        let mut store = LocalStore::in_memory().unwrap();
        let party = store
            .create_party(
                "Current supplier",
                None,
                None,
                None,
                None,
                AuditActor::default(),
            )
            .unwrap();
        let id = Uuid::new_v4();
        let mut request = sample_request(id, 0);
        request.capture.supplier.party_id = Some(party);
        request.capture.supplier.name = "Original supplier".into();
        request.capture.supplier.contact = "9876543210".into();
        store.save_purchase_capture(request).unwrap();
        store
            .connection
            .execute(
                "UPDATE parties SET phone = ?1 WHERE id = ?2",
                params!["9123456789", party.to_string()],
            )
            .unwrap();
        let before = store.connection.total_changes();
        for query in [
            "original supplier",
            "current supplier",
            "9876543210",
            "9123456789",
        ] {
            let rows = store.search_purchase_documents(query, 10).unwrap();
            assert_eq!(rows.len(), 1, "query {query}");
            assert_eq!(rows[0].document_id, id);
        }
        assert!(
            store
                .search_purchase_documents("987%", 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.connection.total_changes(), before);
    }

    #[test]
    fn party_requires_only_a_name() {
        let mut store = LocalStore::in_memory().unwrap();
        let party_id = store
            .create_party("Vendor", None, None, None, None, AuditActor::default())
            .unwrap();
        let name: String = store
            .connection
            .query_row(
                "SELECT name FROM parties WHERE id = ?1",
                params![party_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(name, "Vendor");
    }

    fn sample_request(document_id: Uuid, expected_revision: i64) -> SavePurchaseCapture {
        let snapshot = json!({
            "supplier": {
                "invoice_number": "INV-100",
                "bill_date": "2026-12-05",
                "payment_mode": "cash",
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
                "barcode": "B1",
                "item_name": "Book",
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
                "stickers": "2"
            }]
        });
        let capture = capture_from_ui_snapshot(document_id, &snapshot).unwrap();
        SavePurchaseCapture {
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

    #[test]
    fn late_pending_failure_rolls_back_document_revision_history_and_counter() {
        let mut store = LocalStore::in_memory().unwrap();
        let document_id = Uuid::new_v4();
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER reject_pending
                 BEFORE INSERT ON purchase_pending_operations
                 BEGIN SELECT RAISE(ABORT, 'injected pending failure'); END;",
            )
            .unwrap();

        let result = store.save_purchase_capture(sample_request(document_id, 0));
        assert!(result.is_err(), "late pending failure must surface");

        let counter: i64 = store
            .connection
            .query_row(
                "SELECT next_value FROM purchase_sequence_counters
                 WHERE counter_name = 'purchase_operation'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let documents: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM purchase_documents", [], |row| {
                row.get(0)
            })
            .unwrap();
        let revisions: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM purchase_document_revisions",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let changes: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM purchase_document_changes",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let commands: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM purchase_commands", [], |row| {
                row.get(0)
            })
            .unwrap();
        let pending: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM purchase_pending_operations",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(counter, 1, "counter must not advance on rollback");
        assert_eq!(documents, 0);
        assert_eq!(revisions, 0);
        assert_eq!(changes, 0);
        assert_eq!(commands, 0);
        assert_eq!(pending, 0);
    }

    // -----------------------------------------------------------------------
    // Sale schema (migration 0006)
    // -----------------------------------------------------------------------

    /// File-backed database under a unique temporary directory, mirroring the
    /// integration-test pattern; every artifact (including any pre-migration
    /// snapshot) is removed on drop.
    struct MigrationDb {
        dir: std::path::PathBuf,
        db_path: std::path::PathBuf,
    }

    impl MigrationDb {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join("jainam-tests");
            std::fs::create_dir_all(&root).expect("temporary root should exist");
            let dir = root.join(format!("jainam-{label}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).expect("temporary directory should be created");
            let db_path = dir.join("inventory.sqlite3");
            Self { dir, db_path }
        }

        fn path(&self) -> &Path {
            &self.db_path
        }

        fn raw(&self) -> rusqlite::Connection {
            rusqlite::Connection::open(&self.db_path).expect("raw connection should open")
        }
    }

    impl Drop for MigrationDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn fresh_database_migrates_to_version_seven_with_sale_tables() {
        let store = LocalStore::in_memory().expect("database should initialize");
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(store.integrity_check().unwrap(), "ok");

        let sale_tables: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name IN (
                    'sale_documents', 'sale_document_revisions',
                    'sale_document_changes', 'sale_commands',
                    'sale_pending_operations', 'sale_sequence_counters',
                    'sale_completions', 'sale_completion_commands',
                    'sale_payments', 'sale_stock_movements', 'history_tabs')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(sale_tables, 11);

        // Version 7 adds the nullable fiscal period columns to sale documents.
        let fiscal_columns: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('sale_documents')
                 WHERE name IN ('fiscal_year_start', 'fiscal_quarter')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fiscal_columns, 2);

        // Sales never compute GST: no register table exists.
        let gst_register: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'sale_gst_register'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(gst_register, 0);

        let counter: i64 = store
            .connection
            .query_row(
                "SELECT next_value FROM sale_sequence_counters
                 WHERE counter_name = 'sale_operation'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(counter, 1);
    }

    #[test]
    fn version_five_database_migrates_to_seven_preserving_purchase_rows() {
        let database = MigrationDb::new("v5-migration");
        let party_id = Uuid::new_v4();
        let document_id = Uuid::new_v4();
        {
            let raw = database.raw();
            raw.execute_batch(INITIAL_SCHEMA).unwrap();
            raw.execute_batch(V2_SCHEMA).unwrap();
            raw.execute_batch(V3_SCHEMA).unwrap();
            raw.execute_batch(V4_SCHEMA).unwrap();
            raw.execute_batch(V5_SCHEMA).unwrap();
            raw.execute_batch("PRAGMA user_version = 5;").unwrap();
            raw.execute(
                "INSERT INTO parties (id, name, created_at_ms, updated_at_ms)
                 VALUES (?1, 'Kept Supplier', 1, 1)",
                params![party_id.to_string()],
            )
            .unwrap();
            raw.execute(
                "INSERT INTO purchase_documents
                    (id, payment_mode, current_revision, created_at_ms, updated_at_ms)
                 VALUES (?1, 'cash', 1, 1, 1)",
                params![document_id.to_string()],
            )
            .unwrap();
            raw.execute(
                "INSERT INTO purchase_document_revisions
                    (document_id, revision, capture_json, issues_json, saved_at_ms)
                 VALUES (?1, 1, '{}', '[]', 1)",
                params![document_id.to_string()],
            )
            .unwrap();
        }

        let store = LocalStore::open(database.path()).expect("v5 database should migrate");
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(store.integrity_check().unwrap(), "ok");

        // The pre-migration versioned snapshot exists and still carries the
        // v5 stamp with the original rows.
        let backup_path = database.dir.join(format!(
            "inventory.backup-v{}.sqlite3",
            env!("CARGO_PKG_VERSION")
        ));
        assert!(
            backup_path.exists(),
            "pre-migration backup missing at {}",
            backup_path.display()
        );
        let backup = rusqlite::Connection::open(&backup_path).unwrap();
        assert_eq!(
            backup
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            5
        );

        // Existing purchase data survived the upgrade unchanged.
        let parties: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM parties WHERE name = 'Kept Supplier'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let documents: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM purchase_documents", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(parties, 1);
        assert_eq!(documents, 1);

        // The sale tables arrived empty and ready.
        for table in [
            "sale_documents",
            "sale_document_revisions",
            "sale_completions",
            "sale_payments",
            "sale_stock_movements",
            "history_tabs",
        ] {
            let rows: i64 = store
                .connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 0, "{table} should start empty");
        }
    }

    #[test]
    fn version_six_database_migrates_to_seven_and_backfills_sale_periods() {
        let database = MigrationDb::new("v6-to-v7");
        let dated = Uuid::new_v4();
        let blank = Uuid::new_v4();
        {
            let raw = database.raw();
            raw.execute_batch(INITIAL_SCHEMA).unwrap();
            raw.execute_batch(V2_SCHEMA).unwrap();
            raw.execute_batch(V3_SCHEMA).unwrap();
            raw.execute_batch(V4_SCHEMA).unwrap();
            raw.execute_batch(V5_SCHEMA).unwrap();
            raw.execute_batch(V6_SCHEMA).unwrap();
            raw.execute_batch("PRAGMA user_version = 6;").unwrap();
            raw.execute(
                "INSERT INTO sale_documents
                    (id, sale_number, bill_date, payment_mode, current_revision,
                     created_at_ms, updated_at_ms)
                 VALUES (?1, 'JBH/25-26/00001', '15/05/2025', 'cash', 1, 1, 1)",
                params![dated.to_string()],
            )
            .unwrap();
            raw.execute(
                "INSERT INTO sale_documents
                    (id, sale_number, bill_date, payment_mode, current_revision,
                     created_at_ms, updated_at_ms)
                 VALUES (?1, '', '', 'cash', 1, 1, 1)",
                params![blank.to_string()],
            )
            .unwrap();
        }

        let store = LocalStore::open(database.path()).expect("v6 database should migrate");
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(store.integrity_check().unwrap(), "ok");

        let period = |id: Uuid| -> (Option<i64>, Option<i64>) {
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
        // The Rust backfill derives the period from the stored bill-date text.
        assert_eq!(period(dated), (Some(2025), Some(1)));
        // A blank date stays NULL and the row is preserved, not dropped.
        assert_eq!(period(blank), (None, None));
    }

    #[test]
    fn stamped_current_database_is_recognized_as_ours() {
        let database = MigrationDb::new("v7-reopen");
        {
            let store = LocalStore::open(database.path()).unwrap();
            assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        }

        // Reopening the stamped-current database recognizes it as ours without
        // a migration pass and never writes a pre-migration snapshot.
        let store = LocalStore::open(database.path()).expect("stamped database reopens");
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(store.integrity_check().unwrap(), "ok");
        let backups = std::fs::read_dir(&database.dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".backup-v"))
            .count();
        assert_eq!(
            backups, 0,
            "an already-current database must not be backed up again"
        );
    }

    #[test]
    fn add_item_generates_j_barcode_for_blank_and_preserves_explicit_codes() {
        let mut store = LocalStore::in_memory().unwrap();
        let device_id = Uuid::new_v4();
        store
            .register_purchase_device(device_id, "Test Counter")
            .unwrap();
        let add = |store: &mut LocalStore, name: &str, barcode: Option<&str>| {
            store
                .create_purchase_item_on_add(CreatePurchaseItemOnAdd {
                    command_id: Uuid::new_v4(),
                    device_id,
                    name: name.to_owned(),
                    group_name: None,
                    barcode: barcode.map(str::to_owned),
                    hsn_code: None,
                })
                .unwrap()
        };

        // None and blank text both auto-generate a `J` + six-digit code.
        for blank in [None, Some(""), Some("   ")] {
            let created = add(&mut store, "Generated", blank);
            let barcode = created.barcode.expect("a blank barcode is generated");
            assert!(barcode.starts_with('J'), "{barcode}");
            assert_eq!(barcode.len(), 7, "{barcode}");
            assert!(
                barcode[1..].bytes().all(|byte| byte.is_ascii_digit()),
                "{barcode}"
            );
        }

        // An explicit code (any format) is stored verbatim.
        let explicit = add(&mut store, "Explicit", Some("MY-CODE-1"));
        assert_eq!(explicit.barcode.as_deref(), Some("MY-CODE-1"));
    }
}
