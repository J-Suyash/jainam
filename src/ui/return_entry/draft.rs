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
pub(super) struct RawLine {
    pub source: Option<SourceLinePin>,
    pub item: Option<ItemLink>,
    pub name: String,
    pub barcode: String,
    pub sellable: String,
    pub damaged: String,
    pub rate: String,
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
    pub source: Option<SourcePin>,
    pub editor: RawLine,
    pub editing_line: Option<Uuid>,
    pub lines: Vec<StagedLine>,
}

impl RawDraft {
    pub(super) fn empty(kind: DraftKind) -> Self {
        Self {
            version: 1,
            kind,
            source_query: String::new(),
            date: String::new(),
            party_name: String::new(),
            phone: String::new(),
            party: None,
            reason: String::new(),
            supplier_reference: String::new(),
            credit_amount: String::new(),
            source: None,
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
        if self.version != 1 || self.kind != expected {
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
        if expected == DraftKind::CustomerCredit
            && (self.source.is_some()
                || self.editor.has_work()
                || !self.lines.is_empty()
                || self.editing_line.is_some())
        {
            return Err("An amount-only note draft cannot contain stock lines.".into());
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
                    || !self.source.as_ref().is_some_and(|source| {
                        source.document_id == pin.document_id
                            && source.completed_revision == pin.completed_revision
                    })
                {
                    return Err("Saved line is not bound to the pinned completed source.".into());
                }
            } else if self.source.is_some() && line.has_work() {
                return Err("Linked-source draft contains an unlinked line.".into());
            }
            if let Some(item) = &line.item {
                if item.id.is_nil() || item.name != line.name || item.barcode != line.barcode {
                    return Err("Saved item link does not match its raw fields.".into());
                }
            }
        }
        Ok(())
    }

    pub(super) fn stage_line(&mut self) -> Result<(), String> {
        if self.kind == DraftKind::CustomerCredit {
            return Err("Amount-only notes have no stock lines.".into());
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
                "Change source? Staged lines and the line editor will be cleared; other entered text stays. No source bill is edited."
            }
            Self::CreditParty { .. } => {
                "Replace the customer on this credit-note draft with identity from the selected completed sale? Existing draft text will be kept unless you confirm. No bill or credit will be changed."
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
                raw.source = source;
                raw.lines.clear();
                raw.editor = RawLine::default();
                raw.editing_line = None;
            }
            DraftChange::CreditParty { name, phone, party } => {
                raw.party_name = name;
                raw.phone = phone;
                raw.party = party;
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
                let decoded = serde_json::from_value::<RawDraft>(value.clone())
                    .map_err(|error| format!("Draft payload could not be read: {error}"))
                    .and_then(|raw| {
                        raw.validate(self.kind)?;
                        Ok(raw)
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(raw.source.is_none() && raw.lines.is_empty() && !raw.editor.has_work());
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
}
