pub mod purchase_entry;
pub mod text_input;
pub mod theme;

use gpui::App;

/// Register the keyboard map for the purchase-entry shell.
///
/// Only non-printing keys and modifier combinations are bound here. Printable
/// characters remain native text input, so scanner/typewriter input can never
/// trigger a shortcut.
pub fn bind_keys(cx: &mut App) {
    text_input::bind_keys(cx);
    purchase_entry::bind_keys(cx);
}
