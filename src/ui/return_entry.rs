//! Retained native raw-draft workspaces. Deliberately no financial command seam.
//! Source lookup owns neither bill editor and cannot replace either one's draft.

mod draft;
mod layout;
mod lookup;

use std::collections::HashMap;

use gpui::{App, Context, Entity, FocusHandle, Render, ScrollHandle, Window, prelude::*};
use jainam_inventory::storage::{CatalogItemMatch, CatalogPartyMatch};
use uuid::Uuid;

use super::bill_actions::{AddItem, Dismiss, FocusNext, FocusPrev, FocusSearch, NextField};
use super::text_input::TextInput;
use draft::{
    CreditCharge, DraftChange, DraftJournal, ItemLink, PartyLink, PendingChange, RawDraft, RawLine,
};
pub(crate) use draft::{DraftKind, SharedDraftStore};
pub(crate) use lookup::LookupReader;
use lookup::{LookupStamp, SearchBatch, SourceFacts, SourceMatch};

/// All actions in this view operate on raw state or read-only lookup. There is
/// no generic command callback, issuer, bill editor, numbering or posting handle.
#[derive(Clone)]
enum DraftAction {
    New,
    ConfirmChange,
    KeepDraft,
    SearchSources,
    SelectSource(SourceMatch, LookupStamp),
    WithoutSource,
    RefreshSource,
    SearchParties,
    SelectParty(CatalogPartyMatch, LookupStamp),
    ClearParty,
    SearchItems,
    SelectItem(CatalogItemMatch, LookupStamp),
    SelectSourceLine(Uuid),
    StageLine,
    EditLine(Uuid),
    RemoveLine(Uuid),
    ClearEditor,
    ToggleCreditMode(bool),
    AddCreditCharge,
    EditCreditCharge(Uuid),
    RemoveCreditCharge(Uuid),
}

struct Inputs {
    source_query: Entity<TextInput>,
    date: Entity<TextInput>,
    party_name: Entity<TextInput>,
    phone: Entity<TextInput>,
    reason: Entity<TextInput>,
    supplier_reference: Entity<TextInput>,
    credit_amount: Entity<TextInput>,
    charge_description: Entity<TextInput>,
    charge_amount: Entity<TextInput>,
    charge_gst: Entity<TextInput>,
    name: Entity<TextInput>,
    barcode: Entity<TextInput>,
    sellable: Entity<TextInput>,
    damaged: Entity<TextInput>,
    rate: Entity<TextInput>,
    discount_mode: Entity<TextInput>,
    discount_value: Entity<TextInput>,
    gst_mode: Entity<TextInput>,
    cgst: Entity<TextInput>,
    sgst: Entity<TextInput>,
    igst: Entity<TextInput>,
}

impl Inputs {
    fn new(cx: &mut Context<ReturnEntryView>) -> Self {
        fn input(
            placeholder: &'static str,
            cx: &mut Context<ReturnEntryView>,
        ) -> Entity<TextInput> {
            cx.new(|cx| TextInput::new(placeholder, cx))
        }
        let fields = Self {
            source_query: input("Supplier invoice / sale number", cx),
            date: input("Return / note date", cx),
            party_name: input("Entered name is not a selected party", cx),
            phone: input("Phone as entered", cx),
            reason: input("Reason / explanation", cx),
            supplier_reference: input("Optional supplier credit-note reference", cx),
            credit_amount: input("Enter amount — no default", cx),
            charge_description: input("Charge description", cx),
            charge_amount: input("Charge deduction", cx),
            charge_gst: input("Optional GST", cx),
            name: input("Item name / raw description", cx),
            barcode: input("Barcode — keep leading zeros", cx),
            sellable: input("Enter quantity", cx),
            damaged: input("Enter quantity", cx),
            rate: input("Enter rate — no inferred price", cx),
            discount_mode: input("Discount type (captured / edit)", cx),
            discount_value: input("Item discount", cx),
            gst_mode: input("GST mode (captured / edit)", cx),
            cgst: input("CGST", cx),
            sgst: input("SGST", cx),
            igst: input("IGST", cx),
        };
        for entity in [
            &fields.credit_amount,
            &fields.charge_amount,
            &fields.charge_gst,
            &fields.sellable,
            &fields.damaged,
            &fields.rate,
            &fields.discount_value,
            &fields.cgst,
            &fields.sgst,
            &fields.igst,
        ] {
            entity.update(cx, |input, cx| input.set_numeric(true, cx));
        }
        fields
    }

    fn all(&self) -> Vec<Entity<TextInput>> {
        vec![
            self.source_query.clone(),
            self.date.clone(),
            self.party_name.clone(),
            self.phone.clone(),
            self.reason.clone(),
            self.supplier_reference.clone(),
            self.credit_amount.clone(),
            self.charge_description.clone(),
            self.charge_amount.clone(),
            self.charge_gst.clone(),
            self.name.clone(),
            self.barcode.clone(),
            self.sellable.clone(),
            self.damaged.clone(),
            self.rate.clone(),
            self.discount_mode.clone(),
            self.discount_value.clone(),
            self.gst_mode.clone(),
            self.cgst.clone(),
            self.sgst.clone(),
            self.igst.clone(),
        ]
    }

    fn display(&self, raw: &RawDraft, cx: &mut Context<ReturnEntryView>) {
        for (entity, value) in [
            (&self.source_query, &raw.source_query),
            (&self.date, &raw.date),
            (&self.party_name, &raw.party_name),
            (&self.phone, &raw.phone),
            (&self.reason, &raw.reason),
            (&self.supplier_reference, &raw.supplier_reference),
            (&self.credit_amount, &raw.credit_amount),
            (&self.charge_description, &raw.credit_charge_description),
            (&self.charge_amount, &raw.credit_charge_amount),
            (&self.charge_gst, &raw.credit_charge_gst),
            (&self.name, &raw.editor.name),
            (&self.barcode, &raw.editor.barcode),
            (&self.sellable, &raw.editor.sellable),
            (&self.damaged, &raw.editor.damaged),
            (&self.rate, &raw.editor.rate),
            (&self.discount_mode, &raw.editor.discount_mode),
            (&self.discount_value, &raw.editor.discount_value),
            (&self.gst_mode, &raw.editor.gst_mode),
            (&self.cgst, &raw.editor.cgst),
            (&self.sgst, &raw.editor.sgst),
            (&self.igst, &raw.editor.igst),
        ] {
            if entity.read(cx).content().as_ref() != value {
                entity.update(cx, |input, cx| input.set_content(value.clone(), cx));
            }
        }
    }

    fn capture(&self, raw: &RawDraft, cx: &App) -> RawDraft {
        fn text(entity: &Entity<TextInput>, cx: &App) -> String {
            entity.read(cx).content().to_string()
        }
        let mut next = raw.clone();
        next.date = text(&self.date, cx);
        next.reason = text(&self.reason, cx);
        // Hidden inputs never contribute to another mode or a pinned identity.
        if raw.source.is_none() {
            next.party_name = text(&self.party_name, cx);
            next.phone = text(&self.phone, cx);
            next.invalidate_party_link();
        }
        if raw.kind == DraftKind::CustomerCredit && !raw.credit_itemized {
            next.credit_amount = text(&self.credit_amount, cx);
        } else {
            if raw.kind != DraftKind::CustomerCredit {
                next.source_query = text(&self.source_query, cx);
            }
            if raw.kind == DraftKind::PurchaseReturn {
                next.supplier_reference = text(&self.supplier_reference, cx);
            }
            if raw.source.is_none()
                && (raw.kind != DraftKind::CustomerCredit || raw.credit_itemized)
            {
                next.editor.name = text(&self.name, cx);
                next.editor.barcode = text(&self.barcode, cx);
                next.editor.invalidate_item_link();
            } else if raw.editor.source.is_some() {
                next.editor.name = text(&self.name, cx);
            }
            next.editor.rate = text(&self.rate, cx);
            next.editor.discount_mode = text(&self.discount_mode, cx);
            next.editor.discount_value = text(&self.discount_value, cx);
            next.editor.gst_mode = text(&self.gst_mode, cx);
            next.editor.cgst = text(&self.cgst, cx);
            next.editor.sgst = text(&self.sgst, cx);
            next.editor.igst = text(&self.igst, cx);
            if raw.source.is_none() || raw.editor.source.is_some() {
                next.editor.sellable = text(&self.sellable, cx);
                next.editor.damaged = text(&self.damaged, cx);
            }
        }
        if raw.kind == DraftKind::CustomerCredit {
            next.credit_charge_description = text(&self.charge_description, cx);
            next.credit_charge_amount = text(&self.charge_amount, cx);
            next.credit_charge_gst = text(&self.charge_gst, cx);
        }
        next
    }
}

pub(crate) struct ReturnEntryView {
    raw: RawDraft,
    inputs: Inputs,
    journal: DraftJournal,
    reader: LookupReader,
    installed: bool,
    pending: Option<PendingChange>,
    source: Option<SourceFacts>,
    source_error: Option<String>,
    source_results: Option<SearchBatch<SourceMatch>>,
    party_results: Option<SearchBatch<CatalogPartyMatch>>,
    item_results: Option<SearchBatch<CatalogItemMatch>>,
    source_generation: u64,
    party_generation: u64,
    item_generation: u64,
    source_search_note: String,
    status: String,
    status_error: bool,
    button_focus: HashMap<String, FocusHandle>,
    scroll: ScrollHandle,
}

impl ReturnEntryView {
    pub(crate) fn new(
        kind: DraftKind,
        drafts: Option<SharedDraftStore>,
        drafts_status: String,
        reader: LookupReader,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut journal = DraftJournal::new(kind, drafts, drafts_status);
        let raw = journal.restore();
        let inputs = Inputs::new(cx);
        inputs.display(&raw, cx);
        Self {
            raw, inputs, journal, reader, installed: false, pending: None,
            source: None, source_error: None, source_results: None, party_results: None,
            item_results: None, source_generation: 0, party_generation: 0, item_generation: 0,
            source_search_note: "Search by supplier invoice number or app sale number; party/date distinguish duplicate numbers.".into(),
            status: "Raw draft only. Values are not financially validated; invalid text is retained.".into(),
            status_error: false, button_focus: HashMap::new(), scroll: ScrollHandle::new(),
        }
    }

    pub(crate) fn install(&mut self, cx: &mut Context<Self>) {
        if self.installed {
            return;
        }
        self.installed = true;
        for entity in self.inputs.all() {
            cx.observe(&entity, |this, _, cx| {
                this.capture_inputs(cx);
            })
            .detach();
        }
        self.refresh_on_activate(cx);
    }

    pub(crate) fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        let input = if self.raw.kind == DraftKind::CustomerCredit {
            &self.inputs.party_name
        } else {
            &self.inputs.source_query
        };
        window.focus(&input.read(cx).handle());
    }

    pub(crate) fn refresh_on_activate(&mut self, cx: &mut Context<Self>) {
        // No input replacement or draft restoration on navigation.
        self.source = None;
        self.source_error = None;
        if let Some(pin) = &self.raw.source {
            match self.reader.pinned(self.raw.kind, pin) {
                Ok(facts) => self.source = Some(facts),
                Err(error) => self.source_error = Some(error),
            }
        }
        {
            for row in &self.raw.lines {
                let Some(line_pin) = row.raw.source.as_ref() else {
                    continue;
                };
                let Some(source_pin) = self.raw.sources.iter().find(|source| {
                    source.document_id == line_pin.document_id
                        && source.completed_revision == line_pin.completed_revision
                }) else {
                    self.source_error = Some("A staged line refers to a source not retained in this draft; staging is paused.".into());
                    break;
                };
                match self
                    .reader
                    .pinned(self.raw.kind, source_pin)
                    .and_then(|facts| facts.require_line(&row.raw).map(|_| facts))
                {
                    Ok(_) => (),
                    Err(error) => {
                        self.source_error = Some(error);
                        break;
                    }
                }
            }
            if let Some(line_pin) = self.raw.editor.source.as_ref() {
                if let Some(source_pin) = self.raw.sources.iter().find(|source| {
                    source.document_id == line_pin.document_id
                        && source.completed_revision == line_pin.completed_revision
                }) {
                    if let Err(error) = self
                        .reader
                        .pinned(self.raw.kind, source_pin)
                        .and_then(|facts| facts.require_line(&self.raw.editor))
                    {
                        self.source_error = Some(error);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Begin this return draft from an exact completed revision selected in
    /// History. An existing raw draft still passes through its explicit guard.
    pub(crate) fn select_history_source(
        &mut self,
        document_id: Uuid,
        completed_revision: i64,
        cx: &mut Context<Self>,
    ) {
        let result = self
            .reader
            .history_revision(self.raw.kind, document_id, completed_revision)
            .and_then(|facts| self.request_change(DraftChange::Source(Some(facts.pin)), cx));
        self.message(result, cx);
    }

    /// A credit-note draft is amount-only, so it does not retain a source bill
    /// or its lines. History uses the selected completed sale only to prefill
    /// the frozen customer identity; the new note remains separately unissued.
    pub(crate) fn prepare_credit_customer_from_history(
        &mut self,
        document_id: Uuid,
        completed_revision: i64,
        cx: &mut Context<Self>,
    ) {
        let result = self
            .reader
            .history_revision(DraftKind::SalesReturn, document_id, completed_revision)
            .and_then(|facts| {
                let name = facts.pin.party_name;
                let phone = facts.pin.contact;
                let party = facts.pin.party_id.map(|id| PartyLink {
                    id,
                    name: name.clone(),
                    phone: phone.clone(),
                });
                let label = if facts.pin.number.trim().is_empty() {
                    format!("completed sale r{}", facts.pin.completed_revision)
                } else {
                    format!("sale {} r{}", facts.pin.number, facts.pin.completed_revision)
                };
                self.request_change(
                    DraftChange::CreditParty { name, phone, party },
                    cx,
                )
                .map(|message| {
                    if message.contains("waiting for explicit confirmation") {
                        message
                    } else {
                        format!("Customer copied from {label}. Enter an amount; this is a separate unissued credit-note draft with no bill-payment effect.")
                    }
                })
            });
        self.message(result, cx);
    }

    fn capture_inputs(&mut self, cx: &mut Context<Self>) {
        let next = self.inputs.capture(&self.raw, cx);
        if next == self.raw {
            return;
        }
        let source_changed = next.source_query != self.raw.source_query;
        let party_changed = (next.party_name.as_str(), next.phone.as_str())
            != (self.raw.party_name.as_str(), self.raw.phone.as_str());
        let item_changed = (next.editor.name.as_str(), next.editor.barcode.as_str())
            != (
                self.raw.editor.name.as_str(),
                self.raw.editor.barcode.as_str(),
            );
        self.raw = next;
        self.journal.persist(&self.raw);
        if source_changed {
            self.refresh_source_suggestions();
        }
        if party_changed {
            self.refresh_party_suggestions();
        }
        if item_changed {
            self.refresh_item_suggestions();
        }
        cx.notify();
    }

    fn refresh_source_suggestions(&mut self) {
        let query = self.raw.source_query.trim().to_owned();
        self.source_generation = self.source_generation.saturating_add(1);
        self.source_results = None;
        if query.is_empty() {
            self.source_search_note =
                "Enter a supplier invoice number or app sale number. Party name/phone search is not used for source selection.".into();
            return;
        }
        match self.reader.sources(self.raw.kind, &query) {
            Ok((rows, examined)) => {
                self.source_search_note = format!(
                    "{} completed bill(s) found among {examined} recent matches. Select a bill to pin its completed revision.",
                    rows.len()
                );
                self.source_results = Some(SearchBatch {
                    stamp: LookupStamp::new(self.source_generation, self.raw.source_query.clone()),
                    rows,
                });
            }
            Err(error) => {
                self.source_search_note = format!("Bill search unavailable: {error}");
            }
        }
    }

    fn refresh_party_suggestions(&mut self) {
        self.party_generation = self.party_generation.saturating_add(1);
        self.party_results = None;
        if self.raw.source.is_some()
            || (self.raw.party_name.trim().is_empty() && self.raw.phone.trim().is_empty())
        {
            return;
        }
        let query = format!("{} {}", self.raw.party_name, self.raw.phone);
        if let Ok(rows) = self.reader.parties(&query) {
            self.party_results = Some(SearchBatch {
                stamp: LookupStamp::new(self.party_generation, self.party_key()),
                rows,
            });
        }
    }

    fn refresh_item_suggestions(&mut self) {
        self.item_generation = self.item_generation.saturating_add(1);
        self.item_results = None;
        if self.raw.source.is_some() {
            return;
        }
        let query = if self.raw.editor.barcode.trim().is_empty() {
            self.raw.editor.name.trim()
        } else {
            self.raw.editor.barcode.trim()
        };
        if query.is_empty() {
            return;
        }
        if let Ok(rows) = self.reader.items(query) {
            self.item_results = Some(SearchBatch {
                stamp: LookupStamp::new(self.item_generation, self.item_key()),
                rows,
            });
        }
    }

    fn party_key(&self) -> String {
        format!("{}\0{}", self.raw.party_name, self.raw.phone)
    }
    fn item_key(&self) -> String {
        format!("{}\0{}", self.raw.editor.name, self.raw.editor.barcode)
    }

    fn message(&mut self, result: Result<String, String>, cx: &mut Context<Self>) {
        match result {
            Ok(note) => {
                self.status = note;
                self.status_error = false;
            }
            Err(error) => {
                self.status = error;
                self.status_error = true;
            }
        }
        cx.notify();
    }

    fn request_change(
        &mut self,
        change: DraftChange,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let guard = change.requires_confirmation(&self.raw);
        let pending = PendingChange::new(&self.raw, change);
        if guard {
            self.pending = Some(pending);
            Ok(
                "Replacement is waiting for explicit confirmation. Keep draft / Escape cancels it."
                    .into(),
            )
        } else {
            self.finish_change(pending, cx)
        }
    }

    fn finish_change(
        &mut self,
        change: PendingChange,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        // Verify replacements before mutating anything; an unavailable/stale
        // source never clears the previous source/editor/lines.
        match &change.change {
            DraftChange::Source(Some(pin)) => {
                self.reader.pinned(self.raw.kind, pin)?;
            }
            DraftChange::Editor(raw, _) if raw.source.is_some() => {
                let source = self
                    .raw
                    .source
                    .as_ref()
                    .ok_or("Source is no longer selected.")?;
                self.reader
                    .pinned(self.raw.kind, source)?
                    .require_line(raw)?;
            }
            _ => {}
        }
        change.apply(&mut self.raw)?;
        self.inputs.display(&self.raw, cx);
        self.source_results = None;
        self.source_search_note =
            "Lookup results cleared after draft change. Search again to inspect completed sources."
                .into();
        self.party_results = None;
        self.item_results = None;
        self.source_generation += 1;
        self.party_generation += 1;
        self.item_generation += 1;
        self.journal.persist(&self.raw);
        self.refresh_on_activate(cx);
        Ok("Raw draft changed. No inventory, credit, refund or bill-payment effect.".into())
    }

    fn handle_action(&mut self, action: DraftAction, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_inputs(cx);
        if self.pending.is_some()
            && !matches!(action, DraftAction::ConfirmChange | DraftAction::KeepDraft)
        {
            self.message(
                Err("Resolve the pending replacement first, or keep the draft.".into()),
                cx,
            );
            return;
        }
        let focus_field_after = !matches!(
            &action,
            DraftAction::SearchSources
                | DraftAction::SearchParties
                | DraftAction::SearchItems
                | DraftAction::RefreshSource
                | DraftAction::New
        );
        let result = self.run_action(action, cx);
        self.message(result, cx);
        // Removed result/confirmation/editor buttons return focus to a field.
        // Surviving lookup controls keep native button focus for Tab/Shift-Tab.
        // Never move Enter/Space focus onto a newly mounted button.
        if focus_field_after && self.pending.is_none() {
            self.focus_initial(window, cx);
        }
    }

    fn run_action(
        &mut self,
        action: DraftAction,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        match action {
            DraftAction::New => self.request_change(DraftChange::Reset, cx),
            DraftAction::ConfirmChange => {
                let pending = self
                    .pending
                    .take()
                    .ok_or("No draft replacement is pending.")?;
                self.finish_change(pending, cx)
            }
            DraftAction::KeepDraft => {
                self.pending = None;
                Ok("Replacement cancelled. All entered fields and staged rows kept.".into())
            }
            DraftAction::SearchSources => {
                self.source_results = None;
                self.source_generation += 1;
                self.source_search_note = "No results retained for this search yet. A lookup error is shown in the status below; it never replaces the draft.".into();
                let (rows, examined) =
                    self.reader.sources(self.raw.kind, &self.raw.source_query)?;
                self.source_search_note = format!(
                    "{} completed source(s) found among {examined} latest matching saved rows (limit 24), all dates. Newer edited drafts are never used as source facts. Narrow the search if needed.",
                    rows.len()
                );
                self.source_results = Some(SearchBatch {
                    stamp: LookupStamp::new(self.source_generation, self.raw.source_query.clone()),
                    rows,
                });
                Ok("Source-number search finished. Select a completed revision explicitly; party/date distinguish duplicates.".into())
            }
            DraftAction::SelectSource(row, stamp) => {
                if !stamp.is_current(self.source_generation, &self.raw.source_query) {
                    return Err(
                        "Search changed; that source result is stale. Search again. Draft kept."
                            .into(),
                    );
                }
                self.reader.pinned(self.raw.kind, &row.facts.pin)?;
                self.request_change(DraftChange::Source(Some(row.facts.pin)), cx)
            }
            DraftAction::WithoutSource => self.request_change(DraftChange::Source(None), cx),
            DraftAction::RefreshSource => {
                self.refresh_on_activate(cx);
                match &self.source_error {
                    Some(error) => Err(error.clone()),
                    None => Ok("Pinned completed source rechecked locally. No quantity or price reservation was made.".into()),
                }
            }
            DraftAction::SearchParties => {
                self.party_results = None;
                self.party_generation += 1;
                let query = format!("{} {}", self.raw.party_name, self.raw.phone);
                let rows = self.reader.parties(&query)?;
                self.party_results = Some(SearchBatch {
                    stamp: LookupStamp::new(self.party_generation, self.party_key()),
                    rows,
                });
                Ok("Existing shared-party catalog searched by entered name/phone (12 max). Role eligibility is not validated in UI-1. No party was created.".into())
            }
            DraftAction::SelectParty(party, stamp) => {
                if self.raw.source.is_some()
                    || !stamp.is_current(self.party_generation, &self.party_key())
                {
                    return Err(
                        "Party search changed or a source was selected. Search again; draft kept."
                            .into(),
                    );
                }
                self.raw.party_name = party.name.clone();
                self.raw.phone = party.phone.clone();
                self.raw.party = Some(PartyLink {
                    id: party.party_id,
                    name: party.name,
                    phone: party.phone,
                });
                self.party_results = None;
                self.party_generation += 1;
                self.inputs.display(&self.raw, cx);
                self.journal.persist(&self.raw);
                Ok("Existing durable party explicitly selected for this raw draft. Financial/customer-role eligibility is still unvalidated.".into())
            }
            DraftAction::ClearParty => {
                self.raw.party = None;
                self.journal.persist(&self.raw);
                Ok("Durable party selection removed. Entered name/phone kept as raw text.".into())
            }
            DraftAction::SearchItems => {
                self.item_results = None;
                self.item_generation += 1;
                let query = if self.raw.editor.barcode.trim().is_empty() {
                    &self.raw.editor.name
                } else {
                    &self.raw.editor.barcode
                };
                let rows = self.reader.items(query)?;
                self.item_results = Some(SearchBatch {
                    stamp: LookupStamp::new(self.item_generation, self.item_key()),
                    rows,
                });
                Ok("Existing catalog searched by barcode when entered, otherwise item name (12 max). No price default was copied.".into())
            }
            DraftAction::SelectItem(item, stamp) => {
                if self.raw.source.is_some()
                    || !stamp.is_current(self.item_generation, &self.item_key())
                {
                    return Err(
                        "Item lookup changed or a source was selected. Search again; editor kept."
                            .into(),
                    );
                }
                let mut editor = self.raw.editor.clone();
                editor.name = item.name.clone();
                editor.barcode = item.barcode.clone();
                editor.item = Some(ItemLink {
                    id: item.item_id,
                    name: item.name,
                    barcode: item.barcode,
                });
                self.request_change(DraftChange::Editor(editor, self.raw.editing_line), cx)
            }
            DraftAction::SelectSourceLine(id) => {
                let pin = self
                    .raw
                    .source
                    .as_ref()
                    .ok_or("Select a completed source first.")?;
                let editor = self.reader.pinned(self.raw.kind, pin)?.editor_for(id)?;
                self.request_change(DraftChange::Editor(editor, None), cx)
            }
            DraftAction::StageLine => {
                if let Some(line_pin) = &self.raw.editor.source {
                    let pin = self
                        .raw
                        .sources
                        .iter()
                        .find(|pin| {
                            pin.document_id == line_pin.document_id
                                && pin.completed_revision == line_pin.completed_revision
                        })
                        .or(self.raw.source.as_ref())
                        .ok_or("The selected source identity is not retained; line kept.")?;
                    self.reader
                        .pinned(self.raw.kind, pin)?
                        .require_line(&self.raw.editor)?;
                }
                self.raw.stage_line()?;
                self.inputs.display(&self.raw, cx);
                self.item_results = None;
                self.item_generation += 1;
                self.journal.persist(&self.raw);
                Ok("Raw line staged only. Quantities/rates remain unvalidated; no stock or amount was calculated or posted.".into())
            }
            DraftAction::EditLine(id) => {
                let line = self
                    .raw
                    .lines
                    .iter()
                    .find(|line| line.id == id)
                    .ok_or("Staged row no longer exists; draft kept.")?;
                self.request_change(DraftChange::Editor(line.raw.clone(), Some(id)), cx)
            }
            DraftAction::RemoveLine(id) => self.request_change(DraftChange::RemoveLine(id), cx),
            DraftAction::ClearEditor => {
                self.request_change(DraftChange::Editor(RawLine::default(), None), cx)
            }
            DraftAction::ToggleCreditMode(itemized) => {
                self.request_change(DraftChange::CreditMode(itemized), cx)
            }
            DraftAction::AddCreditCharge => {
                let charge = CreditCharge {
                    id: self.raw.credit_charge_editing.unwrap_or_else(Uuid::new_v4),
                    description: self.raw.credit_charge_description.clone(),
                    amount: self.raw.credit_charge_amount.clone(),
                    gst: self.raw.credit_charge_gst.clone(),
                };
                if charge.description.trim().is_empty() {
                    return Err(
                        "Enter a charge description before adding the deduction row.".into(),
                    );
                }
                self.request_change(DraftChange::AddCreditCharge(charge), cx)
            }
            DraftAction::RemoveCreditCharge(id) => {
                self.request_change(DraftChange::RemoveCreditCharge(id), cx)
            }
            DraftAction::EditCreditCharge(id) => {
                let charge = self
                    .raw
                    .credit_charges
                    .iter()
                    .find(|charge| charge.id == id)
                    .ok_or("Charge row no longer exists; draft kept.")?
                    .clone();
                self.raw.credit_charge_editing = Some(id);
                self.raw.credit_charge_description = charge.description;
                self.raw.credit_charge_amount = charge.amount;
                self.raw.credit_charge_gst = charge.gst;
                self.inputs.display(&self.raw, cx);
                self.journal.persist(&self.raw);
                Ok("Charge row loaded into editable fields; save to replace it.".into())
            }
        }
    }

    fn visible_inputs(&self) -> Vec<Entity<TextInput>> {
        let mut fields = Vec::new();
        if self.raw.kind != DraftKind::CustomerCredit {
            fields.push(self.inputs.source_query.clone());
        }
        fields.push(self.inputs.date.clone());
        if self.raw.source.is_none() {
            fields.extend([self.inputs.party_name.clone(), self.inputs.phone.clone()]);
        }
        if self.raw.kind == DraftKind::PurchaseReturn {
            fields.push(self.inputs.supplier_reference.clone());
        }
        if self.raw.kind == DraftKind::CustomerCredit && !self.raw.credit_itemized {
            fields.push(self.inputs.credit_amount.clone());
        }
        if self.raw.kind == DraftKind::CustomerCredit {
            fields.extend([
                self.inputs.charge_description.clone(),
                self.inputs.charge_amount.clone(),
                self.inputs.charge_gst.clone(),
            ]);
        }
        fields.push(self.inputs.reason.clone());
        if self.raw.kind != DraftKind::CustomerCredit || self.raw.credit_itemized {
            if self.raw.source.is_none() || self.raw.editor.source.is_some() {
                fields.push(self.inputs.name.clone());
                if self.raw.source.is_none() {
                    fields.push(self.inputs.barcode.clone());
                }
                fields.extend([
                    self.inputs.rate.clone(),
                    self.inputs.discount_mode.clone(),
                    self.inputs.discount_value.clone(),
                    self.inputs.gst_mode.clone(),
                    self.inputs.cgst.clone(),
                    self.inputs.sgst.clone(),
                    self.inputs.igst.clone(),
                ]);
            }
            if self.raw.source.is_none() || self.raw.editor.source.is_some() {
                fields.extend([self.inputs.sellable.clone(), self.inputs.damaged.clone()]);
            }
        }
        fields
    }

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, _: &mut Context<Self>) {
        window.focus_next();
    }
    fn on_focus_prev(&mut self, _: &FocusPrev, window: &mut Window, _: &mut Context<Self>) {
        window.focus_prev();
    }

    fn on_next_field(&mut self, _: &NextField, window: &mut Window, cx: &mut Context<Self>) {
        let fields = self.visible_inputs();
        if let Some(index) = fields
            .iter()
            .position(|field| field.read(cx).handle().is_focused(window))
        {
            // Scanner Enter can only move to another text input, never a button.
            let next = (index + 1) % fields.len();
            window.focus(&fields[next].read(cx).handle());
        }
    }

    fn on_add_item(&mut self, _: &AddItem, window: &mut Window, cx: &mut Context<Self>) {
        if self.raw.kind != DraftKind::CustomerCredit || self.raw.credit_itemized {
            self.handle_action(DraftAction::StageLine, window, cx);
        }
    }

    fn on_focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_initial(window, cx);
    }

    fn on_dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        self.pending = None;
        self.source_results = None;
        self.party_results = None;
        self.item_results = None;
        self.message(
            Ok("Lookup / replacement closed; all raw fields and staged rows kept.".into()),
            cx,
        );
        self.focus_initial(window, cx);
    }
}

impl Render for ReturnEntryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_page(cx)
    }
}

#[cfg(test)]
mod boundary_tests {
    #[test]
    fn raw_ui_has_no_financial_or_numbering_dispatch_or_editor_access() {
        // Architecture guard over production files, not a claim of GUI testing.
        for source in [
            include_str!("return_entry/lookup.rs"),
            include_str!("return_entry/layout.rs"),
            include_str!("credit_notes.rs"),
        ] {
            for forbidden in [
                ".complete_sale_bill(",
                ".complete_purchase_bill(",
                ".issue_",
                ".apply_credit",
                ".reverse_",
                ".create_party(",
                ".create_catalog_item(",
                ".next_sale_number",
                "PurchaseEntryView",
                "SaleEntryView",
                "bind_keys(",
            ] {
                assert!(
                    !source.contains(forbidden),
                    "Forbidden dispatch seam: {forbidden}"
                );
            }
        }
        let source = include_str!("return_entry.rs");
        let production = source.split("#[cfg(test)]").next().unwrap();
        for forbidden in [
            ".complete_sale_bill(",
            ".complete_purchase_bill(",
            ".issue_",
            ".apply_credit",
            ".reverse_",
            ".create_party(",
            ".create_catalog_item(",
            ".next_sale_number",
            "PurchaseEntryView",
            "SaleEntryView",
            "bind_keys(",
        ] {
            assert!(
                !production.contains(forbidden),
                "Forbidden dispatch seam: {forbidden}"
            );
        }
    }
}
