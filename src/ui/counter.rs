//! Common layout for supplier bills and the sales counter. Each column owns
//! its vertical scroll; the line table only scrolls horizontally.
use super::{icons::icon, theme};
use gpui::{Div, FontWeight, SharedString, Window, div, prelude::*, px};

pub fn workspace(
    window: &Window,
    heading: Div,
    entry: Div,
    totals: Div,
    payments: Div,
    actions: Div,
) -> Div {
    let split = window.viewport_size().width >= px(1240.);
    let checkout = div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_2()
        .child(totals)
        .child(payments);
    let entry = div()
        .id("bill-entry-scroll")
        .flex_1()
        .min_h_0()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .overflow_y_scroll()
        .pb_3()
        .child(entry);
    let body = div().flex_1().min_h_0().flex().gap_3().px_3();
    let body = if split {
        body.child(entry).child(
            div()
                .id("checkout-scroll")
                .w(px(322.))
                .flex_none()
                .min_h_0()
                .overflow_y_scroll()
                .pb_3()
                .child(checkout),
        )
    } else {
        body.child(entry.child(checkout))
    };
    div()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .flex()
        .flex_col()
        .child(heading.px_4().flex_none())
        .child(body)
        .child(actions)
}

pub fn panel() -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .px_3()
        .py_2()
        .rounded_lg()
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border())
}

pub fn title(symbol: &'static str, label: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(14.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::ink())
        .child(icon(symbol, 17., theme::accent()))
        .child(label.into())
}

pub fn summary_row(label: &'static str, value: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .text_size(px(12.))
        .text_color(theme::ink_soft())
        .child(label)
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::ink())
                .child(value.into()),
        )
}

pub fn total(label: &'static str, value: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap_1()
        .py_1()
        .text_size(px(12.))
        .text_color(theme::ink_soft())
        .child(label)
        .child(
            div()
                .text_size(px(21.))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::accent())
                .child(value.into()),
        )
}

pub fn empty_lines() -> Div {
    div()
        .h(px(80.))
        .flex()
        .items_center()
        .justify_center()
        .gap_3()
        .text_color(theme::ink_muted())
        .child(icon("barcode", 26., theme::ink_muted()))
        .child("Scan a barcode or enter an item above to start this bill.")
}
