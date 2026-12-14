//! Read-only combined transaction History page (Phase 7).
//!
//! One newest-first list of purchase and sale bills backed entirely by
//! [`LocalStore::search_history`]. It renders exactly the persisted
//! [`HistoryRow`] fields — kind, number, live party name, bill date, binary
//! history status, current revision total, and the paid/balance frozen on the
//! current completed revision — plus the implicit built-in "All" tab and the
//! user-defined tabs persisted by the `history_tabs` CRUD.
//!
//! # Filter / tab model (chosen deliberately)
//!
//! * The built-in **All** tab is rendered from [`HistoryFilter::default`] and
//!   is never stored or deletable.
//! * Selecting a stored tab loads that tab's saved filter into the controls and
//!   immediately queries with it. Switching tabs therefore discards staged
//!   edits — the tab is the source of truth on switch.
//! * Edits to the controls are **staged**: the list refreshes only on **Apply
//!   filter**, on **Save filter to tab**, on tab switch, and when the page is
//!   re-activated. One exception is the sale fiscal-period chip row: selecting
//!   a period (or its All) applies the visible filter immediately so the period
//!   constraint takes effect through the same `search_history` path. This is
//!   the simplest coherent model: there is exactly one *applied* filter driving
//!   the current rows ([`HistoryView::applied`]), and the visible controls may
//!   be ahead of it.
//! * **Save filter to tab** applies the visible controls first (validating the
//!   date bounds) and then persists that exact filter through
//!   [`LocalStore::update_history_tab_filter`]. The All tab has nothing to
//!   persist.
//! * A tab read back with a `parse_warning` is shown with a visible marker and
//!   the full warning banner; its fallback `All` filter is what drives the
//!   list, exactly as the storage contract says.
//!
//! # Pagination
//!
//! The first page loads on install and on every page activation so newly
//! completed bills appear. Scrolling near the end fetches the next page with
//! `offset = rows.len()` and one extra row to detect whether another page
//! exists, mirroring the saved-bill search pattern.
//!
//! # Page open
//!
//! A row click asks the shell to switch pages and load the document. The shell
//! installs that callback with [`HistoryView::set_open_document_handler`]; the
//! entry pages keep their own dirty-draft guard, so opening never silently
//! discards unposted work.
//!
//! No action is bound here. Ordinary typing and scanner input remain native
//! text input; only Tab / Shift-Tab re-use the shared focus actions.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, Render, ScrollHandle, ScrollWheelEvent,
    SharedString, Stateful, Window, div, prelude::*, px,
};
use jainam_inventory::pricing;
use jainam_inventory::purchase_date as date;
use jainam_inventory::purchase_document::parse_canonical;
use jainam_inventory::sale_number::{fiscal_year_label, quarter_label};
use jainam_inventory::storage::{
    HistoryDocumentKind, HistoryFilter, HistoryKindFilter, HistoryRow, HistoryStatusFilter,
    HistoryTab, LocalStore, SalePeriod,
};
use uuid::Uuid;

use super::bill_actions::{FocusNext, FocusPrev};
use super::return_entry::DraftKind;
use super::text_input::TextInput;
use super::theme;

/// Rows fetched per page. One extra row is requested to detect a next page.
const PAGE_SIZE: usize = 50;
/// Fetch the next page when the user is this close to the loaded end.
const PREFETCH_ROWS: usize = 10;

type OpenDocumentHandler =
    Rc<dyn Fn(HistoryDocumentKind, Uuid, &mut Window, &mut Context<HistoryView>)>;
type AdjustmentHandler = Rc<dyn Fn(DraftKind, Uuid, i64, &mut Window, &mut Context<HistoryView>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusKind {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryAction {
    AddTab,
    RenameTab,
    DeleteTab,
    MoveLeft,
    MoveRight,
    ApplyFilter,
    SaveFilter,
    Refresh,
}

impl HistoryAction {
    fn key(self) -> &'static str {
        match self {
            Self::AddTab => "add-tab",
            Self::RenameTab => "rename-tab",
            Self::DeleteTab => "delete-tab",
            Self::MoveLeft => "move-left",
            Self::MoveRight => "move-right",
            Self::ApplyFilter => "apply-filter",
            Self::SaveFilter => "save-filter",
            Self::Refresh => "refresh",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FilterChoice {
    Kind(HistoryKindFilter),
    Status(HistoryStatusFilter),
    /// `Some(method)` selects one payment method; `None` is "any method".
    PaymentMethod(Option<String>),
    /// `Some(period)` selects one sale fiscal year + internal quarter; `None`
    /// clears both period fields ("any period").
    SalePeriod(Option<SalePeriod>),
}

impl FilterChoice {
    fn key(&self) -> String {
        match self {
            Self::Kind(HistoryKindFilter::All) => "kind-all".to_string(),
            Self::Kind(HistoryKindFilter::Purchase) => "kind-purchase".to_string(),
            Self::Kind(HistoryKindFilter::Sale) => "kind-sale".to_string(),
            Self::Status(HistoryStatusFilter::All) => "status-all".to_string(),
            Self::Status(HistoryStatusFilter::Draft) => "status-draft".to_string(),
            Self::Status(HistoryStatusFilter::Completed) => "status-completed".to_string(),
            Self::PaymentMethod(None) => "payment-all".to_string(),
            Self::PaymentMethod(Some(method)) => {
                format!("payment-{}", method.trim().to_ascii_lowercase())
            }
            Self::SalePeriod(None) => "period-all".to_string(),
            Self::SalePeriod(Some(period)) => {
                format!("period-{}-{}", period.fiscal_year_start, period.quarter)
            }
        }
    }
}

/// Payment methods the filter always offers, even before any bill has recorded
/// them. These are the stored `method` keys the purchase/sale entry pages write
/// (`cash`, `upi`, `bank`); any other stored method is appended from the
/// database by [`merged_payment_methods`].
const BASE_PAYMENT_METHODS: [&str; 3] = ["cash", "upi", "bank"];

/// Build the ordered payment-method choices: the base Cash/UPI/Bank set first,
/// then every stored method that is not already represented (case-insensitive).
fn merged_payment_methods(stored: &[String]) -> Vec<String> {
    let mut methods: Vec<String> = BASE_PAYMENT_METHODS
        .iter()
        .map(|method| (*method).to_string())
        .collect();
    for raw in stored {
        let raw = raw.trim();
        if raw.is_empty()
            || methods
                .iter()
                .any(|method| method.eq_ignore_ascii_case(raw))
        {
            continue;
        }
        methods.push(raw.to_string());
    }
    methods
}

/// Human label for a stored method key. Known keys are canonicalised (so
/// `cash` shows as "Cash", `upi` as "UPI"); anything else is shown as stored.
fn method_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cash" => "Cash".to_string(),
        "upi" => "UPI".to_string(),
        "bank" => "Bank".to_string(),
        "card" => "Card".to_string(),
        "other" => "Other".to_string(),
        _ => raw.trim().to_string(),
    }
}

/// Filter label for one sale fiscal period, for example `25-26 · Q1`.
///
/// The quarter here is internal filtering metadata only. It is deliberately
/// never fed back into a sale-number string or any invoice text.
fn period_label(period: SalePeriod) -> String {
    format!(
        "{} · {}",
        fiscal_year_label(period.fiscal_year_start),
        quarter_label(period.quarter)
    )
}

/// Insertion index that keeps `periods` ordered by fiscal year descending and
/// quarter ascending, matching [`LocalStore::history_sale_periods`]. `None`
/// means append, which is also correct for an empty list.
fn period_insert_position(periods: &[SalePeriod], period: SalePeriod) -> Option<usize> {
    periods.iter().position(|known| {
        known.fiscal_year_start < period.fiscal_year_start
            || (known.fiscal_year_start == period.fiscal_year_start
                && known.quarter > period.quarter)
    })
}

/// Read-only History page entity.
pub struct HistoryView {
    local_store: Option<LocalStore>,
    /// Stored tabs in dense position order; the implicit All tab is not here.
    tabs: Vec<HistoryTab>,
    /// `None` is the built-in All tab.
    active_tab: Option<Uuid>,
    kind: HistoryKindFilter,
    status: HistoryStatusFilter,
    /// Staged payment-method choice; `None` is "any method".
    payment_method: Option<String>,
    /// Methods offered by the filter: the base set merged with the methods this
    /// database has actually recorded.
    payment_methods: Vec<String>,
    /// Staged sale fiscal-period choice; `None` is "any period".
    fiscal_year_start: Option<i32>,
    quarter: Option<u8>,
    /// Fiscal periods that exist on sale documents, newest first as returned by
    /// [`LocalStore::history_sale_periods`].
    sale_periods: Vec<SalePeriod>,
    from: Entity<TextInput>,
    to: Entity<TextInput>,
    query: Entity<TextInput>,
    label: Entity<TextInput>,
    /// The single filter currently driving `rows` and pagination.
    applied: HistoryFilter,
    rows: Vec<HistoryRow>,
    has_more: bool,
    load_scheduled: bool,
    scroll: ScrollHandle,
    status_text: String,
    status_kind: StatusKind,
    open_document: Option<OpenDocumentHandler>,
    adjustment_handler: Option<AdjustmentHandler>,
    query_generation: u64,
    observed_query: String,
    suggestions_open: bool,
}

impl HistoryView {
    pub fn new(local_store: Option<LocalStore>, cx: &mut Context<Self>) -> Self {
        Self {
            local_store,
            tabs: Vec::new(),
            active_tab: None,
            kind: HistoryKindFilter::All,
            status: HistoryStatusFilter::All,
            payment_method: None,
            payment_methods: merged_payment_methods(&[]),
            fiscal_year_start: None,
            quarter: None,
            sale_periods: Vec::new(),
            from: text_input(cx, "dd/mm/yyyy"),
            to: text_input(cx, "dd/mm/yyyy"),
            query: text_input(cx, "Bill number or party"),
            label: text_input(cx, "Tab label"),
            applied: HistoryFilter::default(),
            rows: Vec::new(),
            has_more: false,
            load_scheduled: false,
            scroll: ScrollHandle::new(),
            status_text:
                "History is a read-only view over saved purchase and sale documents. Nothing is edited or posted here."
                    .to_string(),
            status_kind: StatusKind::Info,
            open_document: None,
            adjustment_handler: None,
            query_generation: 0,
            observed_query: String::new(),
            suggestions_open: false,
        }
    }

    /// Read the stored tabs and load the All tab's first page. Called once by
    /// the shell after the entity exists. Activation refreshes both again.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        cx.observe(&self.query, |this, _, cx| this.refresh_live_query(cx))
            .detach();
        if let Err(message) = self.reload_tabs() {
            self.set_status(message, StatusKind::Warning);
        }
        self.reload_payment_methods();
        self.reload_sale_periods();
        self.select_tab(None, cx);
    }

    /// Reload stored tabs and the first page of the current applied filter.
    /// Called whenever the History page becomes active so newly completed bills
    /// appear; staged control edits are not applied here.
    pub fn refresh_on_activate(&mut self, cx: &mut Context<Self>) {
        let previous_tab = self.active_tab;
        if let Err(message) = self.reload_tabs() {
            self.set_status(message, StatusKind::Warning);
        }
        self.reload_payment_methods();
        self.reload_sale_periods();
        // Keep a staged or applied period visible even if the re-read list no
        // longer contains it (for example after another process removed every
        // sale in that period); the filter itself is unchanged.
        self.remember_sale_period(self.fiscal_year_start, self.quarter);
        self.remember_sale_period(self.applied.fiscal_year_start, self.applied.quarter);
        if previous_tab.is_some() && self.active_tab.is_none() {
            // The selected stored tab disappeared (deleted elsewhere): fall
            // back to the built-in All filter instead of keeping its filter.
            self.select_tab(None, cx);
            return;
        }
        match self.refresh_rows(cx) {
            Ok(()) => self.set_status(
                format!(
                    "History refreshed · {} row(s) loaded{}.",
                    self.rows.len(),
                    if self.has_more {
                        " · more available below"
                    } else {
                        ""
                    }
                ),
                StatusKind::Info,
            ),
            Err(message) => self.set_status(message, StatusKind::Error),
        }
        cx.notify();
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.query.read(cx).handle());
    }

    /// Install the shell's cross-page open callback. The shell calls this once;
    /// a missing handler leaves row clicks inert with a visible explanation.
    pub fn set_open_document_handler(&mut self, handler: OpenDocumentHandler) {
        self.open_document = Some(handler);
    }

    /// Install the shell-owned adjustment-draft callback. This page supplies
    /// only the selected completed revision; it never posts or mutates bills.
    pub(crate) fn set_adjustment_handler(&mut self, handler: AdjustmentHandler) {
        self.adjustment_handler = Some(handler);
    }

    fn set_status(&mut self, text: impl Into<String>, kind: StatusKind) {
        self.status_text = text.into();
        self.status_kind = kind;
    }

    fn active_tab_record(&self) -> Option<&HistoryTab> {
        let id = self.active_tab?;
        self.tabs.iter().find(|tab| tab.id == id)
    }

    /// Merge the base Cash/UPI/Bank set with the methods this database has
    /// recorded. A database read failure simply leaves the base set in place;
    /// the method filter is a convenience, not a correctness gate.
    fn reload_payment_methods(&mut self) {
        let stored = self
            .local_store
            .as_ref()
            .and_then(|store| store.history_payment_methods().ok())
            .unwrap_or_default();
        self.payment_methods = merged_payment_methods(&stored);
    }

    /// Read the fiscal periods that exist on sale documents. A database read
    /// failure simply leaves the choice list empty ("All" only); the period
    /// filter is a convenience, not a correctness gate.
    fn reload_sale_periods(&mut self) {
        self.sale_periods = self
            .local_store
            .as_ref()
            .and_then(|store| store.history_sale_periods().ok())
            .unwrap_or_default();
    }

    /// Ensure a period carried by a stored tab remains selectable even when no
    /// sale document currently carries it. Kept newest-first like the query
    /// result so the rendering order stays stable.
    fn remember_sale_period(&mut self, year: Option<i32>, quarter: Option<u8>) {
        let (Some(year), Some(quarter)) = (year, quarter) else {
            return;
        };
        if !(1..=4).contains(&quarter)
            || self
                .sale_periods
                .iter()
                .any(|period| period.fiscal_year_start == year && period.quarter == quarter)
        {
            return;
        }
        let period = SalePeriod {
            fiscal_year_start: year,
            quarter,
        };
        let position =
            period_insert_position(&self.sale_periods, period).unwrap_or(self.sale_periods.len());
        self.sale_periods.insert(position, period);
    }

    fn reload_tabs(&mut self) -> Result<(), String> {
        let Some(store) = self.local_store.as_ref() else {
            self.tabs.clear();
            self.active_tab = None;
            return Err(
                "The local inventory database is unavailable, so saved history tabs cannot be read."
                    .to_string(),
            );
        };
        let tabs = store
            .list_history_tabs()
            .map_err(|error| format!("Could not read saved history tabs: {error}"))?;
        self.tabs = tabs;
        if let Some(id) = self.active_tab {
            if !self.tabs.iter().any(|tab| tab.id == id) {
                self.active_tab = None;
            }
        }
        Ok(())
    }

    fn load_filter_into_controls(&mut self, filter: &HistoryFilter, cx: &mut Context<Self>) {
        self.kind = filter.kind;
        self.status = filter.status;
        self.payment_method = filter
            .payment_method
            .as_deref()
            .map(str::trim)
            .filter(|method| !method.is_empty())
            .map(str::to_owned);
        // A stored method that is not in the current choice list is added so
        // the active tab still round-trips visibly instead of silently
        // dropping its filter.
        if let Some(method) = self.payment_method.clone() {
            if !self
                .payment_methods
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&method))
            {
                self.payment_methods.push(method);
            }
        }
        self.fiscal_year_start = filter.fiscal_year_start;
        self.quarter = filter.quarter.filter(|quarter| (1..=4).contains(quarter));
        self.remember_sale_period(self.fiscal_year_start, self.quarter);
        let from = filter
            .from_date
            .as_deref()
            .map(date::display_for_raw)
            .unwrap_or_default();
        let to = filter
            .to_date
            .as_deref()
            .map(date::display_for_raw)
            .unwrap_or_default();
        let query = filter.query.clone().unwrap_or_default();
        self.observed_query = query.trim().to_string();
        self.suggestions_open = false;
        self.from
            .update(cx, |input, cx| input.set_content(from, cx));
        self.to.update(cx, |input, cx| input.set_content(to, cx));
        self.query
            .update(cx, |input, cx| input.set_content(query, cx));
    }

    fn select_tab(&mut self, tab_id: Option<Uuid>, cx: &mut Context<Self>) {
        let tab = tab_id.and_then(|id| self.tabs.iter().find(|tab| tab.id == id).cloned());
        self.active_tab = tab.as_ref().map(|tab| tab.id);
        let filter = tab
            .as_ref()
            .map(|tab| tab.filter.clone())
            .unwrap_or_default();
        let label = tab.as_ref().map(|tab| tab.label.clone());
        let warning = tab.as_ref().and_then(|tab| tab.parse_warning.clone());
        self.load_filter_into_controls(&filter, cx);
        if let Some(label) = label {
            self.label
                .update(cx, |input, cx| input.set_content(label, cx));
        } else {
            self.label.update(cx, |input, cx| input.clear(cx));
        }
        self.applied = filter;
        match self.refresh_rows(cx) {
            Ok(()) => {
                if let Some(warning) = warning {
                    self.set_status(
                        format!(
                            "Saved tab filter could not be read and the All filter is in use: {warning}"
                        ),
                        StatusKind::Warning,
                    );
                } else {
                    self.set_status(
                        format!(
                            "Showing {} row(s) for {}.",
                            self.rows.len(),
                            if self.active_tab.is_some() {
                                "the selected tab"
                            } else {
                                "the built-in All tab"
                            }
                        ),
                        StatusKind::Info,
                    );
                }
            }
            Err(message) => self.set_status(message, StatusKind::Error),
        }
        cx.notify();
    }

    fn refresh_rows(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.query_generation = self.query_generation.wrapping_add(1);
        self.rows.clear();
        self.has_more = false;
        self.scroll.scroll_to_item(0);
        let result = self.load_page(0);
        cx.notify();
        result
    }

    fn load_page(&mut self, offset: usize) -> Result<(), String> {
        let result = self
            .local_store
            .as_ref()
            .ok_or_else(|| {
                "The local inventory database is unavailable, so history cannot be searched."
                    .to_string()
            })?
            .search_history(&self.applied, offset, PAGE_SIZE + 1);
        let mut page = result.map_err(|error| format!("History search failed: {error}"))?;
        self.has_more = page.len() > PAGE_SIZE;
        page.truncate(PAGE_SIZE);
        if offset == 0 {
            self.rows = page;
        } else {
            self.rows.extend(page);
        }
        Ok(())
    }

    fn load_next_page(&mut self, cx: &mut Context<Self>) {
        if !self.has_more {
            return;
        }
        let offset = self.rows.len();
        if offset == 0 {
            return;
        }
        if let Err(message) = self.load_page(offset) {
            self.has_more = false;
            self.set_status(message, StatusKind::Error);
        }
        cx.notify();
    }

    /// Wheel handler: schedule one append when the viewport reaches the end.
    /// The 40 ms coalescing timer mirrors the saved-bill search popup.
    fn on_scroll(&mut self, cx: &mut Context<Self>) {
        if !self.has_more || self.load_scheduled {
            return;
        }
        self.load_scheduled = true;
        let generation = self.query_generation;
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(40))
                .await;
            weak.update(cx, |this, cx| {
                this.load_scheduled = false;
                if this.query_generation != generation {
                    return;
                }
                if !this.has_more || this.rows.is_empty() {
                    return;
                }
                let bottom = this.scroll.bottom_item();
                if bottom + PREFETCH_ROWS >= this.rows.len() {
                    this.load_next_page(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn refresh_live_query(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).content().trim().to_string();
        // TextInput also notifies for caret/selection edits. Do not turn those
        // into database queries or pagination resets.
        if self.observed_query == query {
            return;
        }
        self.observed_query = query.clone();
        self.suggestions_open = !query.is_empty();
        self.applied.query = (!query.is_empty()).then_some(query);
        match self.refresh_rows(cx) {
            Ok(()) => self.set_status(
                format!("{} matching bill(s).", self.rows.len()),
                StatusKind::Info,
            ),
            Err(message) => self.set_status(message, StatusKind::Error),
        }
        cx.notify();
    }

    fn build_filter(&self, cx: &Context<Self>) -> Result<HistoryFilter, String> {
        let from_raw = self.from.read(cx).content().trim().to_string();
        let to_raw = self.to.read(cx).content().trim().to_string();
        let from = date::normalize(&from_raw).map_err(|error| format!("From date: {error}"))?;
        let to = date::normalize(&to_raw).map_err(|error| format!("To date: {error}"))?;
        if let (Some(from), Some(to)) = (from.as_deref(), to.as_deref()) {
            if day_key(from) > day_key(to) {
                return Err(
                    "From date is after To date. Swap them or clear one before applying."
                        .to_string(),
                );
            }
        }
        let query = self.query.read(cx).content().trim().to_string();
        Ok(HistoryFilter {
            kind: self.kind,
            status: self.status,
            from_date: from,
            to_date: to,
            query: (!query.is_empty()).then_some(query),
            payment_method: self.payment_method.clone(),
            fiscal_year_start: self.fiscal_year_start,
            quarter: self.quarter,
        })
    }

    fn choose(&mut self, choice: FilterChoice, cx: &mut Context<Self>) {
        match choice {
            FilterChoice::Kind(kind) => self.kind = kind,
            FilterChoice::Status(status) => self.status = status,
            FilterChoice::PaymentMethod(method) => self.payment_method = method,
            FilterChoice::SalePeriod(period) => {
                self.fiscal_year_start = period.map(|period| period.fiscal_year_start);
                self.quarter = period.map(|period| period.quarter);
                // A fiscal period is a whole-list constraint, so selecting one
                // (or All) applies the visible filter immediately through the
                // same `search_history` path as the Apply button. Kind/status
                // and payment chips stay staged as documented.
                self.apply_filter_action(cx);
                cx.notify();
                return;
            }
        }
        cx.notify();
    }

    fn handle_action(&mut self, action: HistoryAction, cx: &mut Context<Self>) {
        match action {
            HistoryAction::AddTab => self.add_tab(cx),
            HistoryAction::RenameTab => self.rename_active_tab(cx),
            HistoryAction::DeleteTab => self.delete_active_tab(cx),
            HistoryAction::MoveLeft => self.move_active_tab(-1, cx),
            HistoryAction::MoveRight => self.move_active_tab(1, cx),
            HistoryAction::ApplyFilter => self.apply_filter_action(cx),
            HistoryAction::SaveFilter => self.save_filter_action(cx),
            HistoryAction::Refresh => self.refresh_on_activate(cx),
        }
        cx.notify();
    }

    fn add_tab(&mut self, cx: &mut Context<Self>) {
        let label = self.label.read(cx).content().trim().to_string();
        if label.is_empty() {
            self.set_status(
                "Type a label in the tab label field before adding a tab.",
                StatusKind::Warning,
            );
            return;
        }
        // The new tab starts from the filter currently driving the list, which
        // may be the built-in All filter or an unsaved transient filter.
        let filter = self.applied.clone();
        let Some(store) = self.local_store.as_mut() else {
            self.set_status(
                "The local inventory database is unavailable, so a tab cannot be saved.",
                StatusKind::Error,
            );
            return;
        };
        match store.create_history_tab(&label, filter) {
            Ok(tab) => {
                let id = tab.id;
                if let Err(message) = self.reload_tabs() {
                    self.set_status(message, StatusKind::Warning);
                }
                self.label.update(cx, |input, cx| input.clear(cx));
                self.select_tab(Some(id), cx);
                self.set_status(
                    format!("History tab \"{label}\" added from the applied filter."),
                    StatusKind::Info,
                );
            }
            Err(error) => self.set_status(
                format!("Could not add the history tab: {error}"),
                StatusKind::Error,
            ),
        }
    }

    fn rename_active_tab(&mut self, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_tab else {
            self.set_status(
                "The built-in All tab cannot be renamed. Select a saved tab first.",
                StatusKind::Warning,
            );
            return;
        };
        let label = self.label.read(cx).content().trim().to_string();
        if label.is_empty() {
            self.set_status(
                "Type the new label in the tab label field before renaming.",
                StatusKind::Warning,
            );
            return;
        }
        let Some(store) = self.local_store.as_mut() else {
            self.set_status(
                "The local inventory database is unavailable, so a tab cannot be renamed.",
                StatusKind::Error,
            );
            return;
        };
        match store.rename_history_tab(tab_id, &label) {
            Ok(()) => {
                if let Err(message) = self.reload_tabs() {
                    self.set_status(message, StatusKind::Warning);
                }
                self.set_status(
                    format!("History tab renamed to \"{label}\"."),
                    StatusKind::Info,
                );
            }
            Err(error) => self.set_status(
                format!("Could not rename the history tab: {error}"),
                StatusKind::Error,
            ),
        }
    }

    fn delete_active_tab(&mut self, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_tab else {
            self.set_status(
                "The built-in All tab cannot be deleted. Select a saved tab first.",
                StatusKind::Warning,
            );
            return;
        };
        let Some(store) = self.local_store.as_mut() else {
            self.set_status(
                "The local inventory database is unavailable, so a tab cannot be deleted.",
                StatusKind::Error,
            );
            return;
        };
        match store.delete_history_tab(tab_id) {
            Ok(()) => {
                if let Err(message) = self.reload_tabs() {
                    self.set_status(message, StatusKind::Warning);
                }
                self.select_tab(None, cx);
                self.set_status(
                    "History tab deleted. The built-in All tab is selected.",
                    StatusKind::Info,
                );
            }
            Err(error) => self.set_status(
                format!("Could not delete the history tab: {error}"),
                StatusKind::Error,
            ),
        }
    }

    fn move_active_tab(&mut self, direction: i32, _cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab_record() else {
            self.set_status(
                "Select a saved tab before moving it. The built-in All tab is fixed first.",
                StatusKind::Warning,
            );
            return;
        };
        let tab_id = tab.id;
        let current = tab.position;
        let last = self.tabs.len().saturating_sub(1);
        let target = (current as i32 + direction).clamp(0, last as i32) as usize;
        if target == current {
            self.set_status(
                if direction < 0 {
                    "This tab is already first."
                } else {
                    "This tab is already last."
                },
                StatusKind::Info,
            );
            return;
        }
        let Some(store) = self.local_store.as_mut() else {
            self.set_status(
                "The local inventory database is unavailable, so a tab cannot be moved.",
                StatusKind::Error,
            );
            return;
        };
        match store.set_history_tab_position(tab_id, target) {
            Ok(()) => {
                if let Err(message) = self.reload_tabs() {
                    self.set_status(message, StatusKind::Warning);
                }
                self.set_status("History tab reordered.", StatusKind::Info);
            }
            Err(error) => self.set_status(
                format!("Could not reorder the history tab: {error}"),
                StatusKind::Error,
            ),
        }
    }

    fn apply_filter_action(&mut self, cx: &mut Context<Self>) {
        let filter = match self.build_filter(cx) {
            Ok(filter) => filter,
            Err(message) => {
                self.set_status(message, StatusKind::Warning);
                return;
            }
        };
        self.applied = filter;
        match self.refresh_rows(cx) {
            Ok(()) => self.set_status(
                format!(
                    "Filter applied · {} row(s) loaded{}.",
                    self.rows.len(),
                    if self.has_more {
                        " · more available below"
                    } else {
                        ""
                    }
                ),
                StatusKind::Info,
            ),
            Err(message) => self.set_status(message, StatusKind::Error),
        }
    }

    fn save_filter_action(&mut self, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_tab else {
            self.set_status(
                "The built-in All tab has no stored filter to save. Add or select a saved tab first.",
                StatusKind::Warning,
            );
            return;
        };
        let filter = match self.build_filter(cx) {
            Ok(filter) => filter,
            Err(message) => {
                self.set_status(message, StatusKind::Warning);
                return;
            }
        };
        let Some(store) = self.local_store.as_mut() else {
            self.set_status(
                "The local inventory database is unavailable, so the filter cannot be saved.",
                StatusKind::Error,
            );
            return;
        };
        match store.update_history_tab_filter(tab_id, filter.clone()) {
            Ok(()) => {
                self.applied = filter;
                let refreshed = self.refresh_rows(cx);
                if let Err(message) = self.reload_tabs() {
                    self.set_status(message, StatusKind::Warning);
                }
                match refreshed {
                    Ok(()) => self.set_status(
                        "Filter saved to the selected tab and applied.",
                        StatusKind::Info,
                    ),
                    Err(message) => self.set_status(message, StatusKind::Error),
                }
            }
            Err(error) => self.set_status(
                format!("Could not save the filter to the tab: {error}"),
                StatusKind::Error,
            ),
        }
    }

    fn activate_row(
        &mut self,
        kind: HistoryDocumentKind,
        document_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handler) = self.open_document.clone() else {
            self.set_status(
                "This History page is not connected to the page tabs, so the document cannot be opened from here.",
                StatusKind::Warning,
            );
            cx.notify();
            return;
        };
        handler(kind, document_id, window, cx);
    }

    fn activate_adjustment(
        &mut self,
        kind: DraftKind,
        document_id: Uuid,
        revision: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(handler) = self.adjustment_handler.clone() {
            handler(kind, document_id, revision, window, cx);
        } else {
            self.set_status(
                "Adjustment drafts are not connected in this shell yet.",
                StatusKind::Warning,
            );
            cx.notify();
        }
    }

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, _: &mut Context<Self>) {
        window.focus_next();
    }

    fn on_focus_prev(&mut self, _: &FocusPrev, window: &mut Window, _: &mut Context<Self>) {
        window.focus_prev();
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn render_heading(&self) -> Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .h(px(54.))
            .px_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .child("Transaction history"),
                    )
                    .child(chip(
                        "Purchases + sales · newest first · read-only",
                        theme::accent(),
                        theme::accent_soft(),
                    )),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::ink_muted())
                    .child(format!(
                        "{} row(s) loaded{}",
                        self.rows.len(),
                        if self.has_more {
                            " · more available"
                        } else {
                            ""
                        }
                    )),
            )
    }

    /// Built-in "All" view marker. Custom history tabs are disabled in the
    /// product, so no stored tab strip and no add/rename/delete/move controls
    /// are rendered; only the built-in All filter is shown.
    fn render_tabs(&self, _cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_start()
            .gap_1()
            .px_4()
            .py_2()
            .bg(theme::sidebar())
            .border_b_1()
            .border_color(theme::border())
            .child(tab_button(None, "All", true, None, _cx))
    }

    fn render_tab_warning(&self) -> Option<Div> {
        None
    }

    fn render_filters(&self, cx: &mut Context<Self>) -> Div {
        // Payment-method choices: All, then every method in the merged list.
        // Each map keeps the existing chip style, so this row is visually
        // identical to the Kind/Status rows, and it wraps inside the fixed
        // filter bar rather than adding a vertical scroll container.
        let mut payment_choices = vec![self.choice(
            "All",
            self.payment_method.is_none(),
            FilterChoice::PaymentMethod(None),
            cx,
        )];
        for method in &self.payment_methods {
            let active = self
                .payment_method
                .as_deref()
                .is_some_and(|selected| selected.eq_ignore_ascii_case(method));
            payment_choices.push(self.choice(
                method_label(method),
                active,
                FilterChoice::PaymentMethod(Some(method.clone())),
                cx,
            ));
        }
        // Sale fiscal-period choices: All, then every period that exists on a
        // sale document (newest first). Labels pair the fiscal year with the
        // internal quarter; the quarter never enters an invoice number.
        let any_period = self.fiscal_year_start.is_none() && self.quarter.is_none();
        let mut period_choices =
            vec![self.choice("All", any_period, FilterChoice::SalePeriod(None), cx)];
        for period in &self.sale_periods {
            let active = self.fiscal_year_start == Some(period.fiscal_year_start)
                && self.quarter == Some(period.quarter);
            period_choices.push(self.choice(
                period_label(*period),
                active,
                FilterChoice::SalePeriod(Some(*period)),
                cx,
            ));
        }
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_2()
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(caption("Kind"))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(self.choice(
                                        "All",
                                        self.kind == HistoryKindFilter::All,
                                        FilterChoice::Kind(HistoryKindFilter::All),
                                        cx,
                                    ))
                                    .child(self.choice(
                                        "Purchases",
                                        self.kind == HistoryKindFilter::Purchase,
                                        FilterChoice::Kind(HistoryKindFilter::Purchase),
                                        cx,
                                    ))
                                    .child(self.choice(
                                        "Sales",
                                        self.kind == HistoryKindFilter::Sale,
                                        FilterChoice::Kind(HistoryKindFilter::Sale),
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(caption("Status"))
                            .child(
                                // Drafts are temporarily disabled in the
                                // product, so only All/Completed are offered.
                                // The storage-level Draft filter remains; a
                                // stored Draft tab still applies its filter as
                                // read and simply shows neither chip selected.
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(self.choice(
                                        "All",
                                        self.status == HistoryStatusFilter::All,
                                        FilterChoice::Status(HistoryStatusFilter::All),
                                        cx,
                                    ))
                                    .child(self.choice(
                                        "Completed",
                                        self.status == HistoryStatusFilter::Completed,
                                        FilterChoice::Status(HistoryStatusFilter::Completed),
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(caption("Payment method"))
                            .child(div().flex().flex_wrap().gap_1().children(payment_choices)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(caption("Sale fiscal period"))
                            .child(div().flex().flex_wrap().gap_1().children(period_choices)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap_2()
                    .child(field("From date", self.from.clone(), 118.))
                    .child(field("To date", self.to.clone(), 118.))
                    .child(
                        div()
                            .w(px(260.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(caption("Bill, party or phone"))
                            .child(self.query.clone())
                            .children(self.render_suggestions(cx)),
                    )
                    .child(action_button(
                        "Apply filter",
                        true,
                        true,
                        HistoryAction::ApplyFilter,
                        cx,
                    ))
                    .child(action_button(
                        "Refresh",
                        true,
                        false,
                        HistoryAction::Refresh,
                        cx,
                    )),
            )
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(
                         "Search updates as you type. Apply other filters; fiscal period affects sales only.",
                    ),
            )
    }

    fn choice(
        &self,
        label: impl Into<SharedString>,
        active: bool,
        choice: FilterChoice,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let label: SharedString = label.into();
        let (bg, fg, border) = if active {
            (theme::accent_soft(), theme::accent(), theme::accent())
        } else {
            (theme::panel(), theme::ink_soft(), theme::border())
        };
        div()
            .id(SharedString::from(format!(
                "history-choice-{}",
                choice.key()
            )))
            .flex()
            .items_center()
            .justify_center()
            .h(px(22.))
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_size(px(9.5))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .hover(|this| this.bg(theme::accent_soft()))
            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                this.choose(choice.clone(), cx);
            }))
            .child(label)
    }

    fn render_table_header(&self) -> Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .h(px(26.))
            .px_4()
            .bg(theme::panel_alt())
            .border_b_1()
            .border_color(theme::border())
            .child(header_cell("Kind", KIND_WIDTH))
            .child(header_cell("Number", NUMBER_WIDTH))
            .child(header_cell("Party", PARTY_WIDTH))
            .child(header_cell("Date", DATE_WIDTH))
            .child(header_cell("Status", STATUS_WIDTH))
            .child(header_cell("Total", MONEY_WIDTH))
            .child(header_cell("Paid", MONEY_WIDTH))
            .child(header_cell("Balance", MONEY_WIDTH))
            .child(header_cell("Actions", 170.))
    }

    fn render_rows(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut body = div().flex().flex_col();
        if self.rows.is_empty() {
            body = body.child(
                div()
                    .px_4()
                    .py_4()
                    .text_size(px(10.5))
                    .text_color(theme::ink_muted())
                    .child(
                        "No bill matches the applied filter. Drafts and completed bills are both searchable.",
                    ),
            );
        } else {
            body = body.children(self.rows.iter().map(|row| self.render_row(row, cx)));
        }
        div()
            .id("history-row-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_scroll_wheel(
                cx.listener(|this, _: &ScrollWheelEvent, _window, cx| this.on_scroll(cx)),
            )
            .child(body)
    }

    fn render_row(&self, row: &HistoryRow, cx: &mut Context<Self>) -> Stateful<Div> {
        let kind = row.kind;
        let document_id = row.document_id;
        let status = status_label(&row.status);
        let status_color = if status == "Completed" {
            theme::accent()
        } else {
            theme::warning()
        };
        let mut rendered = div()
            .id(SharedString::from(format!("history-row-{document_id}")))
            .flex()
            .items_center()
            .h(px(30.))
            .px_4()
            .border_b_1()
            .border_color(theme::border())
            .cursor_pointer()
            .hover(|this| this.bg(theme::panel_alt()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.activate_row(kind, document_id, window, cx);
            }))
            .child(body_cell(kind_label(kind), KIND_WIDTH, false, None))
            .child(body_cell(non_blank(&row.number), NUMBER_WIDTH, true, None))
            .child(body_cell(
                row.party_name
                    .as_deref()
                    .map(non_blank)
                    .unwrap_or_else(|| "—".to_string()),
                PARTY_WIDTH,
                true,
                None,
            ))
            .child(body_cell(&row.bill_date, DATE_WIDTH, false, None))
            .child(body_cell(status, STATUS_WIDTH, false, Some(status_color)))
            .child(body_cell(
                money_or_dash(row.total.as_deref()),
                MONEY_WIDTH,
                false,
                None,
            ))
            .child(body_cell(
                money_or_dash(row.paid.as_deref()),
                MONEY_WIDTH,
                false,
                None,
            ))
            .child(body_cell(
                money_or_dash(row.balance.as_deref()),
                MONEY_WIDTH,
                false,
                None,
            ));
        let actions = if status_label(&row.status) == "Completed" {
            if let Some(revision) = row.current_completed_revision {
                let mut actions = div().w(px(170.)).flex().items_center().gap_1();
                let return_kind = match kind {
                    HistoryDocumentKind::Purchase => Some(DraftKind::PurchaseReturn),
                    HistoryDocumentKind::Sale => Some(DraftKind::SalesReturn),
                };
                if let Some(draft_kind) = return_kind {
                    actions = actions.child(self.adjustment_button(
                        match draft_kind {
                            DraftKind::PurchaseReturn => "Debit return",
                            _ => "Credit return",
                        },
                        draft_kind,
                        document_id,
                        revision,
                        cx,
                    ));
                }
                if kind == HistoryDocumentKind::Sale {
                    actions = actions.child(self.adjustment_button(
                        "Credit note",
                        DraftKind::CustomerCredit,
                        document_id,
                        revision,
                        cx,
                    ));
                }
                Some(actions)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(actions) = actions {
            rendered = rendered.child(actions);
        } else {
            rendered = rendered.child(div().w(px(170.)));
        }
        rendered
    }

    fn adjustment_button(
        &self,
        label: &'static str,
        draft_kind: DraftKind,
        document_id: Uuid,
        revision: i64,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(SharedString::from(format!(
                "history-adjust-{}-{label}",
                document_id
            )))
            .flex()
            .items_center()
            .justify_center()
            .h(px(21.))
            .px_2()
            .rounded_sm()
            .border_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .text_size(px(9.))
            .text_color(theme::ink_soft())
            .cursor_pointer()
            .hover(|this| this.bg(theme::accent_soft()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.activate_adjustment(draft_kind, document_id, revision, window, cx);
            }))
            .child(label)
    }

    fn render_suggestions(&self, cx: &mut Context<Self>) -> Option<Div> {
        let query = self.query.read(cx).content().trim().to_string();
        if !self.suggestions_open || query.is_empty() || self.rows.is_empty() {
            return None;
        }
        let mut list = div()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .rounded_sm();
        for row in self.rows.iter().take(4) {
            let id = row.document_id;
            let generation = self.query_generation;
            let label = format!(
                "{}  ·  {}",
                non_blank(&row.number),
                row.party_name
                    .as_deref()
                    .map(non_blank)
                    .unwrap_or_else(|| "—".to_string())
            );
            let query_value = if row.number.trim().is_empty() {
                row.party_name.clone().unwrap_or_default()
            } else {
                row.number.clone()
            };
            list = list.child(
                div()
                    .id(SharedString::from(format!("history-suggestion-{id}")))
                    .flex()
                    .items_center()
                    .h(px(25.))
                    .px_2()
                    .text_size(px(9.5))
                    .text_color(theme::ink_soft())
                    .cursor_pointer()
                    .hover(|this| this.bg(theme::panel_alt()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                        if this.query_generation != generation {
                            return;
                        }
                        this.query
                            .update(cx, |input, cx| input.set_content(query_value.clone(), cx));
                        this.refresh_live_query(cx);
                        this.suggestions_open = false;
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        Some(list)
    }

    fn render_status(&self) -> Div {
        let color = match self.status_kind {
            StatusKind::Info => theme::ink_soft(),
            StatusKind::Warning => theme::warning(),
            StatusKind::Error => theme::danger(),
        };
        div()
            .flex_none()
            .px_4()
            .py_1()
            .bg(theme::panel())
            .border_t_1()
            .border_color(theme::border())
            .text_size(px(10.))
            .text_color(color)
            .child(self.status_text.clone())
    }
}

impl Render for HistoryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::app_bg())
            .text_color(theme::ink())
            .text_size(px(12.))
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_focus_prev))
            .child(self.render_heading())
            .child(self.render_tabs(cx))
            .children(self.render_tab_warning())
            .child(self.render_filters(cx))
            .child(self.render_table_header())
            .child(self.render_rows(cx))
            .child(self.render_status())
    }
}

// ---------------------------------------------------------------------------
// Small History-local primitives (kept local to avoid touching page modules)
// ---------------------------------------------------------------------------

const KIND_WIDTH: f32 = 62.;
const NUMBER_WIDTH: f32 = 104.;
const PARTY_WIDTH: f32 = 190.;
const DATE_WIDTH: f32 = 90.;
const STATUS_WIDTH: f32 = 82.;
const MONEY_WIDTH: f32 = 88.;

fn text_input(cx: &mut Context<HistoryView>, placeholder: &'static str) -> Entity<TextInput> {
    cx.new(|cx| TextInput::new(placeholder, cx))
}

fn caption(text: &'static str) -> Div {
    div()
        .text_size(px(10.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::ink_soft())
        .child(text)
}

fn field(label: &'static str, input: Entity<TextInput>, width: f32) -> Div {
    div()
        .w(px(width))
        .flex()
        .flex_col()
        .gap_1()
        .child(caption(label))
        .child(input)
}

fn tab_button(
    tab_id: Option<Uuid>,
    label: impl Into<SharedString>,
    active: bool,
    warning: Option<String>,
    cx: &mut Context<HistoryView>,
) -> Div {
    let label: SharedString = label.into();
    let id = tab_id.map_or_else(
        || "history-tab-all".to_string(),
        |id| format!("history-tab-{id}"),
    );
    let button = div()
        .id(SharedString::from(id))
        .flex()
        .items_center()
        .h(px(24.))
        .px_3()
        .rounded_md()
        .border_1()
        .border_color(if active {
            theme::accent()
        } else {
            theme::border()
        })
        .bg(if active {
            theme::accent_soft()
        } else {
            theme::panel()
        })
        .text_size(px(10.5))
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if active {
            theme::accent()
        } else {
            theme::ink_soft()
        })
        .cursor_pointer()
        .hover(|this| this.bg(theme::accent_soft_2()))
        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
            this.select_tab(tab_id, cx);
        }))
        .child(label);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(button)
        .children(warning.map(|warning| {
            div()
                .max_w(px(240.))
                .text_size(px(9.))
                .text_color(theme::warning())
                .child(format!("⚠ {warning}"))
        }))
}

fn action_button(
    label: &'static str,
    enabled: bool,
    primary: bool,
    action: HistoryAction,
    cx: &mut Context<HistoryView>,
) -> Stateful<Div> {
    let (bg, fg, border, hover_bg) = if !enabled {
        (
            theme::panel_alt(),
            theme::ink_muted(),
            theme::border(),
            theme::panel_alt(),
        )
    } else if primary {
        (
            theme::accent(),
            theme::white(),
            theme::accent(),
            theme::accent_hover(),
        )
    } else {
        (
            theme::panel(),
            theme::ink_soft(),
            theme::border(),
            theme::panel_alt(),
        )
    };
    div()
        .id(SharedString::from(format!(
            "history-action-{}",
            action.key()
        )))
        .flex()
        .items_center()
        .justify_center()
        .h(px(24.))
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_size(px(9.5))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(move |this| this.bg(hover_bg))
        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
            this.handle_action(action, cx);
        }))
        .child(label)
}

fn header_cell(text: &'static str, width: f32) -> Div {
    div()
        .w(px(width))
        .px_2()
        .text_size(px(9.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::ink_soft())
        .child(text)
}

fn body_cell(
    text: impl Into<SharedString>,
    width: f32,
    ellipsis: bool,
    color: Option<gpui::Rgba>,
) -> Div {
    let mut cell = div()
        .w(px(width))
        .px_2()
        .text_size(px(10.5))
        .text_color(color.unwrap_or_else(theme::ink_soft))
        .overflow_hidden()
        .whitespace_nowrap()
        .child(text.into());
    if ellipsis {
        cell = cell.text_ellipsis();
    }
    cell
}

fn chip(text: impl Into<SharedString>, fg: gpui::Rgba, bg: gpui::Rgba) -> Div {
    div()
        .px_2()
        .py_1()
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(px(9.5))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .child(text.into())
}

fn non_blank(text: &str) -> String {
    if text.trim().is_empty() {
        "—".to_string()
    } else {
        text.to_string()
    }
}

fn money_or_dash(value: Option<&str>) -> String {
    match value {
        Some(value) => parse_canonical(value)
            .map(pricing::currency)
            .unwrap_or_else(|_| value.to_string()),
        None => "—".to_string(),
    }
}

fn kind_label(kind: HistoryDocumentKind) -> &'static str {
    match kind {
        HistoryDocumentKind::Purchase => "Purchase",
        HistoryDocumentKind::Sale => "Sale",
    }
}

/// `HistoryStatus` is public in the read model but not re-exported by the
/// read-only `storage` module, so its documented lowercase serde spelling is
/// used here instead of naming the type. The contract freezes exactly two
/// values: `draft` and `completed`.
fn status_label(status: &impl serde::Serialize) -> &'static str {
    match serde_json::to_value(status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .as_deref()
    {
        Some("completed") => "Completed",
        Some("draft") => "Draft",
        _ => "—",
    }
}

fn day_key(canonical: &str) -> (i32, u32, u32) {
    match date::parse_day_first(canonical) {
        Ok(day) => (day.year, day.month, day.day),
        Err(_) => (i32::MAX, 0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_cells_and_missing_amounts_render_dashes() {
        assert_eq!(non_blank("  "), "—");
        assert_eq!(non_blank("P-1"), "P-1");
        assert_eq!(money_or_dash(None), "—");
        assert_eq!(money_or_dash(Some("245.5")), "₹245.50");
        assert_eq!(money_or_dash(Some("-3")), "-₹3.00");
    }

    #[test]
    fn history_status_labels_come_from_the_frozen_serde_spelling() {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "lowercase")]
        enum Status {
            Draft,
            Completed,
        }
        assert_eq!(status_label(&Status::Draft), "Draft");
        assert_eq!(status_label(&Status::Completed), "Completed");
    }

    #[test]
    fn date_ordering_uses_the_calendar_not_lexicographic_text() {
        assert!(day_key("31/12/2025") < day_key("01/01/2026"));
        assert!(day_key("01/12/2026") < day_key("15/12/2026"));
    }

    #[test]
    fn payment_method_choices_keep_the_base_set_then_append_stored_methods() {
        let merged = merged_payment_methods(&[
            "Cash".to_string(),
            "card".to_string(),
            "   ".to_string(),
            "UPI".to_string(),
            "Cheque".to_string(),
        ]);
        assert_eq!(
            merged,
            vec![
                "cash".to_string(),
                "upi".to_string(),
                "bank".to_string(),
                "card".to_string(),
                "Cheque".to_string(),
            ]
        );

        assert_eq!(method_label("cash"), "Cash");
        assert_eq!(method_label("UPI"), "UPI");
        assert_eq!(method_label("bank"), "Bank");
        assert_eq!(method_label("card"), "Card");
        assert_eq!(method_label("Cheque"), "Cheque");

        assert_eq!(
            FilterChoice::PaymentMethod(None).key(),
            "payment-all".to_string()
        );
        assert_eq!(
            FilterChoice::PaymentMethod(Some("UPI".to_string())).key(),
            "payment-upi".to_string()
        );
    }

    #[test]
    fn fiscal_period_choices_pair_year_and_quarter_and_keep_quarter_out_of_numbers() {
        let period = SalePeriod {
            fiscal_year_start: 2025,
            quarter: 1,
        };
        assert_eq!(period_label(period), "25-26 · Q1");
        assert_eq!(
            FilterChoice::SalePeriod(Some(period)).key(),
            "period-2025-1".to_string()
        );
        assert_eq!(
            FilterChoice::SalePeriod(None).key(),
            "period-all".to_string()
        );
        // The quarter is filter metadata only; the sale-number formatter never
        // embeds it.
        let number = jainam_inventory::sale_number::format_sale_number(2025, 1);
        assert_eq!(number, "JBH/25-26/00001");
        assert!(!number.contains("Q"));
    }

    #[test]
    fn stored_period_choices_stay_newest_first_with_quarters_ascending() {
        let mut periods = vec![
            SalePeriod {
                fiscal_year_start: 2026,
                quarter: 1,
            },
            SalePeriod {
                fiscal_year_start: 2025,
                quarter: 3,
            },
        ];
        let period = SalePeriod {
            fiscal_year_start: 2025,
            quarter: 1,
        };
        let position = period_insert_position(&periods, period).unwrap_or(periods.len());
        periods.insert(position, period);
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
                    quarter: 3
                },
            ]
        );
    }
}
