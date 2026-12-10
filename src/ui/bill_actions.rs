//! Shared keyboard actions and key bindings for bill-entry pages.
//!
//! The action set below describes generic bill-entry navigation: focus
//! cycling, dismissing overlays, autocomplete navigation, and the
//! secondary-chord bill actions. It is defined exactly once here so the
//! purchase page keeps its precise v1.0.0 bindings (imported from this
//! module) and the future sale page can adopt the same action names without
//! re-registering or shadowing anything.
//!
//! Only non-printing keys and modifier chords are bound. Printable characters
//! remain native text input, so scanner input and ordinary typing can never
//! trigger a shortcut. Up/Down only ever navigate an open autocomplete menu;
//! they do not move focus.

use gpui::{App, KeyBinding, actions};

actions!(
    jainam_app,
    [
        FocusNext,
        FocusPrev,
        Dismiss,
        NextField,
        AddItem,
        FocusSearch,
        SaveDraft,
        SuggestionPrev,
        SuggestionNext
    ]
);

/// Bind the shared bill-entry keymap. Called once during app startup from
/// `ui::bind_keys` (via the `purchase_entry::bind_keys` wrapper) so the
/// registration order matches v1.0.0: text-input bindings first, then the
/// bill-entry actions.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrev, None),
        KeyBinding::new("escape", Dismiss, None),
        KeyBinding::new("enter", NextField, Some("TextInput")),
        KeyBinding::new("secondary-enter", AddItem, None),
        KeyBinding::new("secondary-f", FocusSearch, None),
        KeyBinding::new("up", SuggestionPrev, None),
        KeyBinding::new("down", SuggestionNext, None),
    ]);
}
