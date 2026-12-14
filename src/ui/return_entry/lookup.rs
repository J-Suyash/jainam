//! Read-only adapter. The inventory connection is private and never mutably
//! borrowed; these pages can only search and inspect frozen completion facts.

use std::collections::HashSet;
use std::rc::Rc;

use jainam_inventory::storage::{CatalogItemMatch, CatalogPartyMatch, LocalStore};
use uuid::Uuid;

use super::draft::{DraftKind, ItemLink, RawLine, SourceLinePin, SourcePin};

const SEARCH_LIMIT: usize = 100;

#[derive(Clone)]
pub(crate) struct LookupReader {
    store: Option<Rc<LocalStore>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LookupStamp {
    generation: u64,
    query: String,
}

impl LookupStamp {
    pub fn new(generation: u64, query: String) -> Self {
        Self { generation, query }
    }

    pub fn is_current(&self, generation: u64, query: &str) -> bool {
        self.generation == generation && self.query == query
    }
}

pub(super) struct SearchBatch<T> {
    pub stamp: LookupStamp,
    pub rows: Vec<T>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SourceLine {
    pub line_id: Uuid,
    pub item_id: Option<Uuid>,
    pub name: String,
    pub barcode: String,
    pub original_quantity: String,
    pub original_entered_rate: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SourceFacts {
    pub pin: SourcePin,
    pub original_total: String,
    pub lines: Vec<SourceLine>,
}

#[derive(Clone)]
pub(super) struct SourceMatch {
    pub facts: SourceFacts,
    pub search_party: String,
}

impl SourceFacts {
    fn validate_identity(&self) -> Result<(), String> {
        if self.pin.document_id.is_nil()
            || self.pin.completed_revision <= 0
            || self.pin.party_id.is_some_and(|id| id.is_nil())
        {
            return Err("Completed source has an invalid identity.".into());
        }
        let mut ids = HashSet::new();
        if self.lines.is_empty()
            || self.lines.iter().any(|line| {
                line.line_id.is_nil()
                    || !ids.insert(line.line_id)
                    || line.item_id.is_some_and(|id| id.is_nil())
            })
        {
            return Err("Completed source has missing or duplicate immutable line IDs.".into());
        }
        Ok(())
    }

    pub fn require_pin(&self, expected: &SourcePin) -> Result<(), String> {
        self.validate_identity()?;
        if &self.pin != expected {
            return Err("Source changed since lookup or restoration. Its pinned completed revision is no longer current; draft kept. Search again and explicitly replace the source.".into());
        }
        Ok(())
    }

    pub fn editor_for(&self, line_id: Uuid) -> Result<RawLine, String> {
        self.validate_identity()?;
        let line = self
            .lines
            .iter()
            .find(|line| line.line_id == line_id)
            .ok_or("That immutable source line is no longer available. Draft kept.")?;
        Ok(RawLine {
            source: Some(SourceLinePin {
                document_id: self.pin.document_id,
                completed_revision: self.pin.completed_revision,
                line_id,
            }),
            item: line.item_id.map(|id| ItemLink {
                id,
                name: line.name.clone(),
                barcode: line.barcode.clone(),
            }),
            name: line.name.clone(),
            barcode: line.barcode.clone(),
            // Neither source price nor catalog defaults are a return valuation.
            ..RawLine::default()
        })
    }

    pub fn require_line(&self, raw: &RawLine) -> Result<(), String> {
        let pin = raw
            .source
            .as_ref()
            .ok_or("Select a verified completed-source line first.")?;
        if pin.document_id != self.pin.document_id
            || pin.completed_revision != self.pin.completed_revision
        {
            return Err("Line belongs to another source or completed revision. Draft kept.".into());
        }
        let expected = self.editor_for(pin.line_id)?;
        if raw.name != expected.name
            || raw.barcode != expected.barcode
            || raw.item != expected.item
            || !raw.rate.is_empty()
        {
            return Err("Saved source-line identity/rate differs from the frozen revision. Staging is blocked; raw draft kept.".into());
        }
        Ok(())
    }
}

impl LookupReader {
    pub(crate) fn new(store: Option<LocalStore>) -> Self {
        Self {
            store: store.map(Rc::new),
        }
    }

    fn store(&self) -> Result<&LocalStore, String> {
        self.store.as_deref().ok_or_else(||
            "Inventory lookup unavailable — database connection did not open. Raw draft editing remains available.".into())
    }

    pub(super) fn parties(&self, query: &str) -> Result<Vec<CatalogPartyMatch>, String> {
        self.store()?
            .search_purchase_parties(query, 12)
            .map_err(|error| error.to_string())
    }

    pub(super) fn items(&self, query: &str) -> Result<Vec<CatalogItemMatch>, String> {
        self.store()?
            .search_purchase_items(query, 12)
            .map_err(|error| error.to_string())
    }

    /// Existing search coverage is number + live linked party name, otherwise
    /// captured name. It searches captured contact and current linked-party
    /// phone as well; the existing search remains capped to a bounded result set.
    /// Search-row totals/captures are intentionally ignored (they may be edits).
    pub(super) fn sources(
        &self,
        kind: DraftKind,
        query: &str,
    ) -> Result<(Vec<SourceMatch>, usize), String> {
        let store = self.store()?;
        let rows = match kind {
            DraftKind::PurchaseReturn => store
                .search_completed_purchase_documents(query, SEARCH_LIMIT)
                .map_err(|error| error.to_string())?
                .into_iter()
                .map(|row| (row.document_id, row.supplier_name.unwrap_or_default()))
                .collect::<Vec<_>>(),
            DraftKind::SalesReturn => store
                .search_completed_sale_documents(query, SEARCH_LIMIT)
                .map_err(|error| error.to_string())?
                .into_iter()
                .map(|row| (row.document_id, row.customer_name.unwrap_or_default()))
                .collect(),
            DraftKind::CustomerCredit => {
                return Err("Amount-only drafts have no source bill.".into());
            }
        };
        let examined = rows.len();
        let mut found = Vec::new();
        for (id, search_party) in rows {
            if let Some(facts) = self.source(kind, id)? {
                found.push(SourceMatch {
                    facts,
                    search_party,
                });
            }
        }
        Ok((found, examined))
    }

    pub(super) fn pinned(&self, kind: DraftKind, pin: &SourcePin) -> Result<SourceFacts, String> {
        let facts = self
            .source(kind, pin.document_id)?
            .ok_or("Pinned completed source is unavailable. Draft kept; staging is blocked.")?;
        facts.require_pin(pin)?;
        Ok(facts)
    }

    /// Resolve the exact completed revision exposed by History. The underlying
    /// reader selects only the latest completion; reject a race rather than
    /// silently redirecting the user to a newer revision.
    pub(super) fn history_revision(
        &self,
        kind: DraftKind,
        document_id: Uuid,
        completed_revision: i64,
    ) -> Result<SourceFacts, String> {
        if completed_revision <= 0 || kind == DraftKind::CustomerCredit {
            return Err("History did not provide a valid return source revision.".into());
        }
        let facts = self
            .source(kind, document_id)?
            .ok_or("That bill no longer has a completed revision.")?;
        if facts.pin.completed_revision != completed_revision {
            return Err("The bill was completed again after History loaded. Search again and choose the current completed revision.".into());
        }
        Ok(facts)
    }

    fn source(&self, kind: DraftKind, id: Uuid) -> Result<Option<SourceFacts>, String> {
        let store = self.store()?;
        let facts = match kind {
            DraftKind::PurchaseReturn => {
                let Some(state) = store
                    .load_purchase_completion_state(id)
                    .map_err(|error| error.to_string())?
                else {
                    return Ok(None);
                };
                let saved = store
                    .load_purchase_revision(id, state.completed_revision)
                    .map_err(|error| error.to_string())?
                    .ok_or("Completed purchase revision is missing.")?;
                if saved.revision != state.completed_revision
                    || saved.capture.document_id != id
                    || saved.calculation.as_ref() != Some(&state.snapshot)
                {
                    return Err(
                        "Purchase completion and frozen revision disagree. No source was selected."
                            .into(),
                    );
                }
                let capture = saved.capture;
                if capture.lines.len() != state.snapshot.lines.len()
                    || capture.lines.iter().any(|line| {
                        !state
                            .snapshot
                            .lines
                            .iter()
                            .any(|frozen| frozen.line_id == line.line_id)
                    })
                {
                    return Err("Purchase completion line identities disagree.".into());
                }
                SourceFacts {
                    pin: SourcePin {
                        document_id: id,
                        completed_revision: state.completed_revision,
                        number: capture.supplier_invoice_number,
                        bill_date: capture.bill_date,
                        party_name: capture.supplier.name,
                        contact: capture.supplier.contact,
                        party_id: capture.supplier.party_id,
                    },
                    original_total: state.payable,
                    lines: capture
                        .lines
                        .into_iter()
                        .map(|line| SourceLine {
                            line_id: line.line_id,
                            item_id: line.item_id,
                            name: line.item_name,
                            barcode: line.barcode,
                            original_quantity: line.quantity,
                            original_entered_rate: line.vendor_rate,
                        })
                        .collect(),
                }
            }
            DraftKind::SalesReturn => {
                let Some(state) = store
                    .load_sale_completion_state(id)
                    .map_err(|error| error.to_string())?
                else {
                    return Ok(None);
                };
                let saved = store
                    .load_sale_revision(id, state.completed_revision)
                    .map_err(|error| error.to_string())?
                    .ok_or("Completed sale revision is missing.")?;
                if saved.revision != state.completed_revision
                    || saved.capture.document_id != id
                    || saved.calculation.as_ref() != Some(&state.snapshot)
                {
                    return Err(
                        "Sale completion and frozen revision disagree. No source was selected."
                            .into(),
                    );
                }
                let capture = saved.capture;
                if capture.lines.len() != state.snapshot.lines.len()
                    || capture.lines.iter().any(|line| {
                        !state
                            .snapshot
                            .lines
                            .iter()
                            .any(|frozen| frozen.line_id == line.line_id)
                    })
                {
                    return Err("Sale completion line identities disagree.".into());
                }
                SourceFacts {
                    pin: SourcePin {
                        document_id: id,
                        completed_revision: state.completed_revision,
                        number: capture.sale_number,
                        bill_date: capture.bill_date,
                        party_name: capture.customer.name,
                        contact: capture.customer.contact,
                        party_id: capture.customer.party_id,
                    },
                    original_total: state.total,
                    lines: capture
                        .lines
                        .into_iter()
                        .map(|line| SourceLine {
                            line_id: line.line_id,
                            item_id: line.item_id,
                            name: line.item_name,
                            barcode: line.barcode,
                            original_quantity: line.quantity,
                            original_entered_rate: line.selling_price,
                        })
                        .collect(),
                }
            }
            DraftKind::CustomerCredit => {
                return Err("Amount-only drafts have no source lines.".into());
            }
        };
        facts.validate_identity()?;
        // A later completion during the multi-read inspection is never silently
        // substituted. This is a local read check, not a global stock reservation.
        let latest = match kind {
            DraftKind::PurchaseReturn => store
                .load_purchase_completion_state(id)
                .map_err(|error| error.to_string())?
                .map(|state| state.completed_revision),
            DraftKind::SalesReturn => store
                .load_sale_completion_state(id)
                .map_err(|error| error.to_string())?
                .map(|state| state.completed_revision),
            DraftKind::CustomerCredit => None,
        };
        if latest != Some(facts.pin.completed_revision) {
            return Err(
                "Source completion changed during lookup. Search again; draft kept.".into(),
            );
        }
        Ok(Some(facts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> SourceFacts {
        SourceFacts {
            pin: SourcePin {
                document_id: Uuid::new_v4(),
                completed_revision: 3,
                number: "TEST".into(),
                bill_date: "bad raw historical date".into(),
                party_name: "Captured name".into(),
                contact: String::new(),
                party_id: None,
            },
            original_total: "1000".into(),
            lines: vec![SourceLine {
                line_id: Uuid::new_v4(),
                item_id: Some(Uuid::new_v4()),
                name: "Book".into(),
                barcode: "00001".into(),
                original_quantity: "5".into(),
                original_entered_rate: "200".into(),
            }],
        }
    }

    #[test]
    fn stale_search_click_rejected_even_if_query_was_changed_back() {
        let stamp = LookupStamp::new(1, "book".into());
        assert!(stamp.is_current(1, "book"));
        assert!(!stamp.is_current(1, "different"));
        assert!(!stamp.is_current(3, "book"));
    }

    #[test]
    fn stale_source_or_line_identity_is_rejected_without_retargeting() {
        let original = source();
        let mut changed = original.clone();
        changed.pin.completed_revision += 1;
        assert!(changed.require_pin(&original.pin).is_err());
        let mut raw = original.editor_for(original.lines[0].line_id).unwrap();
        raw.sellable = "invalid raw kept".into();
        assert!(original.require_line(&raw).is_ok());
        assert!(changed.require_line(&raw).is_err());
        raw.source.as_mut().unwrap().line_id = Uuid::new_v4();
        assert!(original.require_line(&raw).is_err());
        assert_eq!(raw.sellable, "invalid raw kept");
    }

    #[test]
    fn same_item_different_source_lines_remain_distinct_and_rate_starts_blank() {
        let mut facts = source();
        let mut second = facts.lines[0].clone();
        second.line_id = Uuid::new_v4();
        second.original_entered_rate = "75".into();
        facts.lines.push(second);
        let first = facts.editor_for(facts.lines[0].line_id).unwrap();
        let second = facts.editor_for(facts.lines[1].line_id).unwrap();
        assert_eq!(first.item, second.item);
        assert_ne!(first.source, second.source);
        assert!(first.rate.is_empty() && second.rate.is_empty());
        assert!(first.sellable.is_empty() && first.damaged.is_empty());
        facts.lines[1].line_id = facts.lines[0].line_id;
        assert!(facts.require_pin(&facts.pin).is_err());
    }
}
