//! Read-only adapter. The inventory connection is private and never mutably
//! borrowed; these pages can only search and inspect frozen completion facts.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use jainam_inventory::returns::{
    self, BillKind, FrozenLineAmounts, FrozenReturnSource, FrozenSourceLine, PurchaseTaxAmounts,
    SourceBillRef,
};
use jainam_inventory::storage::{CatalogItemMatch, CatalogPartyMatch, LocalStore};
use rust_decimal::Decimal;
use uuid::Uuid;

use super::draft::{DraftKind, ItemLink, OriginalLineSnapshot, RawLine, SourceLinePin, SourcePin};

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
    pub seq: u64,
    pub name: String,
    pub barcode: String,
    pub original_quantity: String,
    pub original_entered_rate: String,
    pub original: OriginalLineSnapshot,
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
            original: Some(line.original.clone()),
            // Imported figures are editable starting values, with frozen
            // provenance retained independently. No return totals are derived.
            rate: line.original.rate.clone(),
            discount_mode: line.original.discount_mode.clone(),
            discount_value: line.original.discount_value.clone(),
            gst_mode: line.original.gst_mode.clone(),
            sgst: line.original.sgst.clone(),
            cgst: line.original.cgst.clone(),
            igst: line.original.igst.clone(),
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
        if raw.item != expected.item || raw.original != expected.original {
            return Err("Saved source-line identity/rate differs from the frozen revision. Staging is blocked; raw draft kept.".into());
        }
        Ok(())
    }
}

/// Return the backend's exact original bill-discount allocation for every
/// source line. The pure return API requires a catalog item UUID on every line;
/// unresolved lines are preserved by the draft reader but deliberately make
/// this derived presentation value unavailable rather than being omitted or
/// assigned an invented identity.
fn purchase_line_discount_shares(
    capture: &jainam_inventory::purchase_document::PurchaseCapture,
    snapshot: &jainam_inventory::purchase_document::CalculationSnapshot,
    document_id: Uuid,
    revision: i64,
) -> Result<HashMap<Uuid, String>, String> {
    use jainam_inventory::purchase_document::GstMode;
    if capture.document_id != document_id
        || revision <= 0
        || snapshot.lines.len() != capture.lines.len()
    {
        return Err("Bill-discount share unavailable: frozen purchase capture/calculation identities do not align.".into());
    }
    if capture.lines.iter().any(|line| line.item_id.is_none()) {
        return Err("Bill-discount share unavailable: source contains an unresolved item line; current return valuation requires catalog identity on every source line. All source rows remain available in this draft.".into());
    }
    let frozen_lines = capture.lines.iter().map(|line| {
        let calculation = snapshot.lines.iter().find(|frozen| frozen.line_id == line.line_id)
            .ok_or_else(|| "Bill-discount share unavailable: a purchase line has no matching frozen calculation.".to_owned())?;
        if calculation.quantity != line.quantity {
            return Err("Bill-discount share unavailable: captured and frozen purchase quantities disagree.".into());
        }
        let (cgst, sgst, igst) = match line.gst_mode {
            GstMode::SgstCgst => {
                let total = Decimal::from_str_exact(&calculation.gst_total)
                    .map_err(|_| "Bill-discount share unavailable: invalid frozen purchase GST total.")?;
                let half = total.checked_div(Decimal::from(2))
                    .ok_or("Bill-discount share unavailable: purchase GST split exceeds exact decimal range.")?;
                (half.to_string(), half.to_string(), "0".to_owned())
            }
            GstMode::Igst => ("0".to_owned(), "0".to_owned(), calculation.gst_total.clone()),
        };
        Ok(FrozenSourceLine {
            line_id: line.line_id,
            item_id: line.item_id.expect("checked resolved line"),
            seq: line.seq,
            quantity: line.quantity.clone(),
            amounts: FrozenLineAmounts::Purchase {
                net_total: calculation.taxable_total.clone(),
                tax: PurchaseTaxAmounts { cgst, sgst, igst },
            },
        })
    }).collect::<Result<Vec<_>, String>>()?;
    let frozen = FrozenReturnSource {
        source: SourceBillRef {
            kind: BillKind::Purchase,
            document_id,
            completed_revision: revision,
        },
        lines: frozen_lines,
        bill_discount: snapshot.bill.bill_discount.clone(),
        freight: snapshot.bill.freight.clone(),
        roundoff: snapshot.bill.roundoff.clone(),
        precision_adjustment: snapshot.bill.precision_adjustment.clone(),
        payable: snapshot.bill.payable.clone(),
    };
    returns::return_line_bases(&frozen)
        .map(|bases| {
            bases
                .into_iter()
                .map(|basis| (basis.source.line_id, basis.amounts.bill_discount))
                .collect()
        })
        .map_err(|error| format!("Bill-discount share unavailable: {error}"))
}

fn sale_line_discount_shares(
    capture: &jainam_inventory::sale_document::SaleCapture,
    snapshot: &jainam_inventory::sale_document::SaleCalculationSnapshot,
    document_id: Uuid,
    revision: i64,
) -> Result<HashMap<Uuid, String>, String> {
    if capture.document_id != document_id
        || revision <= 0
        || snapshot.lines.len() != capture.lines.len()
    {
        return Err("Bill-discount share unavailable: frozen sale capture/calculation identities do not align.".into());
    }
    if capture.lines.iter().any(|line| line.item_id.is_none()) {
        return Err("Bill-discount share unavailable: source contains an unresolved item line; current return valuation requires catalog identity on every source line. All source rows remain available in this draft.".into());
    }
    let frozen_lines = capture.lines.iter().map(|line| {
        let calculation = snapshot.lines.iter().find(|frozen| frozen.line_id == line.line_id)
            .ok_or_else(|| "Bill-discount share unavailable: a sale line has no matching frozen calculation.".to_owned())?;
        if calculation.quantity != line.quantity {
            return Err("Bill-discount share unavailable: captured and frozen sale quantities disagree.".into());
        }
        Ok(FrozenSourceLine {
            line_id: line.line_id,
            item_id: line.item_id.expect("checked resolved line"),
            seq: line.seq,
            quantity: line.quantity.clone(),
            amounts: FrozenLineAmounts::Sale { discounted_total: calculation.total.clone() },
        })
    }).collect::<Result<Vec<_>, String>>()?;
    let frozen = FrozenReturnSource {
        source: SourceBillRef {
            kind: BillKind::Sale,
            document_id,
            completed_revision: revision,
        },
        lines: frozen_lines,
        bill_discount: snapshot.bill.bill_discount.clone(),
        freight: snapshot.bill.freight.clone(),
        roundoff: snapshot.bill.roundoff.clone(),
        precision_adjustment: snapshot.bill.precision_adjustment.clone(),
        payable: snapshot.bill.payable.clone(),
    };
    returns::return_line_bases(&frozen)
        .map(|bases| {
            bases
                .into_iter()
                .map(|basis| (basis.source.line_id, basis.amounts.bill_discount))
                .collect()
        })
        .map_err(|error| format!("Bill-discount share unavailable: {error}"))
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

    /// Return-source lookup is deliberately keyed only by the source bill
    /// number: supplier invoice number for purchases, app sale number for sales.
    /// Party/date are shown after lookup to distinguish duplicate numbers.
    pub(super) fn sources(
        &self,
        kind: DraftKind,
        query: &str,
    ) -> Result<(Vec<SourceMatch>, usize), String> {
        let store = self.store()?;
        let bill_kind = match kind {
            DraftKind::PurchaseReturn => jainam_inventory::returns::BillKind::Purchase,
            DraftKind::SalesReturn => jainam_inventory::returns::BillKind::Sale,
            DraftKind::CustomerCredit => {
                return Err("Standalone credit notes have no source bill.".into());
            }
        };
        let rows = store
            .suggest_completed_bills(bill_kind, query, SEARCH_LIMIT)
            .map_err(|error| error.to_string())?;
        let examined = rows.len();
        let mut found = Vec::new();
        for row in rows {
            let search_party = row.live_name.unwrap_or(row.name);
            if let Some(facts) = self.source(kind, row.document_id)? {
                if facts.pin.completed_revision != row.completed_revision {
                    return Err("A completed source changed during lookup. Search again; no source was staged.".into());
                }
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
                let (shares, unavailable) = match purchase_line_discount_shares(
                    &capture,
                    &state.snapshot,
                    id,
                    state.completed_revision,
                ) {
                    Ok(shares) => (Some(shares), String::new()),
                    Err(reason) => (None, reason),
                };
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
                            seq: line.seq,
                            name: line.item_name.clone(),
                            barcode: line.barcode.clone(),
                            original_quantity: line.quantity.clone(),
                            original_entered_rate: line.vendor_rate.clone(),
                            original: OriginalLineSnapshot {
                                name: line.item_name.clone(),
                                quantity: line.quantity.clone(),
                                rate: line.vendor_rate.clone(),
                                discount_mode: format!("{:?}", line.item_discount_mode),
                                discount_value: line.item_discount_value,
                                gst_mode: format!("{:?}", line.gst_mode),
                                sgst: line.sgst,
                                cgst: line.cgst,
                                igst: line.igst,
                                bill_discount_mode: format!(
                                    "{:?}",
                                    capture.adjustment.discount_mode
                                ),
                                bill_discount_value: capture.adjustment.discount_value.clone(),
                                allocated_bill_discount: shares
                                    .as_ref()
                                    .and_then(|shares| shares.get(&line.line_id).cloned()),
                                bill_discount_share_unavailable: unavailable.clone(),
                            },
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
                let (shares, unavailable) = match sale_line_discount_shares(
                    &capture,
                    &state.snapshot,
                    id,
                    state.completed_revision,
                ) {
                    Ok(shares) => (Some(shares), String::new()),
                    Err(reason) => (None, reason),
                };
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
                            seq: line.seq,
                            name: line.item_name.clone(),
                            barcode: line.barcode.clone(),
                            original_quantity: line.quantity.clone(),
                            original_entered_rate: line.selling_price.clone(),
                            original: OriginalLineSnapshot {
                                name: line.item_name.clone(),
                                quantity: line.quantity.clone(),
                                rate: line.selling_price.clone(),
                                discount_mode: format!("{:?}", line.item_discount_mode),
                                discount_value: line.item_discount_value,
                                // Sales capture has an inclusive rate but no tax
                                // split; never prefill or infer GST for returns.
                                gst_mode: String::new(),
                                bill_discount_mode: format!(
                                    "{:?}",
                                    capture.adjustment.discount_mode
                                ),
                                bill_discount_value: capture.adjustment.discount_value.clone(),
                                allocated_bill_discount: shares
                                    .as_ref()
                                    .and_then(|shares| shares.get(&line.line_id).cloned()),
                                bill_discount_share_unavailable: unavailable.clone(),
                                ..OriginalLineSnapshot::default()
                            },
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
                seq: 1,
                name: "Book".into(),
                barcode: "00001".into(),
                original_quantity: "5".into(),
                original_entered_rate: "200".into(),
                original: OriginalLineSnapshot {
                    name: "Book".into(),
                    quantity: "5".into(),
                    rate: "200".into(),
                    ..OriginalLineSnapshot::default()
                },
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
    fn same_item_different_source_lines_remain_distinct_and_import_original_rate() {
        let mut facts = source();
        let mut second = facts.lines[0].clone();
        second.line_id = Uuid::new_v4();
        second.original_entered_rate = "75".into();
        second.original.rate = "75".into();
        facts.lines.push(second);
        let first = facts.editor_for(facts.lines[0].line_id).unwrap();
        let second = facts.editor_for(facts.lines[1].line_id).unwrap();
        assert_eq!(first.item, second.item);
        assert_ne!(first.source, second.source);
        assert_eq!(first.rate, "200");
        assert_eq!(second.rate, "75");
        assert!(first.sellable.is_empty() && first.damaged.is_empty());
        facts.lines[1].line_id = facts.lines[0].line_id;
        assert!(facts.require_pin(&facts.pin).is_err());
    }
}
