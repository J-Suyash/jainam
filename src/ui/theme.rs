//! Warm, dense desktop palette for the Jainam purchase-entry page.
//!
//! Colours are deliberately muted: warm paper background, dark green-black ink,
//! and a forest-green accent. No gradients or decorative illustration.

use gpui::{Rgba, rgb, rgba};

pub const APP_BG: u32 = 0xF4F1E8;
pub const PANEL: u32 = 0xFBF9F4;
pub const PANEL_ALT: u32 = 0xF0ECE1;
pub const SIDEBAR: u32 = 0xEBE6D8;

pub const INK: u32 = 0x23261F;
pub const INK_SOFT: u32 = 0x4B5147;
pub const INK_MUTED: u32 = 0x7C8175;

pub const BORDER: u32 = 0xD9D2C3;

pub const ACCENT: u32 = 0x2F5D46;
pub const ACCENT_HOVER: u32 = 0x3A7056;
pub const ACCENT_SOFT: u32 = 0xE3EDE6;
pub const ACCENT_SOFT_2: u32 = 0xD2E3D7;

pub const DANGER: u32 = 0x9A3F32;
pub const DANGER_SOFT: u32 = 0xF6E4E0;
pub const WARNING: u32 = 0x8A611B;
pub const WARNING_SOFT: u32 = 0xF7EED9;
/// Solid confirmation green used for a successfully saved party button and the
/// success toast. Distinct from the forest-green [`ACCENT`] so "saved" is
/// unmistakable, and dark enough for white text.
pub const SUCCESS: u32 = 0x2E7D32;
pub const SUCCESS_HOVER: u32 = 0x256B29;

pub const FIELD_BG: u32 = 0xFFFDFA;
pub const WHITE: u32 = 0xFFFFFF;

pub fn app_bg() -> Rgba {
    rgb(APP_BG)
}

pub fn panel() -> Rgba {
    rgb(PANEL)
}

pub fn panel_alt() -> Rgba {
    rgb(PANEL_ALT)
}

pub fn sidebar() -> Rgba {
    rgb(SIDEBAR)
}

pub fn ink() -> Rgba {
    rgb(INK)
}

pub fn ink_soft() -> Rgba {
    rgb(INK_SOFT)
}

pub fn ink_muted() -> Rgba {
    rgb(INK_MUTED)
}

pub fn border() -> Rgba {
    rgb(BORDER)
}

pub fn accent() -> Rgba {
    rgb(ACCENT)
}

pub fn accent_hover() -> Rgba {
    rgb(ACCENT_HOVER)
}

pub fn accent_soft() -> Rgba {
    rgb(ACCENT_SOFT)
}

pub fn accent_soft_2() -> Rgba {
    rgb(ACCENT_SOFT_2)
}

pub fn danger() -> Rgba {
    rgb(DANGER)
}

pub fn danger_soft() -> Rgba {
    rgb(DANGER_SOFT)
}

pub fn warning() -> Rgba {
    rgb(WARNING)
}

pub fn warning_soft() -> Rgba {
    rgb(WARNING_SOFT)
}

/// Solid success green for a completed manual party save.
pub fn success() -> Rgba {
    rgb(SUCCESS)
}

/// Slightly darker success green for hover/pressed feedback.
pub fn success_hover() -> Rgba {
    rgb(SUCCESS_HOVER)
}

/// Ink for text drawn on [`success`]: white for contrast.
pub fn success_ink() -> Rgba {
    white()
}

pub fn field_bg() -> Rgba {
    rgb(FIELD_BG)
}

pub fn white() -> Rgba {
    rgb(WHITE)
}

pub fn selection() -> Rgba {
    rgba(0x2F5D4633)
}
