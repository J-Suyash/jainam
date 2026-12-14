pub mod bill_actions;
mod counter;
pub mod credit_notes;
pub mod history_view;
pub mod icons;
pub mod item_search;
pub mod ledger_view;
pub mod purchase_entry;
pub mod return_entry;
pub mod sale_entry;
pub mod shell;
pub mod stock_view;
pub mod text_input;
pub mod theme;

use gpui::App;

/// Register the keyboard map for the application shell.
///
/// Only non-printing keys and modifier combinations are bound here. Printable
/// characters remain native text input, so scanner/typewriter input can never
/// trigger a shortcut. The bill-entry bindings live in `bill_actions` and are
/// reached through `purchase_entry::bind_keys`, which keeps the v1.0.0
/// registration order; the shell itself binds nothing, so it never shadows a
/// page's keys.
pub fn bind_keys(cx: &mut App) {
    text_input::bind_keys(cx);
    purchase_entry::bind_keys(cx);
}
