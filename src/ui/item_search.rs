//! Global read-only Item search page.
//!
//! Two modes share one fixed layout and exactly one vertical scroll region:
//!
//! * **Results** — every active catalog item matching the typed name/barcode
//!   query, with its barcode, on-hand quantity and net sold quantity. All
//!   values come from [`LocalStore::search_items`]; nothing is recomputed here.
//! * **Detail** — after selecting a result, the same scroll region lists the
//!   item's posted stock movements (the completed purchase and sale bills that
//!   moved it). The fixed header repeats the item's stock position so the
//!   numbers stay visible while the movement list scrolls.
//!
//! Selecting a movement opens the underlying purchase or sale document through
//! the shell-installed [`OpenDocumentHandler`]; that is the same cross-page
//! seam the History page uses, and the entry pages keep their own unsaved-work
//! guard. Until the shell installs the handler, clicks are inert with a visible
//! explanation.
//!
//! The page never prices, posts stock, or edits the catalog. The search field is
//! the real [`TextInput`] entity, so ordinary typing and scanner input remain
//! native text editing; only Tab / Shift-Tab reuse the shared focus actions and
//! no printable key is bound to a shortcut.

use std::rc::Rc;

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, Render, ScrollHandle, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use jainam_inventory::storage::{
    HistoryDocumentKind, ItemMovement, ItemSearchResult, LocalStore, MAX_SEARCH_LIMIT,
};
use uuid::Uuid;

use super::bill_actions::{FocusNext, FocusPrev};
use super::text_input::TextInput;
use super::theme;

/// Shell-supplied callback: open a purchase/sale document from a movement row.
pub type OpenDocumentHandler =
    Rc<dyn Fn(HistoryDocumentKind, Uuid, &mut Window, &mut Context<ItemSearchView>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusKind {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ItemAction {
    Refresh,
    Clear,
    Back,
}

impl ItemAction {
    fn key(self) -> &'static str {
        match self {
            Self::Refresh => "refresh",
            Self::Clear => "clear",
            Self::Back => "back",
        }
    }
}

/// The selected item plus its freshly read stock position and movements.
#[derive(Clone, Debug)]
struct SelectedItem {
    item_id: Uuid,
    item_name: String,
    barcode: Option<String>,
    on_hand: String,
    sold: String,
    movements: Vec<ItemMovement>,
}

/// Read-only global item search entity.
pub struct ItemSearchView {
    local_store: Option<LocalStore>,
    query: Entity<TextInput>,
    results: Vec<ItemSearchResult>,
    /// `None` shows the results list; `Some` shows that item's detail.
    selected: Option<SelectedItem>,
    open_document: Option<OpenDocumentHandler>,
    scroll: ScrollHandle,
    status_text: String,
    status_kind: StatusKind,
}

impl ItemSearchView {
    pub fn new(local_store: Option<LocalStore>, cx: &mut Context<Self>) -> Self {
        Self {
            local_store,
            query: cx.new(|cx| TextInput::new("Item name or barcode", cx)),
            results: Vec::new(),
            selected: None,
            open_document: None,
            scroll: ScrollHandle::new(),
            status_text:
                "Search the catalog by item name or barcode. This page is read-only: it never posts stock or prices."
                    .to_string(),
            status_kind: StatusKind::Info,
        }
    }

    /// Observe the search field and load the first listing. Called once by the
    /// shell after the entity exists.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        cx.observe(&self.query, |this, _, cx| {
            this.refresh_results(cx, true);
        })
        .detach();
        self.refresh_results(cx, true);
    }

    /// Re-read the current listing (or the open detail) when the page becomes
    /// active, so completions made on other pages appear without a restart.
    pub fn refresh_on_activate(&mut self, cx: &mut Context<Self>) {
        if let Some(item_id) = self.selected.as_ref().map(|item| item.item_id) {
            self.load_detail(item_id, cx);
        } else {
            self.refresh_results(cx, false);
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.query.read(cx).handle());
    }

    /// Install the shell's cross-page open callback. The shell calls this once;
    /// a missing handler leaves movement clicks inert with a visible reason.
    pub fn set_open_document_handler(&mut self, handler: OpenDocumentHandler) {
        self.open_document = Some(handler);
    }

    fn set_status(&mut self, text: impl Into<String>, kind: StatusKind) {
        self.status_text = text.into();
        self.status_kind = kind;
    }

    /// Re-run the catalog search. Typing (the observed field) resets to the
    /// results mode so the filter's effect is always visible.
    fn refresh_results(&mut self, cx: &mut Context<Self>, reset_selection: bool) {
        if reset_selection {
            self.selected = None;
        }
        let needle = self.query.read(cx).content().trim().to_string();
        let result = self
            .local_store
            .as_ref()
            .map(|store| store.search_items(&needle, MAX_SEARCH_LIMIT))
            .transpose();
        match result {
            Ok(Some(rows)) => {
                self.results = rows;
                self.scroll.scroll_to_item(0);
                let scope = if needle.is_empty() {
                    "all active item(s)".to_string()
                } else {
                    format!("match(es) for \"{needle}\"")
                };
                let suffix = if self.results.len() >= MAX_SEARCH_LIMIT {
                    format!(" (first {MAX_SEARCH_LIMIT} shown)")
                } else {
                    String::new()
                };
                self.set_status(
                    format!(
                        "{} {scope}{suffix}. Name matches by substring; barcode matches by prefix.",
                        self.results.len()
                    ),
                    StatusKind::Info,
                );
            }
            Ok(None) => {
                self.results.clear();
                self.set_status(
                    "The local inventory database is unavailable, so item search cannot run.",
                    StatusKind::Error,
                );
            }
            Err(error) => {
                self.results.clear();
                self.set_status(format!("Item search failed: {error}"), StatusKind::Error);
            }
        }
        cx.notify();
    }

    /// Load one item's stock position and posted movements into the detail mode.
    fn load_detail(&mut self, item_id: Uuid, cx: &mut Context<Self>) {
        let Some(store) = self.local_store.as_ref() else {
            self.selected = None;
            self.set_status(
                "The local inventory database is unavailable, so the item cannot be opened.",
                StatusKind::Error,
            );
            cx.notify();
            return;
        };
        let row = store.item_search_row(item_id);
        let movements = store.item_movements(item_id);
        match (row, movements) {
            (Ok(Some(row)), Ok(movements)) => {
                let count = movements.len();
                self.selected = Some(SelectedItem {
                    item_id: row.item_id,
                    item_name: row.item_name,
                    barcode: row.barcode,
                    on_hand: row.on_hand,
                    sold: row.sold,
                    movements,
                });
                self.scroll.scroll_to_item(0);
                self.set_status(
                    format!(
                        "{count} posted movement(s). Select a movement to open its purchase or sale bill."
                    ),
                    StatusKind::Info,
                );
            }
            (Ok(None), _) => {
                self.selected = None;
                self.set_status(
                    "That item is no longer active in the catalog, so its detail cannot be shown.",
                    StatusKind::Warning,
                );
            }
            (Err(error), _) | (_, Err(error)) => {
                self.selected = None;
                self.set_status(format!("Item detail failed: {error}"), StatusKind::Error);
            }
        }
        cx.notify();
    }

    fn activate_movement(
        &mut self,
        kind: HistoryDocumentKind,
        document_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handler) = self.open_document.clone() else {
            self.set_status(
                "This Item search page is not connected to the page tabs, so the bill cannot be opened from here.",
                StatusKind::Warning,
            );
            cx.notify();
            return;
        };
        handler(kind, document_id, window, cx);
    }

    fn handle_action(&mut self, action: ItemAction, cx: &mut Context<Self>) {
        match action {
            ItemAction::Refresh => self.refresh_on_activate(cx),
            ItemAction::Clear => self.query.update(cx, |input, cx| input.clear(cx)),
            ItemAction::Back => {
                self.selected = None;
                self.scroll.scroll_to_item(0);
                cx.notify();
            }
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

    fn render_heading(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .h(px(48.))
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
                            .child("Item search"),
                    )
                    .child(chip(
                        "Catalog · stock & movements · read-only",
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
                            .child(format!("{} result(s)", self.results.len())),
                    )
                    .child(action_button(
                        "Refresh",
                        true,
                        false,
                        ItemAction::Refresh,
                        cx,
                    )),
            )
    }

    fn render_search(&self, cx: &mut Context<Self>) -> Div {
        let can_clear = !self.query.read(cx).content().trim().is_empty();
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
                    .child(field("Item name or barcode", self.query.clone(), 380.))
                    .child(action_button("Clear", can_clear, false, ItemAction::Clear, cx)),
            )
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(
                        "Name matches as a case-insensitive substring; barcode matches as a case-insensitive prefix (a scanned full code matches exactly). Typing and scanner input stay native text input; no printable key is a shortcut.",
                    ),
            )
    }

    fn render_detail_header(&self, item: &SelectedItem, cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .px_4()
            .py_2()
            .bg(theme::panel_alt())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(action_button(
                        "← Results",
                        true,
                        false,
                        ItemAction::Back,
                        cx,
                    ))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(item.item_name.clone()),
                    )
                    .child(chip(
                        match item.barcode.as_deref() {
                            Some(barcode) if !barcode.trim().is_empty() => {
                                format!("Barcode {barcode}")
                            }
                            _ => "No barcode".to_string(),
                        },
                        theme::ink_soft(),
                        theme::panel(),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(stat("On hand", item.on_hand.clone(), theme::ink()))
                    .child(stat("Net sold", item.sold.clone(), theme::ink_soft())),
            )
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(
                        "On hand is the current item_stock quantity; net sold is the sum of posted sale movements. Movements are the completed purchase and sale bills that changed this item.",
                    ),
            )
    }

    fn render_results_header(&self) -> Div {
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
            .child(header_cell("On hand", QUANTITY_WIDTH))
            .child(header_cell("Sold", QUANTITY_WIDTH))
    }

    fn render_movements_header(&self) -> Div {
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
            .child(header_cell("Bill date", DATE_WIDTH))
            .child(header_cell("Qty Δ", QUANTITY_WIDTH))
            .child(header_cell("Posted", POSTED_WIDTH))
    }

    fn render_table_header(&self) -> Div {
        if self.selected.is_some() {
            self.render_movements_header()
        } else {
            self.render_results_header()
        }
    }

    /// The page's single vertical scroll region. It contains either the result
    /// rows or the selected item's movement rows — never both, never nested.
    fn render_rows(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let body = match &self.selected {
            Some(item) => self.render_movement_rows(item, cx),
            None => self.render_result_rows(cx),
        };
        div()
            .id("item-search-row-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(body)
    }

    fn render_result_rows(&self, cx: &mut Context<Self>) -> Div {
        let mut body = div().flex().flex_col();
        if self.results.is_empty() {
            body = body.child(
                div()
                    .px_4()
                    .py_4()
                    .text_size(px(10.5))
                    .text_color(theme::ink_muted())
                    .child(if self.query.read(cx).content().trim().is_empty() {
                        "No active catalog item exists yet. Completing a purchase or sale creates catalog and stock rows."
                    } else {
                        "No active item matches this name or barcode. Change the query or clear it to list the catalog."
                    }),
            );
        } else {
            body = body.children(
                self.results
                    .iter()
                    .map(|row| self.render_result_row(row, cx)),
            );
        }
        body
    }

    fn render_result_row(&self, row: &ItemSearchResult, cx: &mut Context<Self>) -> Stateful<Div> {
        let item_id = row.item_id;
        div()
            .id(SharedString::from(format!("item-search-row-{item_id}")))
            .flex()
            .items_center()
            .h(px(30.))
            .px_4()
            .border_b_1()
            .border_color(theme::border())
            .cursor_pointer()
            .hover(|this| this.bg(theme::panel_alt()))
            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                this.load_detail(item_id, cx);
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
                None,
            ))
            .child(body_cell(row.on_hand.clone(), QUANTITY_WIDTH, None))
            .child(body_cell(row.sold.clone(), QUANTITY_WIDTH, None))
    }

    fn render_movement_rows(&self, item: &SelectedItem, cx: &mut Context<Self>) -> Div {
        let mut body = div().flex().flex_col();
        if item.movements.is_empty() {
            body = body.child(
                div()
                    .px_4()
                    .py_4()
                    .text_size(px(10.5))
                    .text_color(theme::ink_muted())
                    .child(
                        "No completed purchase or sale has moved this item yet. Draft bills never change stock.",
                    ),
            );
        } else {
            body = body.children(
                item.movements
                    .iter()
                    .map(|movement| self.render_movement_row(movement, cx)),
            );
        }
        body
    }

    fn render_movement_row(
        &self,
        movement: &ItemMovement,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let kind = movement.kind;
        let document_id = movement.document_id;
        let reduction = movement.quantity_delta.trim_start().starts_with('-');
        let delta_color = if reduction {
            theme::danger()
        } else {
            theme::accent()
        };
        div()
            .id(SharedString::from(format!(
                "item-movement-{}-{document_id}-{}",
                kind_key(kind),
                movement.revision
            )))
            .flex()
            .items_center()
            .h(px(30.))
            .px_4()
            .border_b_1()
            .border_color(theme::border())
            .cursor_pointer()
            .hover(|this| this.bg(theme::panel_alt()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.activate_movement(kind, document_id, window, cx);
            }))
            .child(body_cell(
                kind_label(kind),
                KIND_WIDTH,
                Some(theme::ink_soft()),
            ))
            .child(body_cell(
                non_blank(&movement.number),
                NUMBER_WIDTH,
                Some(theme::ink_soft()),
            ))
            .child(body_cell(
                movement
                    .party_name
                    .as_deref()
                    .map(non_blank)
                    .unwrap_or_else(|| "—".to_string()),
                PARTY_WIDTH,
                Some(theme::ink_soft()),
            ))
            .child(body_cell(
                non_blank(&movement.bill_date),
                DATE_WIDTH,
                Some(theme::ink_soft()),
            ))
            .child(body_cell(
                movement.quantity_delta.clone(),
                QUANTITY_WIDTH,
                Some(delta_color),
            ))
            .child(body_cell(
                format_timestamp(movement.posted_at_ms),
                POSTED_WIDTH,
                Some(theme::ink_muted()),
            ))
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

impl Render for ItemSearchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::app_bg())
            .text_color(theme::ink())
            .text_size(px(12.))
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_focus_prev))
            .child(self.render_heading(cx))
            .child(self.render_search(cx));
        if let Some(item) = self.selected.clone() {
            root = root.child(self.render_detail_header(&item, cx));
        }
        root.child(self.render_table_header())
            .child(self.render_rows(cx))
            .child(self.render_status())
    }
}

// ---------------------------------------------------------------------------
// Small Item-search-local primitives
// ---------------------------------------------------------------------------

const BARCODE_WIDTH: f32 = 132.;
const QUANTITY_WIDTH: f32 = 78.;
const KIND_WIDTH: f32 = 70.;
const NUMBER_WIDTH: f32 = 110.;
const PARTY_WIDTH: f32 = 190.;
const DATE_WIDTH: f32 = 92.;
const POSTED_WIDTH: f32 = 156.;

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

fn stat(label: &'static str, value: String, color: gpui::Rgba) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(caption(label))
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(value),
        )
}

fn action_button(
    label: &'static str,
    enabled: bool,
    primary: bool,
    action: ItemAction,
    cx: &mut Context<ItemSearchView>,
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
            "item-search-action-{}",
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
            if !enabled {
                return;
            }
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

fn body_cell(text: impl Into<SharedString>, width: f32, color: Option<gpui::Rgba>) -> Div {
    div()
        .w(px(width))
        .px_2()
        .text_size(px(10.5))
        .text_color(color.unwrap_or_else(theme::ink_soft))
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

fn kind_label(kind: HistoryDocumentKind) -> &'static str {
    match kind {
        HistoryDocumentKind::Purchase => "Purchase",
        HistoryDocumentKind::Sale => "Sale",
    }
}

fn kind_key(kind: HistoryDocumentKind) -> &'static str {
    match kind {
        HistoryDocumentKind::Purchase => "purchase",
        HistoryDocumentKind::Sale => "sale",
    }
}

/// Civil UTC timestamp, matching the Stock page's movement-time formatting
/// (no date library, no locale assumptions).
fn format_timestamp(milliseconds: i64) -> String {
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

    #[test]
    fn timestamps_are_day_first_utc() {
        assert_eq!(format_timestamp(0), "01/01/1970 00:00:00 UTC");
        assert_eq!(format_timestamp(86400000), "02/01/1970 00:00:00 UTC");
    }

    #[test]
    fn movement_reductions_are_detected_from_the_posted_sign() {
        assert!("-2".trim_start().starts_with('-'));
        assert!(!"5".trim_start().starts_with('-'));
    }

    #[test]
    fn labels_cover_both_document_kinds_and_blank_cells() {
        assert_eq!(kind_label(HistoryDocumentKind::Purchase), "Purchase");
        assert_eq!(kind_label(HistoryDocumentKind::Sale), "Sale");
        assert_eq!(kind_key(HistoryDocumentKind::Purchase), "purchase");
        assert_eq!(kind_key(HistoryDocumentKind::Sale), "sale");
        assert_eq!(non_blank(" "), "—");
        assert_eq!(non_blank("S-1"), "S-1");
    }
}
