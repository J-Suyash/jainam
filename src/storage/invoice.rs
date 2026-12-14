//! Completed-sale invoice read seam and isolated read-only worker connection.
//!
//! A single SELECT pins the immutable capture, calculation and completion to
//! both document and revision. In particular, a newer (even malformed) draft
//! is neither read nor validated here.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use uuid::Uuid;

use super::{LocalStore, SCHEMA_VERSION, resolve_schema_version, user_tables};
use crate::invoice::{
    CompletedSaleFacts, CompletedSaleSelection, Result, SaleRevisionHeads, adapter::validate_facts,
    require,
};
use crate::sale_document::{SaleCalculationSnapshot, SaleCapture};

/// A private, movable read connection for one invoice worker. It deliberately
/// exposes no inventory command API or connection getter. Open once during
/// startup, after normal inventory initialization, then transfer to the worker;
/// do not open/migrate a `LocalStore` for each preview request.
///
/// This refuses missing/older/foreign databases without creation, migration,
/// backup, permission changes or journal-mode changes. SQLite may still manage
/// WAL shared-memory sidecars; this is not a filesystem-snapshot/sandbox promise.
pub struct InvoiceReader {
    connection: Connection,
}

impl InvoiceReader {
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        require(
            path.is_absolute(),
            "invoice reader requires an absolute database path",
        )?;
        require(
            std::fs::symlink_metadata(path)?.file_type().is_file(),
            "invoice reader requires an existing regular database file",
        )?;
        let mut connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        connection.busy_timeout(Duration::from_secs(3))?;
        // Verify the stamp and core table inventory within one read snapshot.
        // Recognition is shared with startup, but no migration routine is called.
        let transaction = connection.transaction()?;
        let stamp: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        require(
            stamp == SCHEMA_VERSION,
            "invoice reader requires the current initialized schema",
        )?;
        resolve_schema_version(stamp, &user_tables(&transaction)?)?;
        transaction.commit()?;
        Ok(Self { connection })
    }

    /// One SELECT, followed by pure validation. Statements and read locks finish
    /// before returning the owned result; compiler work never holds this reader.
    pub fn load_completed_sale(
        &self,
        document_id: Uuid,
        revision: Option<i64>,
    ) -> Result<CompletedSaleSelection> {
        load_selection(&self.connection, document_id, revision)
    }
}

impl LocalStore {
    /// Read one completed sale's frozen invoice facts, never live references.
    ///
    /// `None` selects the current **completed** revision, not the current draft.
    /// `Some(n)` selects exactly that historical completion. Unknown documents,
    /// draft-only revisions and malformed/mismatched facts are errors; there is
    /// no fallback to a different revision, catalog price, party or payment row.
    /// This uses the store's existing connection and makes no writes, repairs,
    /// migrations, backfills, stock movements or completion calls.
    pub fn load_completed_sale_facts(
        &self,
        document_id: Uuid,
        revision: Option<i64>,
    ) -> Result<CompletedSaleFacts> {
        Ok(self
            .load_completed_sale_selection(document_id, revision)?
            .facts)
    }

    /// Frozen facts and metadata-only revision heads from the same read snapshot.
    /// The current saved head may be a newer malformed draft; it is not decoded.
    pub fn load_completed_sale_selection(
        &self,
        document_id: Uuid,
        revision: Option<i64>,
    ) -> Result<CompletedSaleSelection> {
        load_selection(&self.connection, document_id, revision)
    }
}

fn load_selection(
    connection: &Connection,
    document_id: Uuid,
    revision: Option<i64>,
) -> Result<CompletedSaleSelection> {
    require(!document_id.is_nil(), "document identity is required")?;
    require(revision.is_none_or(|n| n > 0), "revision must be positive")?;
    let row = connection
        .query_row(
            "SELECT c.revision, r.capture_json, r.snapshot_json, c.state_json,
                        r.issues_json, c.sale_number, r.policy_version,
                        c.completed_at_ms, c.customer_party_id,
                        d.current_revision, d.current_completed_revision
                 FROM sale_documents AS d
                 JOIN sale_completions AS c ON c.document_id = d.id
                   AND c.revision = COALESCE(?2, d.current_completed_revision)
                 JOIN sale_document_revisions AS r ON r.document_id = c.document_id
                   AND r.revision = c.revision
                 WHERE d.id = ?1",
            params![document_id.to_string(), revision],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<i32>>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, i64>(9).ok(),
                    row.get::<_, i64>(10).ok(),
                ))
            },
        )
        .optional()?
        .ok_or("no matching completed sale; drafts cannot be issued")?;
    let (
        selected_revision,
        capture_json,
        snapshot_json,
        state_json,
        issues_json,
        sale_number,
        policy_version,
        completed_at_ms,
        customer_party_id,
        current_saved_revision,
        current_completed_revision,
    ) = row;
    // Do not surface serde's malformed-value diagnostics: those can quote
    // captured customer/payment text. Keep errors field-specific and do not
    // include the raw JSON in diagnostics.
    let issues: Vec<serde_json::Value> = serde_json::from_str(&issues_json)
        .map_err(|_| "completed revision issues are not valid JSON")?;
    require(
        issues.is_empty(),
        "completed revision contains unresolved issues",
    )?;
    let capture: SaleCapture =
        serde_json::from_str(&capture_json).map_err(|_| "completed capture is not valid JSON")?;
    require(
        capture.sale_number == sale_number,
        "completion sale number mismatch",
    )?;
    require(
        capture.customer.party_id.map(|id| id.to_string()) == customer_party_id,
        "completion customer identity mismatch",
    )?;
    let calculation: SaleCalculationSnapshot =
        serde_json::from_str(&snapshot_json.ok_or("completed calculation missing")?)
            .map_err(|_| "completed calculation is not valid JSON")?;
    require(
        policy_version == Some(calculation.policy_version),
        "stored calculation policy mismatch",
    )?;
    let result = CompletedSaleFacts {
        document_id,
        revision: selected_revision,
        capture,
        calculation,
        completion: serde_json::from_str(&state_json)
            .map_err(|_| "completed state is not valid JSON")?,
    };
    require(
        result.completion.completed_at_ms == completed_at_ms,
        "completion timestamp mismatch",
    )?;
    validate_facts(&result)?;
    Ok(CompletedSaleSelection {
        facts: result,
        heads: match (current_saved_revision, current_completed_revision) {
            (Some(current_saved_revision), Some(current_completed_revision))
                if current_saved_revision >= current_completed_revision
                    && current_completed_revision >= selected_revision
                    && selected_revision > 0 =>
            {
                Some(SaleRevisionHeads {
                    current_saved_revision,
                    current_completed_revision,
                })
            }
            _ => None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_connection_is_read_only_even_if_future_code_attempts_sql_writes() {
        let root = std::env::temp_dir().join(format!("invoice-readonly-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("synthetic.sqlite3");
        let store = LocalStore::open(&path).unwrap();
        let reader = InvoiceReader::open_existing(&path).unwrap();
        assert!(
            reader
                .connection
                .execute_batch("CREATE TABLE forbidden (id TEXT)")
                .is_err()
        );
        assert!(
            reader
                .connection
                .execute_batch("PRAGMA user_version = 999")
                .is_err()
        );
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        drop(reader);
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }
}
