//! Lightweight, revision-pinned headers for as-you-type bill selection. The
//! full original lines are read and checked only after an explicit selection.
use super::{LocalStore, MAX_SEARCH_LIMIT, StorageError, escape_like, parse_uuid_column};
use crate::returns::BillKind;
use rusqlite::params;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct BillSuggestion {
    pub document_id: Uuid,
    pub completed_revision: i64,
    pub number: String,
    pub bill_date: String,
    pub name: String,
    pub contact: String,
    pub live_name: Option<String>,
    pub live_phone: Option<String>,
}

impl LocalStore {
    pub fn suggest_completed_bills(
        &self,
        kind: BillKind,
        query: &str,
        limit: usize,
    ) -> Result<Vec<BillSuggestion>, StorageError> {
        let (prefix, number, party) = match kind {
            BillKind::Purchase => ("purchase", "supplier_invoice_number", "supplier"),
            BillKind::Sale => ("sale", "sale_number", "customer"),
        };
        // The fast path uses the indexed document's display fields. If a
        // subsequent draft exists, only inspect the *completed* capture.
        let sql = format!("WITH headers AS (
            SELECT d.id, c.revision, c.{number} AS number, d.updated_at_ms,
                CASE WHEN d.current_revision = c.revision THEN d.bill_date
                     WHEN json_valid(r.capture_json) THEN json_extract(r.capture_json, '$.bill_date') END AS bill_date,
                CASE WHEN d.current_revision = c.revision THEN d.{party}_name_text
                     WHEN json_valid(r.capture_json) THEN json_extract(r.capture_json, '$.{party}.name') END AS captured_name,
                CASE WHEN d.current_revision = c.revision THEN d.{party}_contact_text
                     WHEN json_valid(r.capture_json) THEN json_extract(r.capture_json, '$.{party}.contact') END AS contact,
                p.name AS live_name, p.phone AS live_phone
            FROM {prefix}_documents d
            JOIN {prefix}_completions c ON c.document_id = d.id AND c.revision = d.current_completed_revision
            LEFT JOIN {prefix}_document_revisions r ON d.current_revision <> c.revision AND r.document_id = d.id AND r.revision = c.revision
            LEFT JOIN parties p ON p.id = c.{party}_party_id
        ) SELECT id, revision, number, bill_date, captured_name, contact, live_name, live_phone FROM headers
          WHERE number LIKE ?1 ESCAPE '\\' OR captured_name LIKE ?1 ESCAPE '\\' OR contact LIKE ?1 ESCAPE '\\'
             OR live_name LIKE ?1 ESCAPE '\\' OR live_phone LIKE ?1 ESCAPE '\\'
          ORDER BY number = ?2 COLLATE NOCASE DESC, updated_at_ms DESC, id LIMIT ?3");
        let query = query.trim();
        let mut stmt = self.connection.prepare(&sql)?;
        let mut rows = stmt.query(params![
            format!("%{}%", escape_like(query)),
            query,
            limit.min(MAX_SEARCH_LIMIT) as i64
        ])?;
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            hits.push(BillSuggestion {
                document_id: parse_uuid_column(&row.get::<_, String>(0)?)?,
                completed_revision: row.get(1)?,
                number: row.get(2)?,
                bill_date: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                name: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                contact: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                live_name: row.get(6)?,
                live_phone: row.get(7)?,
            });
        }
        Ok(hits)
    }
}
