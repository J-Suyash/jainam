//! Read-only per-item Stock query page (Phase 7).
//!
//! Every value on this page comes from [`LocalStore::stock_rows`] /
//! [`StockRow`]; nothing is recomputed in the GUI. The two valuation columns
//! render the backend's canonical `valuation_net` / `valuation_incl` strings as
//! money and are labelled exactly as `docs/sale-rules.md` § Valuation and stock
//! query requires: quantity × the latest completed purchase revision's
//! net-of-GST unit rate, and the same revision's GST-inclusive rate. An item
//! never priced by a completed purchase shows "—", never zero. The "valued at
//! last purchase on <bill_date>" label is shown only when the backend supplied
//! both the source document and its bill date.
//!
//! The item-name/barcode filter and sort are client-side over the single
//! `stock_rows()` result (the backend returns all active items; this is a
//! small, lightweight filter, not invented data). The one derived value is the
//! summary's straightforward sum of the canonical decimal strings already in
//! the rows; if a stored string is unreadable the totals are withheld rather
//! than guessed. Page activation and the manual Refresh button re-query stock
//! so completed purchases and sales are reflected immediately.
//!
//! # Quantity columns and row open
//!
//! `Purchased`, `On hand`, and `Sold` are backend facts: the first two movement
//! sums and the stored current quantity, never recomputed here. On hand is the
//! same value the backend stores as `item_stock.quantity` (purchased minus
//! sold, net of completed edits), so the three columns stay visibly distinct
//! from the entered prices/valuations.
//!
//! Clicking a row asks the shell to open the document that posted the item's
//! most recent stock movement. That rule is deterministic and lives in the read
//! model (`StockRow::last_movement_kind` / `last_movement_document_id`); an item
//! with no completed movement shows an explanation instead of guessing a
//! document. The shell installs the callback with
//! [`StockView::set_open_document_handler`].
//!
//! No key binding is registered here; only Tab / Shift-Tab re-use the shared
//! focus actions. Ordinary typing and scanner input stay native text input.

use std::cmp::Ordering;
use std::rc::Rc;

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, Render, SharedString, Stateful, Window, div,
    prelude::*, px,
};
use jainam_inventory::pricing;
use jainam_inventory::purchase_document::parse_canonical;
use jainam_inventory::storage::{HistoryDocumentKind, LocalStore, StockRow};
use rust_decimal::Decimal;
use uuid::Uuid;

use super::bill_actions::{FocusNext, FocusPrev};
use super::text_input::TextInput;
use super::theme;

type OpenDocumentHandler =
    Rc<dyn Fn(HistoryDocumentKind, Uuid, &mut Window, &mut Context<StockView>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusKind {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortKey {
    Name,
    OnHand,
    NetValuation,
    InclValuation,
}

impl SortKey {
    fn label(self) -> &'static str {
        match self {
            Self::Name => "Item",
            Self::OnHand => "On hand",
            Self::NetValuation => "Net value",
            Self::InclValuation => "Incl. value",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::OnHand => "on-hand",
            Self::NetValuation => "net-valuation",
            Self::InclValuation => "incl-valuation",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StockAction {
    Refresh,
}

impl StockAction {
    fn key(self) -> &'static str {
        match self {
            Self::Refresh => "refresh",
        }
    }
}

/// Read-only stock page entity.
pub struct StockView {
    local_store: Option<LocalStore>,
    filter: Entity<TextInput>,
    /// Every active-item row exactly as the backend returned it.
    rows: Vec<StockRow>,
    /// Indices into `rows` after the text filter and sort.
    visible: Vec<usize>,
    sort_key: SortKey,
    sort_ascending: bool,
    status_text: String,
    status_kind: StatusKind,
    /// Shell-installed row-click callback. `None` leaves row clicks inert with
    /// a visible explanation, mirroring the History page.
    open_document: Option<OpenDocumentHandler>,
}

impl StockView {
    pub fn new(local_store: Option<LocalStore>, cx: &mut Context<Self>) -> Self {
        Self {
            local_store,
            filter: cx.new(|cx| TextInput::new("Filter by item name or barcode", cx)),
            rows: Vec::new(),
            visible: Vec::new(),
            sort_key: SortKey::Name,
            sort_ascending: true,
            status_text:
                "Stock is a read-only view. Quantities change only when a purchase or sale bill is completed."
                    .to_string(),
            status_kind: StatusKind::Info,
            open_document: None,
        }
    }

    /// Load the first stock snapshot and observe the filter field. Called once
    /// by the shell after the entity exists.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        cx.observe(&self.filter, |this, _, cx| {
            this.rebuild_visible(cx);
            cx.notify();
        })
        .detach();
        self.refresh(cx);
    }

    /// Re-query stock whenever the page becomes active; completed bills are the
    /// only writers, so this is how new movements appear without a restart.
    pub fn refresh_on_activate(&mut self, cx: &mut Context<Self>) {
        self.refresh(cx);
        self.set_status(
            format!("Stock refreshed · {} active item(s).", self.rows.len()),
            StatusKind::Info,
        );
        cx.notify();
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.filter.read(cx).handle());
    }

    /// Install the shell's cross-page open callback. The shell calls this once;
    /// a missing handler leaves row clicks inert with a visible explanation.
    pub fn set_open_document_handler(&mut self, handler: OpenDocumentHandler) {
        self.open_document = Some(handler);
    }

    fn set_status(&mut self, text: impl Into<String>, kind: StatusKind) {
        self.status_text = text.into();
        self.status_kind = kind;
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let result = self
            .local_store
            .as_ref()
            .map(|store| store.stock_rows())
            .transpose();
        match result {
            Ok(Some(rows)) => {
                self.rows = rows;
                self.rebuild_visible(cx);
                self.set_status(
                    format!(
                        "Stock query loaded {} active item(s), ordered by {}.",
                        self.rows.len(),
                        self.sort_key.label()
                    ),
                    StatusKind::Info,
                );
            }
            Ok(None) => {
                self.rows.clear();
                self.visible.clear();
                self.set_status(
                    "The local inventory database is unavailable, so stock cannot be read.",
                    StatusKind::Error,
                );
            }
            Err(error) => {
                self.rows.clear();
                self.visible.clear();
                self.set_status(format!("Stock query failed: {error}"), StatusKind::Error);
            }
        }
        cx.notify();
    }

    fn rebuild_visible(&mut self, cx: &mut Context<Self>) {
        let needle = self.filter.read(cx).content().trim().to_lowercase();
        let rows = &self.rows;
        let key = self.sort_key;
        let ascending = self.sort_ascending;
        let mut visible: Vec<usize> = (0..rows.len())
            .filter(|index| stock_matches(&rows[*index], &needle))
            .collect();
        visible
            .sort_by(|left, right| compare_stock_rows(&rows[*left], &rows[*right], key, ascending));
        self.visible = visible;
    }

    fn set_sort(&mut self, key: SortKey, cx: &mut Context<Self>) {
        if self.sort_key == key {
            self.sort_ascending = !self.sort_ascending;
        } else {
            self.sort_key = key;
            self.sort_ascending = true;
        }
        self.rebuild_visible(cx);
        cx.notify();
    }

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, _: &mut Context<Self>) {
        window.focus_next();
    }

    fn on_focus_prev(&mut self, _: &FocusPrev, window: &mut Window, _: &mut Context<Self>) {
        window.focus_prev();
    }

    /// Open the document that posted the row's latest stock movement.
    ///
    /// The read model already resolved the deterministic choice, so this never
    /// prefers a party or a draft: it opens exactly the completed document that
    /// last changed the item's stock.
    fn activate_row(
        &mut self,
        kind: HistoryDocumentKind,
        document_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handler) = self.open_document.clone() else {
            self.set_status(
                "This Stock page is not connected to the page tabs, so the underlying bill cannot be opened from here.",
                StatusKind::Error,
            );
            cx.notify();
            return;
        };
        handler(kind, document_id, window, cx);
    }

    /// Straightforward sum of the canonical decimal strings already present in
    /// the visible rows. Values the backend marked unpriced are skipped; any
    /// unreadable string or decimal overflow withholds the totals.
    fn visible_totals(&self) -> (Option<Decimal>, Option<Decimal>, usize, bool) {
        let mut net = Some(Decimal::ZERO);
        let mut incl = Some(Decimal::ZERO);
        let mut priced = 0usize;
        let mut unreadable = false;
        for index in &self.visible {
            let row = &self.rows[*index];
            if row.valuation_net.is_none() && row.valuation_incl.is_none() {
                continue;
            }
            priced += 1;
            let parsed = match (
                row.valuation_net
                    .as_deref()
                    .map(parse_canonical)
                    .transpose(),
                row.valuation_incl
                    .as_deref()
                    .map(parse_canonical)
                    .transpose(),
            ) {
                (Ok(Some(net_value)), Ok(Some(incl_value))) => Some((net_value, incl_value)),
                _ => None,
            };
            match parsed {
                Some((net_value, incl_value)) => {
                    net = net.and_then(|total| total.checked_add(net_value));
                    incl = incl.and_then(|total| total.checked_add(incl_value));
                }
                None => unreadable = true,
            }
        }
        if priced == 0 || unreadable {
            (None, None, priced, unreadable)
        } else {
            (net, incl, priced, unreadable)
        }
    }

    fn render_heading(&self, cx: &mut Context<Self>) -> Div {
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
                            .child("Stock overview"),
                    )
                    .child(chip(
                        "Current quantity · read-only",
                        theme::accent(),
                        theme::accent_soft(),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::ink_muted())
                            .child(format!("Active items: {}", self.rows.len())),
                    )
                    .child(action_button("Refresh", true, StockAction::Refresh, cx)),
            )
    }

    fn render_filters(&self, cx: &mut Context<Self>) -> Div {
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
                    .items_end()
                    .gap_3()
                    .child(field("Item name or barcode", self.filter.clone(), 340.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(caption("Sort"))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(self.sort_button(SortKey::Name, cx))
                                    .child(self.sort_button(SortKey::OnHand, cx))
                                    .child(self.sort_button(SortKey::NetValuation, cx))
                                    .child(self.sort_button(SortKey::InclValuation, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(
                        "Purchased and Sold are the net quantities posted by completed purchase and sale revisions. On hand is the stored current quantity (purchased − sold). Valuation = on-hand quantity × the latest completed purchase revision's unit rate. Net of GST uses unit-after-discount; including GST uses the same revision's GST-inclusive rate. Unpriced items show —, never zero.",
                    ),
            )
    }

    fn sort_button(&self, key: SortKey, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.sort_key == key;
        let arrow = if self.sort_ascending { "↑" } else { "↓" };
        let label = if active {
            format!("{} {arrow}", key.label())
        } else {
            key.label().to_string()
        };
        let (bg, fg, border) = if active {
            (theme::accent_soft(), theme::accent(), theme::accent())
        } else {
            (theme::panel(), theme::ink_soft(), theme::border())
        };
        div()
            .id(SharedString::from(format!("stock-sort-{}", key.key())))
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
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_sort(key, cx);
            }))
            .child(label)
    }

    fn render_summary(&self) -> Div {
        let (net, incl, priced, unreadable) = self.visible_totals();
        let (net, incl, warning) = match (net, incl) {
            _ if unreadable => (
                None,
                None,
                Some("Totals unavailable: a stored valuation is not an exact decimal."),
            ),
            _ if priced == 0 => (None, None, None),
            (Some(net), Some(incl)) => (Some(net), Some(incl), None),
            _ => (
                None,
                None,
                Some("Totals unavailable: valuation exceeds the decimal range."),
            ),
        };
        let amount =
            |value: Option<Decimal>| value.map(pricing::currency).unwrap_or_else(|| "—".into());
        let metric = |name: &'static str, value: String| {
            super::counter::panel()
                .flex_1()
                .gap_1()
                .child(div().text_color(theme::ink_muted()).child(name))
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::BOLD)
                        .child(value),
                )
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .p_3()
            .gap_2()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(metric(
                        "Visible items",
                        format!("{} of {}", self.visible.len(), self.rows.len()),
                    ))
                    .child(metric("Valued from purchases", priced.to_string()))
                    .child(metric("Stock value · net of GST", amount(net)))
                    .child(
                        metric("Stock value · incl. GST", amount(incl)).text_color(theme::accent()),
                    ),
            )
            .children(warning.map(|message| div().text_color(theme::warning()).child(message)))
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
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::ink_soft())
                    .child("Item"),
            )
            .child(header_cell("Barcode", BARCODE_WIDTH))
            .child(header_cell("Purchased", PURCHASED_WIDTH))
            .child(header_cell("On hand", ON_HAND_WIDTH))
            .child(header_cell("Sold", SOLD_WIDTH))
            .child(header_cell("Last movement", MOVEMENT_WIDTH))
            .child(header_cell("Valuation net of GST", VALUATION_WIDTH))
            .child(header_cell("Valuation including GST", VALUATION_WIDTH))
            .child(header_cell("Valued at", VALUED_AT_WIDTH))
    }

    fn render_rows(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut body = div().flex().flex_col();
        if self.visible.is_empty() {
            body = body.child(
                div()
                    .px_4()
                    .py_4()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .h(px(120.))
                    .child(super::icons::icon("stock", 24., theme::ink_muted()))
                    .text_size(px(13.))
                    .text_color(theme::ink_muted())
                    .child(if self.rows.is_empty() {
                        "Complete a purchase or sale to see stock here."
                    } else {
                        "No active item matches this name/barcode filter."
                    }),
            );
        } else {
            body = body.children(
                self.visible
                    .iter()
                    .map(|index| self.render_row(&self.rows[*index], cx)),
            );
        }
        div()
            .id("stock-row-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(body)
    }

    fn render_row(&self, row: &StockRow, cx: &mut Context<Self>) -> Stateful<Div> {
        let item_id = row.item_id;
        let target = open_target(row);
        div()
            .id(SharedString::from(format!("stock-row-{item_id}")))
            .flex()
            .items_center()
            .h(px(30.))
            .px_4()
            .border_b_1()
            .border_color(theme::border())
            .cursor_pointer()
            .hover(|this| this.bg(theme::panel_alt()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                match target {
                    Some((kind, document_id)) => {
                        this.activate_row(kind, document_id, window, cx);
                    }
                    None => {
                        this.set_status(
                            "This item has no completed purchase or sale movement yet, so there is no underlying bill to open.",
                            StatusKind::Warning,
                        );
                        cx.notify();
                    }
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .text_size(px(10.5))
                    .text_color(theme::ink())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(row.item_name.clone()),
            )
            .child(body_cell(
                row.barcode
                    .as_deref()
                    .map(non_blank)
                    .unwrap_or_else(|| "—".to_string()),
                BARCODE_WIDTH,
            ))
            .child(body_cell(row.purchased_qty.clone(), PURCHASED_WIDTH))
            .child(body_cell(row.on_hand_qty.clone(), ON_HAND_WIDTH))
            .child(body_cell(row.sold_qty.clone(), SOLD_WIDTH))
            .child(body_cell(
                row.last_movement_at_ms
                    .map(movement_timestamp)
                    .unwrap_or_else(|| "—".to_string()),
                MOVEMENT_WIDTH,
            ))
            .child(body_cell(
                money_or_dash(row.valuation_net.as_deref()),
                VALUATION_WIDTH,
            ))
            .child(body_cell(
                money_or_dash(row.valuation_incl.as_deref()),
                VALUATION_WIDTH,
            ))
            .child(body_cell(valued_at_label(row), VALUED_AT_WIDTH))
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

impl Render for StockView {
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
            .child(self.render_heading(cx))
            .child(self.render_filters(cx))
            .child(self.render_summary())
            .child(self.render_table_header())
            .child(self.render_rows(cx))
            .child(self.render_status())
    }
}

// ---------------------------------------------------------------------------
// Small Stock-local primitives
// ---------------------------------------------------------------------------

const BARCODE_WIDTH: f32 = 120.;
const PURCHASED_WIDTH: f32 = 70.;
const ON_HAND_WIDTH: f32 = 70.;
const SOLD_WIDTH: f32 = 60.;
const MOVEMENT_WIDTH: f32 = 132.;
const VALUATION_WIDTH: f32 = 112.;
const VALUED_AT_WIDTH: f32 = 180.;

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

fn action_button(
    label: &'static str,
    enabled: bool,
    action: StockAction,
    cx: &mut Context<StockView>,
) -> Stateful<Div> {
    let (bg, fg, border, hover_bg) = if enabled {
        (
            theme::panel(),
            theme::ink_soft(),
            theme::border(),
            theme::panel_alt(),
        )
    } else {
        (
            theme::panel_alt(),
            theme::ink_muted(),
            theme::border(),
            theme::panel_alt(),
        )
    };
    div()
        .id(SharedString::from(format!("stock-action-{}", action.key())))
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
        .on_click(cx.listener(move |this, _, _, cx| {
            if !enabled {
                return;
            }
            match action {
                StockAction::Refresh => this.refresh_on_activate(cx),
            }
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

fn body_cell(text: impl Into<SharedString>, width: f32) -> Div {
    div()
        .w(px(width))
        .px_2()
        .text_size(px(10.5))
        .text_color(theme::ink_soft())
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(text.into())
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

fn valued_at_label(row: &StockRow) -> String {
    match (
        row.valued_by_document_id,
        row.valued_by_bill_date.as_deref(),
    ) {
        (Some(_), Some(bill_date)) => format!("valued at last purchase on {bill_date}"),
        _ => "—".to_string(),
    }
}

/// The deterministic row-open target supplied by the backend: the document
/// that posted the item's latest stock movement. Both halves come from the same
/// read-model field pair, so a half-open target is impossible.
fn open_target(row: &StockRow) -> Option<(HistoryDocumentKind, Uuid)> {
    row.last_movement_kind.zip(row.last_movement_document_id)
}

fn stock_matches(row: &StockRow, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if row.item_name.to_lowercase().contains(needle_lower) {
        return true;
    }
    row.barcode
        .as_deref()
        .is_some_and(|barcode| barcode.to_lowercase().contains(needle_lower))
}

fn compare_stock_rows(
    left: &StockRow,
    right: &StockRow,
    key: SortKey,
    ascending: bool,
) -> Ordering {
    let name_order = || {
        let order = left
            .item_name
            .to_lowercase()
            .cmp(&right.item_name.to_lowercase());
        order.then_with(|| left.item_id.cmp(&right.item_id))
    };
    let primary = match key {
        SortKey::Name => {
            let order = left
                .item_name
                .to_lowercase()
                .cmp(&right.item_name.to_lowercase());
            if ascending { order } else { order.reverse() }
        }
        SortKey::OnHand => compare_optional(
            parse_optional(&left.on_hand_qty),
            parse_optional(&right.on_hand_qty),
            ascending,
        ),
        SortKey::NetValuation => compare_optional(
            left.valuation_net.as_deref().and_then(parse_optional),
            right.valuation_net.as_deref().and_then(parse_optional),
            ascending,
        ),
        SortKey::InclValuation => compare_optional(
            left.valuation_incl.as_deref().and_then(parse_optional),
            right.valuation_incl.as_deref().and_then(parse_optional),
            ascending,
        ),
    };
    primary.then_with(name_order)
}

/// Numeric ordering with unpriced (`None`) rows always last, even descending:
/// "—" must never masquerade as the cheapest or most expensive value.
fn compare_optional(left: Option<Decimal>, right: Option<Decimal>, ascending: bool) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => {
            if ascending {
                left.cmp(&right)
            } else {
                right.cmp(&left)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn parse_optional(raw: &str) -> Option<Decimal> {
    parse_canonical(raw).ok()
}

/// Civil UTC timestamp, mirroring the existing audit timestamp helper in
/// `purchase_entry/completion.rs` (no date library, no locale assumptions).
fn movement_timestamp(milliseconds: i64) -> String {
    let seconds = milliseconds.div_euclid(1000);
    let days = seconds.div_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    let time = seconds.rem_euclid(86400);
    format!(
        "{day:02}/{month:02}/{year:04} {:02}:{:02}:{:02} UTC",
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn row(name: &str, quantity: &str, net: Option<&str>) -> StockRow {
        StockRow {
            item_id: Uuid::new_v4(),
            item_name: name.to_string(),
            barcode: None,
            on_hand_qty: quantity.to_string(),
            purchased_qty: quantity.to_string(),
            sold_qty: "0".to_string(),
            last_movement_at_ms: None,
            last_movement_kind: None,
            last_movement_document_id: None,
            valuation_net: net.map(str::to_string),
            valuation_incl: net.map(str::to_string),
            valued_by_document_id: None,
            valued_by_bill_date: None,
        }
    }

    #[test]
    fn movement_timestamps_are_day_first_utc() {
        assert_eq!(movement_timestamp(0), "01/01/1970 00:00:00 UTC");
        assert_eq!(movement_timestamp(86400000), "02/01/1970 00:00:00 UTC");
    }

    #[test]
    fn filter_matches_item_name_and_barcode_case_insensitively() {
        let mut item = row("History Book", "1", None);
        item.barcode = Some("BC-42".to_string());
        assert!(stock_matches(&item, "history"));
        assert!(stock_matches(&item, "bc-4"));
        assert!(!stock_matches(&item, "notebook"));
        assert!(stock_matches(&item, ""));
    }

    #[test]
    fn unpriced_valuation_sorts_last_in_both_directions() {
        let unpriced = row("a", "1", None);
        let priced = row("b", "1", Some("100"));
        assert_eq!(
            compare_stock_rows(&unpriced, &priced, SortKey::NetValuation, true),
            Ordering::Greater
        );
        assert_eq!(
            compare_stock_rows(&unpriced, &priced, SortKey::NetValuation, false),
            Ordering::Greater
        );
        assert_eq!(
            compare_stock_rows(&priced, &unpriced, SortKey::NetValuation, false),
            Ordering::Less
        );
    }

    #[test]
    fn row_open_target_uses_the_backends_last_movement_document() {
        let mut item = row("Linked", "2", None);
        assert_eq!(open_target(&item), None);

        let sale = Uuid::new_v4();
        item.last_movement_kind = Some(HistoryDocumentKind::Sale);
        item.last_movement_document_id = Some(sale);
        assert_eq!(open_target(&item), Some((HistoryDocumentKind::Sale, sale)));

        let purchase = Uuid::new_v4();
        item.last_movement_kind = Some(HistoryDocumentKind::Purchase);
        item.last_movement_document_id = Some(purchase);
        assert_eq!(
            open_target(&item),
            Some((HistoryDocumentKind::Purchase, purchase))
        );
    }

    #[test]
    fn on_hand_sort_uses_the_stored_current_quantity() {
        let lower = row("a", "2", None);
        let higher = row("b", "5", None);
        assert_eq!(
            compare_stock_rows(&lower, &higher, SortKey::OnHand, true),
            Ordering::Less
        );
        assert_eq!(
            compare_stock_rows(&lower, &higher, SortKey::OnHand, false),
            Ordering::Greater
        );
    }
}
