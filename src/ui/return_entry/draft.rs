//! Raw UI state only. No commercial commands, numbering or inventory access.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use jainam_inventory::ui_drafts::DraftStore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub(crate) type SharedDraftStore = Rc<RefCell<DraftStore>>;

pub(super) const DRAFT_ONLY_NOTICE: &str =
    "Draft only — no stock, refund, credit or bill-payment effects";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DraftKind {
    PurchaseReturn,
    SalesReturn,
    CustomerCredit,
}

impl DraftKind {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::PurchaseReturn => "purchase-return:raw-session:v1",
            Self::SalesReturn => "sales-return:raw-session:v1",
            Self::CustomerCredit => "customer-credit:raw-session:v1",
        }
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::PurchaseReturn => "Purchase return",
            Self::SalesReturn => "Sales return",
            Self::CustomerCredit => "Credit notes",
        }
    }

    pub(super) fn party_label(self) -> &'static str {
        if self == Self::PurchaseReturn {
            "Supplier"
        } else {
            "Customer"
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PartyLink {
    pub id: Uuid,
    pub name: String,
    pub phone: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ItemLink {
    pub id: Uuid,
    pub name: String,
    pub barcode: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourcePin {
    pub document_id: Uuid,
    pub completed_revision: i64,
    pub number: String,
    pub bill_date: String,
    pub party_name: String,
    pub contact: String,
    pub party_id: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceLinePin {
    pub document_id: Uuid,
    pub completed_revision: i64,
    pub line_id: Uuid,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OriginalLineSnapshot {
    pub name: String,
    pub quantity: String,
    pub rate: String,
    pub discount_mode: String,
    pub discount_value: String,
    pub gst_mode: String,
    pub sgst: String,
    pub cgst: String,
    pub igst: String,
    pub bill_discount_mode: String,
    pub bill_discount_value: String,
    #[serde(default)]
    pub allocated_bill_discount: Option<String>,
    #[serde(default)]
    pub bill_discount_share_unavailable: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawLine {
    pub source: Option<SourceLinePin>,
    /// Frozen source facts remain separate from operator-editable overrides.
    #[serde(default)]
    pub original: Option<OriginalLineSnapshot>,
    pub item: Option<ItemLink>,
    pub name: String,
    pub barcode: String,
    pub sellable: String,
    pub damaged: String,
    pub rate: String,
    #[serde(default)]
    pub discount_mode: String,
    #[serde(default)]
    pub discount_value: String,
    #[serde(default)]
    pub gst_mode: String,
    #[serde(default)]
    pub sgst: String,
    #[serde(default)]
    pub cgst: String,
    #[serde(default)]
    pub igst: String,
}

impl RawLine {
    pub(super) fn has_work(&self) -> bool {
        self != &Self::default()
    }

    pub(super) fn invalidate_item_link(&mut self) {
        if self
            .item
            .as_ref()
            .is_some_and(|item| item.name != self.name || item.barcode != self.barcode)
        {
            self.item = None;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StagedLine {
    pub id: Uuid,
    pub raw: RawLine,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreditCharge {
    pub id: Uuid,
    pub description: String,
    pub amount: String,
    pub gst: String,
}

/// Financially invalid text is valid *raw draft* data. Only structural/version
/// problems make restoration fail; no number/date/quantity is normalized here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawDraft {
    pub version: u8,
    pub kind: DraftKind,
    pub source_query: String,
    pub date: String,
    pub party_name: String,
    pub phone: String,
    pub party: Option<PartyLink>,
    pub reason: String,
    pub supplier_reference: String,
    pub credit_amount: String,
    #[serde(default)]
    pub credit_itemized: bool,
    #[serde(default)]
    pub credit_charges: Vec<CreditCharge>,
    #[serde(default)]
    pub credit_charge_description: String,
    #[serde(default)]
    pub credit_charge_amount: String,
    #[serde(default)]
    pub credit_charge_gst: String,
    #[serde(default)]
    pub credit_charge_editing: Option<Uuid>,
    pub source: Option<SourcePin>,
    /// Sources are append-only within this workspace; rows retain their own
    /// source-line pins so bills and parties cannot be conflated.
    #[serde(default)]
    pub sources: Vec<SourcePin>,
    pub editor: RawLine,
    pub editing_line: Option<Uuid>,
    pub lines: Vec<StagedLine>,
}

impl RawDraft {
    pub(super) fn empty(kind: DraftKind) -> Self {
        Self {
            version: 2,
            kind,
            source_query: String::new(),
            date: String::new(),
            party_name: String::new(),
            phone: String::new(),
            party: None,
            reason: String::new(),
            supplier_reference: String::new(),
            credit_amount: String::new(),
            credit_itemized: false,
            credit_charges: Vec::new(),
            credit_charge_description: String::new(),
            credit_charge_amount: String::new(),
            credit_charge_gst: String::new(),
            credit_charge_editing: None,
            source: None,
            sources: Vec::new(),
            editor: RawLine::default(),
            editing_line: None,
            lines: Vec::new(),
        }
    }

    pub(super) fn has_work(&self) -> bool {
        let mut comparable = self.clone();
        // Searching alone is not a return and need not prompt on first selection.
        comparable.source_query.clear();
        comparable != Self::empty(self.kind)
    }

    pub(super) fn invalidate_party_link(&mut self) {
        if self
            .party
            .as_ref()
            .is_some_and(|party| party.name != self.party_name || party.phone != self.phone)
        {
            self.party = None;
        }
    }

    fn validate(&self, expected: DraftKind) -> Result<(), String> {
        if self.version != 2 || self.kind != expected {
            return Err("Unsupported draft version or wrong page namespace.".into());
        }
        if let Some(party) = &self.party {
            if party.id.is_nil() || party.name != self.party_name || party.phone != self.phone {
                return Err("Saved party link does not match its raw fields.".into());
            }
        }
        if let Some(source) = &self.source {
            if source.document_id.is_nil()
                || source.completed_revision <= 0
                || source.party_id.is_some_and(|id| id.is_nil())
            {
                return Err("Invalid saved completed-source identity.".into());
            }
        }
        let mut source_ids = HashSet::new();
        for source in &self.sources {
            if source.document_id.is_nil()
                || source.completed_revision <= 0
                || !source_ids.insert((source.document_id, source.completed_revision))
            {
                return Err(
                    "Invalid or duplicate source revision in this adjustment workspace.".into(),
                );
            }
        }
        if expected == DraftKind::CustomerCredit && self.source.is_some() {
            return Err("A standalone credit note cannot claim a source bill.".into());
        }
        if expected == DraftKind::CustomerCredit
            && !self.credit_itemized
            && (!self.lines.is_empty() || self.editor.has_work() || self.editing_line.is_some())
        {
            return Err("Amount-only credit note cannot contain hidden item rows.".into());
        }
        if expected != DraftKind::CustomerCredit
            && (self.credit_itemized
                || !self.credit_charges.is_empty()
                || self.credit_charge_editing.is_some())
        {
            return Err("Return drafts cannot contain customer-credit charges.".into());
        }
        let mut charge_ids = HashSet::new();
        if self
            .credit_charges
            .iter()
            .any(|charge| charge.id.is_nil() || !charge_ids.insert(charge.id))
        {
            return Err("Invalid or duplicate credit charge row identity.".into());
        }
        if self
            .credit_charge_editing
            .is_some_and(|id| !charge_ids.contains(&id))
        {
            return Err("Saved charge editor points to a missing charge row.".into());
        }
        let mut ids = HashSet::new();
        for line in &self.lines {
            if line.id.is_nil() || !ids.insert(line.id) {
                return Err("Invalid or duplicate staged-line identity.".into());
            }
        }
        if self.editing_line.is_some_and(|id| !ids.contains(&id)) {
            return Err("Saved line editor points to a missing staged row.".into());
        }
        for line in self
            .lines
            .iter()
            .map(|line| &line.raw)
            .chain([&self.editor])
        {
            if let Some(pin) = &line.source {
                if pin.line_id.is_nil()
                    || !(self.source.as_ref().is_some_and(|source| {
                        source.document_id == pin.document_id
                            && source.completed_revision == pin.completed_revision
                    }) || self.sources.iter().any(|source| {
                        source.document_id == pin.document_id
                            && source.completed_revision == pin.completed_revision
                    }))
                {
                    return Err("Saved line is not bound to the pinned completed source.".into());
                }
            } else if self.source.is_some() && line.has_work() {
                return Err("Linked-source draft contains an unlinked line.".into());
            }
            if let Some(item) = &line.item {
                if item.id.is_nil()
                    || (line.source.is_none()
                        && (item.name != line.name || item.barcode != line.barcode))
                {
                    return Err("Saved item link does not match its raw fields.".into());
                }
            }
        }
        Ok(())
    }

    pub(super) fn stage_line(&mut self) -> Result<(), String> {
        if self.kind == DraftKind::CustomerCredit && !self.credit_itemized {
            return Err("Switch to itemized credit-note mode before adding item rows.".into());
        }
        if self.editor.name.trim().is_empty() && self.editor.barcode.trim().is_empty() {
            return Err("Choose a source line or enter an item description first.".into());
        }
        if self.source.is_some() && self.editor.source.is_none() {
            return Err("Choose a verified line from the pinned completed revision first.".into());
        }
        if let Some(id) = self.editing_line {
            let row = self
                .lines
                .iter_mut()
                .find(|line| line.id == id)
                .ok_or("The staged row no longer exists; your entered text is kept.")?;
            row.raw = self.editor.clone();
        } else {
            self.lines.push(StagedLine {
                id: Uuid::new_v4(),
                raw: self.editor.clone(),
            });
        }
        self.editor = RawLine::default();
        self.editing_line = None;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DraftChange {
    Reset,
    Source(Option<SourcePin>),
    CreditParty {
        name: String,
        phone: String,
        party: Option<PartyLink>,
    },
    CreditMode(bool),
    AddCreditCharge(CreditCharge),
    RemoveCreditCharge(Uuid),
    Editor(RawLine, Option<Uuid>),
    RemoveLine(Uuid),
}

impl DraftChange {
    pub(super) fn requires_confirmation(&self, raw: &RawDraft) -> bool {
        match self {
            // A reset also discards search-only raw text. A source replacement
            // retains that query, so query-only lookup needs no discard prompt.
            Self::Reset => raw != &RawDraft::empty(raw.kind),
            Self::Source(_) | Self::CreditParty { .. } => raw.has_work(),
            Self::CreditMode(itemized) => {
                raw.kind == DraftKind::CustomerCredit
                    && *itemized != raw.credit_itemized
                    && if *itemized {
                        !raw.credit_amount.is_empty()
                    } else {
                        !raw.lines.is_empty() || raw.editor.has_work()
                    }
            }
            Self::AddCreditCharge(_) | Self::RemoveCreditCharge(_) => false,
            Self::Editor(_, _) => raw.editor.has_work() || raw.editing_line.is_some(),
            Self::RemoveLine(_) => true,
        }
    }

    pub(super) fn explanation(&self) -> &'static str {
        match self {
            Self::Reset => {
                "Start a new empty draft? This replaces this page's raw fields and staged lines. Other pages and bill editors are untouched."
            }
            Self::Source(_) => {
                "Add/select this completed source in the workspace? Existing staged rows from other bills/parties remain pinned; only the active line editor is replaced. No source bill is edited."
            }
            Self::CreditParty { .. } => {
                "Replace the customer on this credit-note draft with identity from the selected completed sale? Existing draft text will be kept unless you confirm. No bill or credit will be changed."
            }
            Self::CreditMode(true) => {
                "Switch to itemized credit-note mode? The entered amount will be cleared after confirmation; you can instead keep the current draft."
            }
            Self::CreditMode(false) => {
                "Switch to amount-only mode? Item rows will be cleared after confirmation; you can keep the current draft."
            }
            Self::AddCreditCharge(_) | Self::RemoveCreditCharge(_) => {
                "Update an unissued raw charge row?"
            }
            Self::Editor(_, _) => {
                "Replace the line editor? Its uncommitted text will be replaced. Existing staged rows stay unchanged."
            }
            Self::RemoveLine(_) => {
                "Remove this staged draft line and its active line editor, if editing it? No stock or financial facts are affected."
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PendingChange {
    before: RawDraft,
    pub change: DraftChange,
}

impl PendingChange {
    pub(super) fn new(raw: &RawDraft, change: DraftChange) -> Self {
        Self {
            before: raw.clone(),
            change,
        }
    }

    pub(super) fn apply(self, raw: &mut RawDraft) -> Result<(), String> {
        if &self.before != raw {
            return Err("Draft changed while confirmation was open. Nothing was replaced; review the change again.".into());
        }
        match self.change {
            DraftChange::Reset => *raw = RawDraft::empty(raw.kind),
            DraftChange::Source(source) => {
                if let Some(source) = source {
                    if !raw.sources.iter().any(|existing| {
                        existing.document_id == source.document_id
                            && existing.completed_revision == source.completed_revision
                    }) {
                        raw.sources.push(source.clone());
                    }
                    raw.source = Some(source);
                } else {
                    raw.source = None;
                }
                raw.editor = RawLine::default();
                raw.editing_line = None;
            }
            DraftChange::CreditParty { name, phone, party } => {
                raw.party_name = name;
                raw.phone = phone;
                raw.party = party;
            }
            DraftChange::CreditMode(itemized) => {
                raw.credit_itemized = itemized;
                if itemized {
                    raw.credit_amount.clear();
                } else {
                    raw.lines.clear();
                    raw.editor = RawLine::default();
                    raw.editing_line = None;
                }
            }
            DraftChange::AddCreditCharge(charge) => {
                if let Some(id) = raw.credit_charge_editing.take() {
                    raw.credit_charges.retain(|existing| existing.id != id);
                }
                raw.credit_charges.push(charge);
                raw.credit_charge_description.clear();
                raw.credit_charge_amount.clear();
                raw.credit_charge_gst.clear();
            }
            DraftChange::RemoveCreditCharge(id) => {
                raw.credit_charges.retain(|charge| charge.id != id);
                if raw.credit_charge_editing == Some(id) {
                    raw.credit_charge_editing = None;
                    raw.credit_charge_description.clear();
                    raw.credit_charge_amount.clear();
                    raw.credit_charge_gst.clear();
                }
            }
            DraftChange::Editor(editor, editing_line) => {
                raw.editor = editor;
                raw.editing_line = editing_line;
            }
            DraftChange::RemoveLine(id) => {
                raw.lines.retain(|line| line.id != id);
                if raw.editing_line == Some(id) {
                    raw.editing_line = None;
                    raw.editor = RawLine::default();
                }
            }
        }
        Ok(())
    }
}

/// Errors pause all further writes for this session. A corrupt/future payload or
/// stale revision is never replaced by an empty/default or subsequently typed draft.
pub(super) struct DraftJournal {
    store: Option<SharedDraftStore>,
    kind: DraftKind,
    revision: u64,
    last_saved: Option<Value>,
    pub paused: Option<String>,
    pub note: String,
}

impl DraftJournal {
    pub(super) fn new(kind: DraftKind, store: Option<SharedDraftStore>, detail: String) -> Self {
        Self {
            store,
            kind,
            revision: 0,
            last_saved: None,
            paused: None,
            note: detail,
        }
    }

    pub(super) fn restore(&mut self) -> RawDraft {
        let Some(store) = &self.store else {
            self.paused = Some(
                "UI draft store unavailable. Edits are memory-only and will not survive restart."
                    .into(),
            );
            return RawDraft::empty(self.kind);
        };
        let loaded = store.borrow().load(self.kind.key());
        match loaded {
            Ok(Some((revision, value))) => {
                let decoded = migrate_v1(value.clone(), self.kind).and_then(|value| {
                    serde_json::from_value::<RawDraft>(value)
                        .map_err(|error| format!("Draft payload could not be read: {error}"))
                        .and_then(|raw| {
                            raw.validate(self.kind)?;
                            Ok(raw)
                        })
                });
                match decoded {
                    Ok(raw) => {
                        self.revision = revision;
                        self.last_saved = Some(value);
                        self.note = format!("Restored raw draft · revision {revision}");
                        raw
                    }
                    Err(error) => {
                        self.pause(error);
                        RawDraft::empty(self.kind)
                    }
                }
            }
            Ok(None) => {
                self.note = "New raw draft · changes autosave locally".into();
                RawDraft::empty(self.kind)
            }
            Err(error) => {
                self.pause(error.to_string());
                RawDraft::empty(self.kind)
            }
        }
    }

    pub(super) fn persist(&mut self, raw: &RawDraft) {
        if self.paused.is_some() {
            return;
        }
        let value = match raw
            .validate(self.kind)
            .and_then(|()| serde_json::to_value(raw).map_err(|error| error.to_string()))
        {
            Ok(value) => value,
            Err(error) => {
                self.pause(error);
                return;
            }
        };
        if self.last_saved.as_ref() == Some(&value) {
            return;
        }
        let result = self.store.as_ref().map(|store| {
            store
                .borrow_mut()
                .save(self.kind.key(), self.revision, &value)
        });
        match result {
            Some(Ok(revision)) => {
                self.revision = revision;
                self.last_saved = Some(value);
                self.note = format!("Raw draft autosaved locally · revision {revision}");
            }
            Some(Err(error)) => self.pause(error.to_string()),
            None => self.pause("Draft store unavailable".into()),
        }
    }

    fn pause(&mut self, reason: String) {
        self.note = "Autosave paused — entered values are memory-only".into();
        self.paused = Some(format!(
            "{reason} Stored draft was not overwritten. Further writes are paused; preserve this window's text before reopening."
        ));
    }
}

fn migrate_v1(mut value: Value, expected: DraftKind) -> Result<Value, String> {
    let Some(object) = value.as_object_mut() else {
        return Err("Draft payload is not an object.".into());
    };
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .ok_or("Draft version is missing")?;
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .ok_or("Draft kind is missing")?;
    if kind
        != serde_json::to_value(expected)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .as_deref()
            .unwrap_or("")
    {
        return Err("Draft belongs to another page.".into());
    }
    if version == 1 {
        let source = object.get("source").cloned().unwrap_or(Value::Null);
        object.insert(
            "sources".into(),
            if source.is_null() {
                Value::Array(vec![])
            } else {
                Value::Array(vec![source])
            },
        );
        object.insert("version".into(), Value::from(2));
        for line in object
            .get_mut("lines")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter_map(|line| line.get_mut("raw"))
        {
            line.as_object_mut()
                .ok_or("Malformed v1 line")?
                .insert("original".into(), Value::Null);
            for key in [
                "discount_mode",
                "discount_value",
                "gst_mode",
                "sgst",
                "cgst",
                "igst",
            ] {
                line.as_object_mut()
                    .unwrap()
                    .insert(key.into(), Value::String(String::new()));
            }
        }
        if let Some(editor) = object.get_mut("editor").and_then(Value::as_object_mut) {
            editor.insert("original".into(), Value::Null);
            for key in [
                "discount_mode",
                "discount_value",
                "gst_mode",
                "sgst",
                "cgst",
                "igst",
            ] {
                editor.insert(key.into(), Value::String(String::new()));
            }
        }
    } else if version != 2 {
        return Err("Unsupported draft version.".into());
    }
    // The migration output is deliberately normalized only structurally. Raw
    // entered strings remain byte-for-byte unchanged; absent v2 fields receive
    // empty/null defaults so deny_unknown_fields can still protect corruption.
    if let Some(editor) = object.get_mut("editor").and_then(Value::as_object_mut) {
        editor.entry("original").or_insert(Value::Null);
        for key in [
            "discount_mode",
            "discount_value",
            "gst_mode",
            "sgst",
            "cgst",
            "igst",
        ] {
            editor.entry(key).or_insert(Value::String(String::new()));
        }
    }
    if let Some(lines) = object.get_mut("lines").and_then(Value::as_array_mut) {
        for staged in lines {
            let line = staged
                .get_mut("raw")
                .and_then(Value::as_object_mut)
                .ok_or("Malformed staged line")?;
            line.entry("original").or_insert(Value::Null);
            for key in [
                "discount_mode",
                "discount_value",
                "gst_mode",
                "sgst",
                "cgst",
                "igst",
            ] {
                line.entry(key).or_insert(Value::String(String::new()));
            }
        }
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credit_note_modes_guard_discarded_data_and_charge_rows_round_trip() {
        let mut raw = RawDraft::empty(DraftKind::CustomerCredit);
        raw.credit_amount = "175.00".into();
        let mode = DraftChange::CreditMode(true);
        assert!(mode.requires_confirmation(&raw));
        let before = raw.clone();
        drop(PendingChange::new(&raw, mode.clone()));
        assert_eq!(raw, before);
        PendingChange::new(&raw, mode).apply(&mut raw).unwrap();
        assert!(raw.credit_amount.is_empty());
        assert!(raw.credit_itemized);

        raw.editor.name = "Returned item".into();
        raw.editor.sellable = "2".into();
        raw.stage_line().unwrap();
        let back_to_amount = DraftChange::CreditMode(false);
        assert!(back_to_amount.requires_confirmation(&raw));
        PendingChange::new(&raw, back_to_amount)
            .apply(&mut raw)
            .unwrap();
        assert!(raw.lines.is_empty());
        assert!(!raw.credit_itemized);

        let charge = CreditCharge {
            id: Uuid::new_v4(),
            description: "Restocking fee".into(),
            amount: "20".into(),
            gst: "3.60".into(),
        };
        PendingChange::new(&raw, DraftChange::AddCreditCharge(charge.clone()))
            .apply(&mut raw)
            .unwrap();
        assert_eq!(raw.credit_charges, vec![charge]);
        raw.credit_charge_description = "Updated fee".into();
        raw.credit_charge_amount = "25".into();
        raw.credit_charge_gst = "4.50".into();
        let value = serde_json::to_value(raw.clone()).unwrap();
        let restored: RawDraft = serde_json::from_value(value).unwrap();
        assert_eq!(restored, raw);
        assert!(restored.validate(DraftKind::CustomerCredit).is_ok());
    }

    fn store() -> SharedDraftStore {
        Rc::new(RefCell::new(DraftStore::open(":memory:").unwrap()))
    }

    fn journal(kind: DraftKind, store: &SharedDraftStore) -> DraftJournal {
        DraftJournal::new(kind, Some(store.clone()), String::new())
    }

    #[test]
    fn separate_namespaces_round_trip_invalid_raw_without_normalizing() {
        let store = store();
        let old_purchase = serde_json::json!({"untouched": "existing purchase editor draft"});
        let old_sale = serde_json::json!({"untouched": "existing sale editor draft"});
        store
            .borrow_mut()
            .save("active-purchase", 0, &old_purchase)
            .unwrap();
        store
            .borrow_mut()
            .save("active-sale", 0, &old_sale)
            .unwrap();
        for (index, kind) in [
            DraftKind::PurchaseReturn,
            DraftKind::SalesReturn,
            DraftKind::CustomerCredit,
        ]
        .into_iter()
        .enumerate()
        {
            let mut journal = journal(kind, &store);
            let mut raw = journal.restore();
            raw.party_name = format!("typed only {index} नाम");
            raw.date = "not a date".into();
            raw.phone = "000-invalid-phone".into();
            raw.credit_amount = "-..invalid amount".into();
            raw.reason = "Keep whitespace  ".into();
            if kind != DraftKind::CustomerCredit {
                raw.editor.name = "Manual draft description, not a catalog item".into();
                raw.editor.sellable = "2..".into();
                raw.editor.damaged = "-five".into();
                raw.editor.rate = "not priced".into();
                raw.stage_line().unwrap();
            }
            journal.persist(&raw);
            assert!(journal.paused.is_none());
            assert_eq!(self::journal(kind, &store).restore(), raw);
            assert!(raw.party.is_none());
        }
        let purchase = journal(DraftKind::PurchaseReturn, &store).restore();
        let sale = journal(DraftKind::SalesReturn, &store).restore();
        assert_ne!(purchase.party_name, sale.party_name);
        let original_sale = store.borrow().load(DraftKind::SalesReturn.key()).unwrap();
        let mut purchase_journal = journal(DraftKind::PurchaseReturn, &store);
        let mut purchase = purchase_journal.restore();
        purchase.reason = "Only purchase changed".into();
        purchase_journal.persist(&purchase);
        assert_eq!(
            store.borrow().load(DraftKind::SalesReturn.key()).unwrap(),
            original_sale
        );
        assert_eq!(
            store.borrow().load("active-purchase").unwrap(),
            Some((1, old_purchase))
        );
        assert_eq!(
            store.borrow().load("active-sale").unwrap(),
            Some((1, old_sale))
        );
    }

    #[test]
    fn search_only_reset_is_guarded_but_source_selection_does_not_discard_query() {
        let mut raw = RawDraft::empty(DraftKind::PurchaseReturn);
        assert!(!DraftChange::Reset.requires_confirmation(&raw));
        raw.source_query = "scanner raw 0000123".into();
        assert!(DraftChange::Reset.requires_confirmation(&raw));
        assert!(!DraftChange::Source(None).requires_confirmation(&raw));
        let pending = PendingChange::new(&raw, DraftChange::Reset);
        drop(pending);
        assert_eq!(raw.source_query, "scanner raw 0000123");
        PendingChange::new(&raw, DraftChange::Source(None))
            .apply(&mut raw)
            .unwrap();
        assert_eq!(raw.source_query, "scanner raw 0000123");
    }

    #[test]
    fn cancellation_of_reset_or_source_replacement_keeps_all_fields() {
        let mut raw = RawDraft::empty(DraftKind::SalesReturn);
        raw.reason = "Unsaved staged raw text".into();
        raw.editor.name = "Book".into();
        raw.editor.damaged = "not a quantity".into();
        let before = raw.clone();
        let pending = PendingChange::new(&raw, DraftChange::Reset);
        drop(pending); // Keep draft / Escape: no mutation, not even a save.
        assert_eq!(raw, before);
        let pending = PendingChange::new(&raw, DraftChange::Source(None));
        drop(pending);
        assert_eq!(raw, before);
        PendingChange::new(&raw, DraftChange::Reset)
            .apply(&mut raw)
            .unwrap();
        assert_eq!(raw, RawDraft::empty(DraftKind::SalesReturn));
    }

    #[test]
    fn stale_confirmation_cannot_replace_newly_typed_text() {
        let mut raw = RawDraft::empty(DraftKind::PurchaseReturn);
        raw.reason = "first".into();
        let pending = PendingChange::new(&raw, DraftChange::Reset);
        raw.reason = "typed after opening confirmation".into();
        let newer = raw.clone();
        assert!(pending.apply(&mut raw).is_err());
        assert_eq!(raw, newer);
    }

    #[test]
    fn linked_draft_round_trip_preserves_pins_staging_and_cancelled_replacement() {
        let store = store();
        let mut journal = journal(DraftKind::SalesReturn, &store);
        let mut raw = journal.restore();
        let source = SourcePin {
            document_id: Uuid::new_v4(),
            completed_revision: 4,
            number: "frozen TEST".into(),
            bill_date: "entered historical date".into(),
            party_name: "Frozen walk-in".into(),
            contact: String::new(),
            party_id: None,
        };
        raw.source = Some(source.clone());
        raw.editor = RawLine {
            source: Some(SourceLinePin {
                document_id: source.document_id,
                completed_revision: source.completed_revision,
                line_id: Uuid::new_v4(),
            }),
            name: "Frozen item".into(),
            barcode: "0000123".into(),
            sellable: "-invalid..".into(),
            damaged: "also invalid".into(),
            ..RawLine::default()
        };
        raw.stage_line().unwrap();
        raw.editing_line = Some(raw.lines[0].id);
        raw.editor = raw.lines[0].raw.clone();
        raw.editor.sellable = "uncommitted raw edit".into();
        journal.persist(&raw);
        assert!(journal.paused.is_none());
        assert_eq!(self::journal(DraftKind::SalesReturn, &store).restore(), raw);
        let original = raw.clone();
        let replacement = PendingChange::new(&raw, DraftChange::Source(None));
        drop(replacement);
        assert_eq!(raw, original);
        PendingChange::new(&raw, DraftChange::Source(None))
            .apply(&mut raw)
            .unwrap();
        assert_eq!(raw.source, None);
        assert_eq!(
            raw.lines.len(),
            1,
            "switching lookup source must not discard staged rows"
        );
        assert!(!raw.editor.has_work());
        assert_eq!(original.lines[0].raw.sellable, "-invalid..");
    }

    #[test]
    fn mismatched_saved_source_line_pin_pauses_without_overwriting_payload() {
        let store = store();
        let mut raw = RawDraft::empty(DraftKind::PurchaseReturn);
        raw.editor.name = "orphaned line".into();
        raw.editor.source = Some(SourceLinePin {
            document_id: Uuid::new_v4(),
            completed_revision: 1,
            line_id: Uuid::new_v4(),
        });
        let payload = serde_json::to_value(raw).unwrap();
        store
            .borrow_mut()
            .save(DraftKind::PurchaseReturn.key(), 0, &payload)
            .unwrap();
        let mut journal = journal(DraftKind::PurchaseReturn, &store);
        let mut memory = journal.restore();
        assert!(journal.paused.is_some());
        memory.reason = "new raw memory-only edit".into();
        journal.persist(&memory);
        assert_eq!(
            store
                .borrow()
                .load(DraftKind::PurchaseReturn.key())
                .unwrap(),
            Some((1, payload))
        );
    }

    #[test]
    fn corrupt_future_and_wrong_namespace_payloads_are_never_overwritten() {
        for value in [
            serde_json::json!({"unexpected": "corrupt"}),
            {
                let mut raw = RawDraft::empty(DraftKind::SalesReturn);
                raw.version = 99;
                serde_json::to_value(raw).unwrap()
            },
            serde_json::to_value(RawDraft::empty(DraftKind::CustomerCredit)).unwrap(),
        ] {
            let store = store();
            let key = DraftKind::SalesReturn.key();
            store.borrow_mut().save(key, 0, &value).unwrap();
            let mut journal = journal(DraftKind::SalesReturn, &store);
            let mut raw = journal.restore();
            assert!(journal.paused.is_some());
            raw.reason = "Memory edits must not erase corrupt saved state".into();
            journal.persist(&raw);
            assert_eq!(store.borrow().load(key).unwrap(), Some((1, value)));
        }
    }

    #[test]
    fn stale_autosave_pauses_and_preserves_newer_draft() {
        let store = store();
        let mut first = journal(DraftKind::CustomerCredit, &store);
        let mut second = journal(DraftKind::CustomerCredit, &store);
        let mut raw = first.restore();
        second.restore();
        raw.reason = "newer durable text".into();
        first.persist(&raw);
        let expected = store
            .borrow()
            .load(DraftKind::CustomerCredit.key())
            .unwrap();
        let mut stale = RawDraft::empty(DraftKind::CustomerCredit);
        stale.reason = "stale writer".into();
        second.persist(&stale);
        assert!(second.paused.is_some());
        stale.reason = "further stale typing".into();
        second.persist(&stale);
        assert_eq!(
            store
                .borrow()
                .load(DraftKind::CustomerCredit.key())
                .unwrap(),
            expected
        );
    }

    #[test]
    fn typed_party_or_item_changes_drop_links_not_raw_text() {
        let mut raw = RawDraft::empty(DraftKind::SalesReturn);
        raw.party_name = "Selected customer".into();
        raw.phone = "0123".into();
        raw.party = Some(PartyLink {
            id: Uuid::new_v4(),
            name: raw.party_name.clone(),
            phone: raw.phone.clone(),
        });
        raw.party_name = "Typed different person".into();
        raw.invalidate_party_link();
        assert!(raw.party.is_none());
        assert_eq!(raw.party_name, "Typed different person");
        raw.editor.name = "Book".into();
        raw.editor.barcode = "0001".into();
        raw.editor.item = Some(ItemLink {
            id: Uuid::new_v4(),
            name: "Book".into(),
            barcode: "0001".into(),
        });
        raw.editor.barcode = "0002".into();
        raw.editor.invalidate_item_link();
        assert!(raw.editor.item.is_none());
        assert_eq!(raw.editor.barcode, "0002");
    }

    #[test]
    fn staged_edit_is_explicit_and_amount_only_note_has_no_lines() {
        let mut raw = RawDraft::empty(DraftKind::SalesReturn);
        raw.editor.name = "Book".into();
        raw.editor.sellable = "invalid but preserved".into();
        raw.stage_line().unwrap();
        let saved = raw.lines[0].clone();
        raw.editor = saved.raw.clone();
        raw.editing_line = Some(saved.id);
        raw.editor.sellable = "new raw text".into();
        assert_eq!(raw.lines[0], saved);
        PendingChange::new(&raw, DraftChange::Editor(RawLine::default(), None))
            .apply(&mut raw)
            .unwrap();
        assert_eq!(raw.lines[0], saved);
        let mut credit = RawDraft::empty(DraftKind::CustomerCredit);
        credit.editor.name = "not allowed".into();
        assert!(credit.stage_line().is_err());
        assert!(credit.lines.is_empty());
    }

    #[test]
    fn history_credit_prefill_uses_customer_only_and_keeps_an_existing_draft_guarded() {
        let mut raw = RawDraft::empty(DraftKind::CustomerCredit);
        raw.credit_amount = "125".into();
        let replacement = DraftChange::CreditParty {
            name: "Captured sale customer".into(),
            phone: "9000000000".into(),
            party: Some(PartyLink {
                id: Uuid::new_v4(),
                name: "Captured sale customer".into(),
                phone: "9000000000".into(),
            }),
        };
        assert!(replacement.requires_confirmation(&raw));
        let before = raw.clone();
        drop(PendingChange::new(&raw, replacement.clone()));
        assert_eq!(raw, before);
        PendingChange::new(&raw, replacement)
            .apply(&mut raw)
            .unwrap();
        assert_eq!(raw.credit_amount, "125");
        assert_eq!(raw.party_name, "Captured sale customer");
        assert_eq!(raw.phone, "9000000000");
        assert!(raw.source.is_none() && raw.lines.is_empty());
        assert!(raw.validate(DraftKind::CustomerCredit).is_ok());
    }

    #[test]
    fn v1_payload_migrates_without_changing_raw_text_or_original_blob() {
        let mut old = RawDraft::empty(DraftKind::SalesReturn);
        old.version = 1;
        old.reason = "  preserve malformed / raw  ".into();
        old.editor.name = "Frozen-ish name".into();
        let mut value = serde_json::to_value(old.clone()).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("sources");
        object.insert("version".into(), Value::from(1));
        object
            .get_mut("editor")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("original");
        for key in [
            "discount_mode",
            "discount_value",
            "gst_mode",
            "sgst",
            "cgst",
            "igst",
            "bill_discount_mode",
            "bill_discount_value",
        ] {
            object
                .get_mut("editor")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(key);
        }
        let migrated = migrate_v1(value, DraftKind::SalesReturn).unwrap();
        let restored: RawDraft = serde_json::from_value(migrated).unwrap();
        assert_eq!(restored.version, 2);
        assert_eq!(restored.reason, "  preserve malformed / raw  ");
        assert_eq!(restored.editor.name, "Frozen-ish name");
        assert_eq!(restored.editor.original, None);
        restored.validate(DraftKind::SalesReturn).unwrap();
    }

    #[test]
    fn appending_source_revisions_keeps_rows_and_party_identity_pins_distinct() {
        let mut raw = RawDraft::empty(DraftKind::PurchaseReturn);
        let mut first = SourcePin {
            document_id: Uuid::new_v4(),
            completed_revision: 2,
            number: "SUP-77".into(),
            bill_date: "2026-01-01".into(),
            party_name: "Same display".into(),
            contact: "".into(),
            party_id: Some(Uuid::new_v4()),
        };
        let first_row = RawLine {
            source: Some(SourceLinePin {
                document_id: first.document_id,
                completed_revision: 2,
                line_id: Uuid::new_v4(),
            }),
            original: Some(OriginalLineSnapshot {
                rate: "40".into(),
                ..OriginalLineSnapshot::default()
            }),
            name: "Item A override".into(),
            rate: "41".into(),
            ..RawLine::default()
        };
        raw.sources.push(first.clone());
        raw.source = Some(first.clone());
        raw.lines.push(StagedLine {
            id: Uuid::new_v4(),
            raw: first_row.clone(),
        });
        first.document_id = Uuid::new_v4();
        first.party_id = Some(Uuid::new_v4());
        first.number = "SUP-77".into();
        PendingChange::new(&raw, DraftChange::Source(Some(first.clone())))
            .apply(&mut raw)
            .unwrap();
        let mut second_row = first_row;
        second_row.source.as_mut().unwrap().document_id = first.document_id;
        second_row.source.as_mut().unwrap().line_id = Uuid::new_v4();
        second_row.original.as_mut().unwrap().rate = "90".into();
        second_row.rate = "88".into();
        raw.lines.push(StagedLine {
            id: Uuid::new_v4(),
            raw: second_row.clone(),
        });
        assert_eq!(raw.lines.len(), 2);
        assert_ne!(raw.lines[0].raw.source, raw.lines[1].raw.source);
        assert_ne!(raw.sources[0].party_id, raw.sources[1].party_id);
        assert_eq!(raw.lines[0].raw.rate, "41");
        assert_eq!(raw.lines[0].raw.original.as_ref().unwrap().rate, "40");
        assert_eq!(raw.lines[1].raw.rate, "88");
        raw.validate(DraftKind::PurchaseReturn).unwrap();
    }
}
