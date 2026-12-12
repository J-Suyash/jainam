//! Read-only combined party Ledger page.
//!
//! Every value on this page comes from [`LocalStore::ledger_book`] /
//! [`LedgerBook`]; nothing is recomputed or posted in the GUI. One row group per
//! party carries the party's supplier/customer badge and signed closing
//! balance, followed by that party's completed bills in the read model's
//! chronological order: bill date, reference (supplier invoice number or sale
//! number), document kind, bill total, each applied payment (method + amount),
//! paid total, the unsigned outstanding for that bill, and the signed running
//! balance after the bill.
//!
//! # Sign convention (from the read model)
//!
//! `LedgerEntry::balance` is unsigned per-bill outstanding. A party's closing
//! balance and each entry's `running_balance` are signed:
//!
//! * **positive** = Jainam owes the supplier (payable),
//! * **negative** = the customer owes Jainam (receivable).
//!
//! The summary row shows total payable, total receivable (always a
//! nonnegative magnitude) and the signed net balance. The page never invents a
//! settlement: a party that is both a supplier and a customer keeps the single
//! combined signed balance the read model produced.
//!
//! # Scope
//!
//! The read model already excludes drafts and walk-in cash sales, so this page
//! simply renders what it returns. Only a completed purchase bill or a
//! completed credit sale contributes an entry; there are no ledger rows to
//! create, edit, or post here.
//!
//! The page registers no key bindings and owns no text input, so ordinary
//! typing and scanner input cannot trigger anything on it.

use gpui::{
    ClickEvent, Context, Div, FontWeight, Render, Rgba, SharedString, Stateful, Window, div,
    prelude::*, px,
};
use jainam_inventory::pricing;
use jainam_inventory::storage::{
    LedgerBook, LedgerDocumentKind, LedgerEntry, LedgerParty, LedgerPartyKind, LedgerPayment,
    LocalStore,
};
use rust_decimal::Decimal;

use super::theme;

/// Column widths for one bill row. The payments column absorbs the remaining
/// width so the row survives a narrow content area without a second scroller.
const DATE_WIDTH: f32 = 84.;
const REFERENCE_WIDTH: f32 = 118.;
const KIND_WIDTH: f32 = 82.;
const BILL_TOTAL_WIDTH: f32 = 100.;
const PAID_WIDTH: f32 = 92.;
const BILL_BALANCE_WIDTH: f32 = 104.;
const RUNNING_WIDTH: f32 = 132.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusKind {
    Info,
    Error,
}

/// Read-only ledger page entity.
pub struct LedgerView {
    local_store: Option<LocalStore>,
    /// `None` until a successful read (and after any read failure).
    book: Option<LedgerBook>,
    status_text: String,
    status_kind: StatusKind,
}

impl LedgerView {
    /// Build the page and load the book once. The shell keeps this entity alive
    /// across page switches; `None` (the database could not be opened) is shown
    /// as an inline message instead of panicking.
    ///
    /// Both a plain [`LocalStore`] and the shell's `Option<LocalStore>` are
    /// accepted so the caller can pass whichever it already owns.
    pub fn new(local_store: impl Into<Option<LocalStore>>, _cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            local_store: local_store.into(),
            book: None,
            status_text:
                "The party ledger is a read-only view over completed purchase bills and credit sales. Nothing is posted from this page."
                    .to_string(),
            status_kind: StatusKind::Info,
        };
        view.load();
        view
    }

    /// Re-read the derived book. The shell calls this whenever the page becomes
    /// active so bills completed on another page appear immediately.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load();
        cx.notify();
    }

    /// The Ledger page is read-only and owns no editable field, so there is
    /// nothing to focus. The shell calls this uniformly with the other pages.
    pub fn focus_initial(&self, _window: &mut Window, _cx: &mut Context<Self>) {}

    /// Pure read: never writes a document, payment, stock row or audit event.
    fn load(&mut self) {
        let Some(store) = self.local_store.as_ref() else {
            self.book = None;
            self.status_text =
                "The local inventory database is unavailable, so the party ledger cannot be read."
                    .to_string();
            self.status_kind = StatusKind::Error;
            return;
        };
        match store.ledger_book() {
            Ok(book) => {
                let bills: usize = book.parties.iter().map(|party| party.entries.len()).sum();
                self.status_text = format!(
                    "Ledger loaded · {} party(ies) · {} completed bill(s). Read-only: nothing is posted from this page.",
                    book.parties.len(),
                    bills
                );
                self.book = Some(book);
                self.status_kind = StatusKind::Info;
            }
            Err(error) => {
                self.book = None;
                self.status_text = format!("Party ledger could not be read: {error}");
                self.status_kind = StatusKind::Error;
            }
        }
    }

    /// Inline read status, in the same footer style as the Stock and History
    /// pages: informational after a load, danger-coloured for a read failure.
    fn render_status(&self) -> Div {
        let color = match self.status_kind {
            StatusKind::Info => theme::ink_soft(),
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

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn render_heading(&self, cx: &mut Context<Self>) -> Div {
        let parties = self
            .book
            .as_ref()
            .map(|book| book.parties.len())
            .unwrap_or(0);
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
                            .child("Ledger"),
                    )
                    .child(chip(
                        "Suppliers + customers · read-only",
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
                            .child(format!("{parties} party(ies)")),
                    )
                    .child(refresh_button(cx)),
            )
    }

    /// Compact fixed summary row: total payable, total receivable, signed net.
    fn render_summary(&self) -> Div {
        let (payable, receivable, net) = match self.book.as_ref() {
            Some(book) => (
                Some(book.total_payable),
                Some(book.total_receivable),
                Some(book.net_balance),
            ),
            None => (None, None, None),
        };
        let net_note = net
            .map(|value| format!("net {}", balance_nature(value)))
            .unwrap_or_else(|| "not available".to_string());
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(summary_box(
                "Total payable",
                optional_money(payable),
                "Jainam owes suppliers",
                theme::warning(),
            ))
            .child(summary_box(
                "Total receivable",
                optional_money(receivable),
                "Customers owe Jainam",
                theme::accent(),
            ))
            .child(summary_box(
                "Net balance",
                optional_money(net),
                net_note,
                net.map(balance_color).unwrap_or_else(theme::ink_soft),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(240.))
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(
                        "Signed balances: positive = Jainam owes the supplier (payable); negative = the customer owes Jainam (receivable). Bill balance is the unsigned outstanding for one bill. Drafts and walk-in cash sales never appear here.",
                    ),
            )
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
            .child(header_cell("Date", DATE_WIDTH))
            .child(header_cell("Reference", REFERENCE_WIDTH))
            .child(header_cell("Kind", KIND_WIDTH))
            .child(header_cell("Bill total", BILL_TOTAL_WIDTH))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::ink_soft())
                    .child("Payments"),
            )
            .child(header_cell("Paid", PAID_WIDTH))
            .child(header_cell("Bill balance", BILL_BALANCE_WIDTH))
            .child(header_cell("Running balance", RUNNING_WIDTH))
    }

    /// The page's only vertical scroll container: every party group and every
    /// bill row lives inside it, and the heading/summary/header stay fixed.
    fn render_book(&self) -> Stateful<Div> {
        let mut body = div().flex().flex_col();
        match self.book.as_ref() {
            Some(book) if book.parties.is_empty() => {
                body = body.child(empty_message(
                    "No party has a completed bill balance yet. Completing a purchase bill or a credit sale adds its party here; drafts and walk-in cash sales never do.",
                ));
            }
            Some(book) => {
                body = body.children(
                    book.parties
                        .iter()
                        .enumerate()
                        .map(|(index, party)| self.render_party(index, party)),
                );
                body = body.child(
                    div()
                        .px_4()
                        .py_2()
                        .text_size(px(9.5))
                        .text_color(theme::ink_muted())
                        .child(format!(
                            "End of ledger · {} party(ies).",
                            book.parties.len()
                        )),
                );
            }
            None => {
                body = body.child(empty_message(
                    "The party ledger is not loaded. Use Refresh after the local inventory database is available.",
                ));
            }
        }
        div()
            .id("ledger-book-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(body)
    }

    fn render_party(&self, index: usize, party: &LedgerParty) -> Stateful<Div> {
        div()
            .id(SharedString::from(format!("ledger-party-{index}")))
            .flex()
            .flex_col()
            .child(self.render_party_header(party))
            .children(party.entries.iter().map(render_entry))
    }

    fn render_party_header(&self, party: &LedgerParty) -> Div {
        let balance = party.closing_balance;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_4()
            .py_1p5()
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::ink())
                    .child(party.party_name.clone()),
            )
            .child(badge(party.party_kind))
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(entry_count(party.entries.len())),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child("Closing balance"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(balance_color(balance))
                    .child(money(balance)),
            )
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(balance_nature(balance)),
            )
    }
}

impl Render for LedgerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::app_bg())
            .text_color(theme::ink())
            .text_size(px(12.))
            .child(self.render_heading(cx))
            .child(self.render_summary())
            .child(self.render_table_header())
            .child(self.render_book())
            .child(self.render_status())
    }
}

// ---------------------------------------------------------------------------
// Small Ledger-local primitives (kept local to avoid touching shared modules)
// ---------------------------------------------------------------------------

/// One completed bill row. It is rendered inside the page's single scroll
/// region; payments stack vertically so each method and amount stays visible.
fn render_entry(entry: &LedgerEntry) -> Div {
    div()
        .flex()
        .items_start()
        .px_4()
        .py_1p5()
        .border_b_1()
        .border_color(theme::border())
        .child(body_cell(
            non_blank(&entry.bill_date),
            DATE_WIDTH,
            theme::ink_soft(),
            FontWeight::NORMAL,
        ))
        .child(body_cell(
            non_blank(&entry.reference),
            REFERENCE_WIDTH,
            theme::ink(),
            FontWeight::MEDIUM,
        ))
        .child(body_cell(
            document_kind_label(entry.document_kind),
            KIND_WIDTH,
            theme::ink_soft(),
            FontWeight::NORMAL,
        ))
        .child(body_cell(
            money(entry.bill_total),
            BILL_TOTAL_WIDTH,
            theme::ink_soft(),
            FontWeight::NORMAL,
        ))
        .child(payments_cell(entry))
        .child(body_cell(
            money(entry.paid),
            PAID_WIDTH,
            theme::ink_soft(),
            FontWeight::NORMAL,
        ))
        .child(body_cell(
            money(entry.balance),
            BILL_BALANCE_WIDTH,
            theme::ink_soft(),
            FontWeight::NORMAL,
        ))
        .child(body_cell(
            money(entry.running_balance),
            RUNNING_WIDTH,
            balance_color(entry.running_balance),
            FontWeight::SEMIBOLD,
        ))
}

fn payments_cell(entry: &LedgerEntry) -> Div {
    let mut cell = div().flex_1().min_w_0().px_2();
    if entry.payments.is_empty() {
        cell = cell.child(
            div()
                .text_size(px(10.5))
                .text_color(theme::ink_soft())
                .child("—"),
        );
    } else {
        cell = cell.children(entry.payments.iter().map(|payment| {
            div()
                .text_size(px(9.5))
                .text_color(theme::ink_soft())
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(payment_line(payment))
        }));
    }
    cell
}

fn summary_box(
    label: &'static str,
    value: String,
    note: impl Into<SharedString>,
    color: Rgba,
) -> Div {
    let note: SharedString = note.into();
    div()
        .min_w(px(190.))
        .flex()
        .flex_col()
        .gap_0p5()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(theme::border())
        .bg(theme::app_bg())
        .child(
            div()
                .text_size(px(9.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::ink_muted())
                .child(label),
        )
        .child(
            div()
                .text_size(px(16.))
                .font_weight(FontWeight::BOLD)
                .text_color(color)
                .whitespace_nowrap()
                .child(value),
        )
        .child(
            div()
                .text_size(px(9.))
                .text_color(theme::ink_muted())
                .child(note),
        )
}

fn refresh_button(cx: &mut Context<LedgerView>) -> Stateful<Div> {
    div()
        .id("ledger-refresh")
        .flex()
        .items_center()
        .justify_center()
        .h(px(24.))
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(theme::border())
        .bg(theme::panel())
        .text_color(theme::ink_soft())
        .text_size(px(9.5))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|this| this.bg(theme::panel_alt()))
        .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| this.refresh(cx)))
        .child("Refresh")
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

fn body_cell(text: impl Into<SharedString>, width: f32, color: Rgba, weight: FontWeight) -> Div {
    div()
        .w(px(width))
        .px_2()
        .text_size(px(10.5))
        .font_weight(weight)
        .text_color(color)
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(text.into())
}

fn badge(kind: LedgerPartyKind) -> Div {
    let (fg, bg) = party_kind_tone(kind);
    div()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(px(9.))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .child(party_kind_badge(kind))
}

fn chip(text: impl Into<SharedString>, fg: Rgba, bg: Rgba) -> Div {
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

fn empty_message(text: &'static str) -> Div {
    div()
        .px_4()
        .py_4()
        .text_size(px(10.5))
        .text_color(theme::ink_muted())
        .child(text)
}

// ---------------------------------------------------------------------------
// Pure formatting/labelling helpers
// ---------------------------------------------------------------------------

/// Money through the shared presentation helper so every page formats rupees
/// identically: two decimals, `₹` prefix, and a leading `-` for negatives.
fn money(value: Decimal) -> String {
    pricing::currency(value)
}

fn optional_money(value: Option<Decimal>) -> String {
    value.map(money).unwrap_or_else(|| "—".to_string())
}

/// Human label for the read model's party classification. The combined party
/// keeps one ledger row, so the badge names both sides.
fn party_kind_badge(kind: LedgerPartyKind) -> &'static str {
    match kind {
        LedgerPartyKind::Supplier => "Supplier",
        LedgerPartyKind::Customer => "Customer",
        LedgerPartyKind::SupplierAndCustomer => "Supplier & customer",
    }
}

fn party_kind_tone(kind: LedgerPartyKind) -> (Rgba, Rgba) {
    match kind {
        LedgerPartyKind::Supplier => (theme::accent(), theme::accent_soft()),
        LedgerPartyKind::Customer => (theme::warning(), theme::warning_soft()),
        LedgerPartyKind::SupplierAndCustomer => (theme::ink_soft(), theme::panel_alt()),
    }
}

/// Signed balance wording from the read model's convention: positive is a
/// payable to the party, negative is a receivable from the party.
fn balance_nature(value: Decimal) -> &'static str {
    if value > Decimal::ZERO {
        "payable"
    } else if value < Decimal::ZERO {
        "receivable"
    } else {
        "settled"
    }
}

/// Payables tinted as money going out, receivables as money due in. Zero stays
/// neutral so a settled party is never mistaken for a balance.
fn balance_color(value: Decimal) -> Rgba {
    if value > Decimal::ZERO {
        theme::warning()
    } else if value < Decimal::ZERO {
        theme::accent()
    } else {
        theme::ink_soft()
    }
}

fn document_kind_label(kind: LedgerDocumentKind) -> &'static str {
    match kind {
        LedgerDocumentKind::Purchase => "Purchase",
        LedgerDocumentKind::Sale => "Credit sale",
    }
}

/// Known stored payment-method keys are canonicalised; anything else is shown
/// exactly as stored (trimmed), never rewritten.
fn payment_method_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cash" => "Cash".to_string(),
        "upi" => "UPI".to_string(),
        "bank" => "Bank".to_string(),
        "card" => "Card".to_string(),
        "cheque" => "Cheque".to_string(),
        "other" => "Other".to_string(),
        _ => raw.trim().to_string(),
    }
}

/// One payment as method then amount, keeping the free-text reference when the
/// user recorded one.
fn payment_line(payment: &LedgerPayment) -> String {
    let method = payment_method_label(&payment.method);
    let amount = money(payment.amount);
    let reference = payment.reference.trim();
    if reference.is_empty() {
        format!("{method} {amount}")
    } else {
        format!("{method} {amount} · {reference}")
    }
}

fn entry_count(count: usize) -> String {
    if count == 1 {
        "1 bill".to_string()
    } else {
        format!("{count} bills")
    }
}

fn non_blank(text: &str) -> String {
    if text.trim().is_empty() {
        "—".to_string()
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn party_badges_name_each_classification() {
        assert_eq!(party_kind_badge(LedgerPartyKind::Supplier), "Supplier");
        assert_eq!(party_kind_badge(LedgerPartyKind::Customer), "Customer");
        assert_eq!(
            party_kind_badge(LedgerPartyKind::SupplierAndCustomer),
            "Supplier & customer"
        );
    }

    #[test]
    fn signed_balances_are_labelled_payable_or_receivable() {
        assert_eq!(balance_nature(Decimal::from(160)), "payable");
        assert_eq!(balance_nature(Decimal::from(-100)), "receivable");
        assert_eq!(balance_nature(Decimal::ZERO), "settled");
    }

    #[test]
    fn money_matches_the_shared_currency_format() {
        assert_eq!(money(Decimal::new(123450, 2)), "₹1234.50");
        assert_eq!(money(Decimal::new(-300, 2)), "-₹3.00");
        assert_eq!(money(Decimal::ZERO), "₹0.00");
        assert_eq!(optional_money(None), "—");
    }

    #[test]
    fn payment_lines_show_method_then_amount_and_optional_reference() {
        let mut payment = LedgerPayment {
            payment_id: Uuid::nil(),
            method: "upi".to_string(),
            amount: Decimal::from(50),
            reference: "ref-upi".to_string(),
        };
        assert_eq!(payment_line(&payment), "UPI ₹50.00 · ref-upi");
        payment.method = "Cash".to_string();
        payment.reference = "  ".to_string();
        assert_eq!(payment_line(&payment), "Cash ₹50.00");
        payment.method = "wallet".to_string();
        assert_eq!(payment_line(&payment), "wallet ₹50.00");
    }

    #[test]
    fn credit_sales_are_named_as_credit_sales() {
        assert_eq!(
            document_kind_label(LedgerDocumentKind::Purchase),
            "Purchase"
        );
        assert_eq!(document_kind_label(LedgerDocumentKind::Sale), "Credit sale");
    }

    #[test]
    fn blank_references_and_dates_render_dashes() {
        assert_eq!(non_blank("  "), "—");
        assert_eq!(non_blank("P-1"), "P-1");
        assert_eq!(entry_count(1), "1 bill");
        assert_eq!(entry_count(3), "3 bills");
    }
}
