//! A small, reusable native single-line text input for GPUI 0.2.2.
//!
//! Adapted from GPUI's `examples/input.rs`.
//! Copyright 2024 Zed Industries, Inc. Licensed under Apache-2.0.
//! The original example depends on `unicode-segmentation`; this copy uses
//! `char_indices` so it needs no additional crate. Cursor movement is therefore
//! by Unicode scalar value rather than full grapheme cluster. IME composition,
//! UTF-16 selection, clipboard, and marked text remain supported.
//!
//! Two additions sit on top of the example:
//! * Horizontal caret-follow scrolling clipped inside the compact field, so a
//!   long arbitrary name or scanner value stays navigable with arrows/home/end.
//! * An opt-in numeric mode ([`TextInput::set_numeric`]) that replaces a
//!   programmatically seeded all-zero decimal default (`0`, `0.00`, ...) on the
//!   first real edit while preserving deliberate zeros, decimals, signs,
//!   multi-character pastes, selected replacement, and IME marked text.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, KeyBinding, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, ShapedLine,
    SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill,
    point, prelude::*, px, relative, size,
};

use super::theme;

actions!(
    jainam_text_input,
    [
        Backspace,
        BackspaceWord,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        ShowCharacterPalette,
        Paste,
        Cut,
        Copy,
    ]
);

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    /// Horizontal scroll of the shaped line, in pixels, from the left edge of
    /// the visible field. Recomputed each frame so the caret stays in view.
    scroll_x: Pixels,
    /// Whether this field participates in all-zero default replacement.
    numeric: bool,
    /// True only while the visible text is still the untouched programmatic
    /// numeric default. Cleared by the first edit; never inferred from the text
    /// on focus, so a deliberately typed `0` is preserved.
    numeric_pristine: bool,
    /// When set together with [`Self::numeric_pristine`], the untouched default
    /// may be any value (for example the quantity default `1`), not just an
    /// all-zero decimal; the first real edit replaces it wholesale.
    pristine_covers_nonzero: bool,
    /// Force ASCII letters to capitals as they are typed (used for GSTIN).
    /// ASCII case changes preserve byte/UTF-16 offsets, so selection is stable.
    uppercase: bool,
}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            content: "".into(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            scroll_x: px(0.0),
            numeric: false,
            numeric_pristine: false,
            pristine_covers_nonzero: false,
            uppercase: false,
        }
    }

    pub fn content(&self) -> SharedString {
        self.content.clone()
    }

    pub fn handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    /// Enable or disable opt-in numeric default replacement.
    ///
    /// When enabled, a programmatic all-zero decimal default (for example `0`
    /// or `0.00`) is treated as pristine and is replaced wholesale by the first
    /// real edit. Non-zero programmatic values, deliberate typing, and ordinary
    /// text fields are unaffected. Order with [`Self::set_content`] does not
    /// matter: whichever call observes an all-zero numeric value establishes the
    /// pristine state.
    ///
    /// This is the integration seam the purchase-entry UI enables per field; it
    /// is intentionally unused from within this module.
    #[allow(dead_code)]
    pub fn set_numeric(&mut self, numeric: bool, cx: &mut Context<Self>) {
        self.numeric = numeric;
        self.numeric_pristine = numeric && is_zero_default(&self.content);
        self.pristine_covers_nonzero = false;
        cx.notify();
    }

    /// Mark the field's current programmatic content as a pristine default
    /// that the first real edit replaces wholesale, even when it is not an
    /// all-zero decimal (used for the quantity default `1`: typing `2`
    /// produces `2`, never `12`). Any later edit or programmatic
    /// [`Self::set_content`] clears the pristine state, so deliberate values
    /// are never rewritten.
    pub fn set_numeric_pristine_default(&mut self, cx: &mut Context<Self>) {
        self.numeric_pristine = true;
        self.pristine_covers_nonzero = true;
        cx.notify();
    }

    /// Force ASCII text to capitals on every edit and for restored content.
    /// GSTIN uses this so the field always reads in block letters. Non-ASCII
    /// characters are left untouched; ASCII case changing keeps offsets stable.
    pub fn set_uppercase(&mut self, uppercase: bool, cx: &mut Context<Self>) {
        self.uppercase = uppercase;
        if uppercase {
            let converted = self.content.to_ascii_uppercase();
            if converted != self.content.as_ref() {
                self.content = converted.into();
            }
        }
        cx.notify();
    }

    pub fn set_content(&mut self, content: impl Into<SharedString>, cx: &mut Context<Self>) {
        let content: SharedString = content.into();
        self.content = apply_case(&content, self.uppercase).into();
        let end = self.content.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.last_layout = None;
        self.last_bounds = None;
        self.scroll_x = px(0.0);
        self.numeric_pristine = self.numeric && is_zero_default(&self.content);
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.set_content("", cx);
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn backspace_word(&mut self, _: &BackspaceWord, window: &mut Window, cx: &mut Context<Self>) {
        let range = word_backspace_range(&self.content, self.selected_range.clone());
        self.replace_text_in_range(Some(self.range_to_utf16(&range)), "", window, cx);
        self.selection_reversed = false;
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = true;

        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }

        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        let view_x = f32::from(position.x - bounds.left());
        let scroll_x = f32::from(self.scroll_x);
        closest_offset_for_view_x(
            line.runs.iter().flat_map(|run| {
                run.glyphs
                    .iter()
                    .map(|glyph| (glyph.index, f32::from(glyph.position.x)))
            }),
            view_x,
            scroll_x,
            self.content.len(),
        )
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;

        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }

        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;

        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }

        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .char_indices()
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .char_indices()
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

/// Standard Ctrl+Backspace: selected text, or the previous word and trailing
/// whitespace. Byte offsets always land on Unicode character boundaries.
fn word_backspace_range(text: &str, selected: Range<usize>) -> Range<usize> {
    if !selected.is_empty() {
        return selected;
    }
    let end = selected.start;
    let mut start = end;
    let mut characters = text[..end].char_indices().rev().peekable();
    while let Some(&(offset, ch)) = characters.peek() {
        if !ch.is_whitespace() {
            break;
        }
        start = offset;
        characters.next();
    }
    if let Some((offset, ch)) = characters.next() {
        start = offset;
        let word = word_character(ch);
        for (offset, ch) in characters {
            if ch.is_whitespace() || word_character(ch) != word {
                break;
            }
            start = offset;
        }
    }
    start..end
}

fn word_character(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || (!ch.is_ascii() && !ch.is_whitespace())
}

/// True only for a numeric string that is a whole-number/decimal zero:
/// an optional leading sign, digits, and at most one decimal point, with every
/// digit equal to zero. `0`, `0.00`, `-0`, `+000.0000` qualify; `015`, `0.5`,
/// `-5`, empty strings, and anything containing other characters do not. This
/// guards the pristine-default replacement so barcodes, names, and value-bearing
/// numbers are never stripped of a meaningful zero.
fn is_zero_default(text: &str) -> bool {
    let body = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    let mut digits = 0usize;
    let mut dot_seen = false;
    for ch in body.chars() {
        match ch {
            '0' => digits += 1,
            '1'..='9' => return false,
            '.' if !dot_seen => dot_seen = true,
            _ => return false,
        }
    }
    digits > 0
}

/// Whether the current caret insertion should replace the pristine numeric
/// default. Only a non-empty insertion into an untouched default qualifies —
/// an all-zero decimal always, and any value when the field opted into a
/// non-zero pristine default — so deletions, IME unmarking, and ordinary text
/// edits never collapse the field.
fn should_replace_zero_default(
    numeric: bool,
    pristine: bool,
    covers_nonzero: bool,
    content: &str,
    new_text: &str,
) -> bool {
    numeric && pristine && !new_text.is_empty() && (covers_nonzero || is_zero_default(content))
}

/// Widen a replacement over the whole content when it replaces a pristine
/// default; otherwise leave the caller's range (caret or explicit selection)
/// untouched so selected replacement behaves natively.
fn effective_edit_range(
    range: Range<usize>,
    content_len: usize,
    replace_default: bool,
) -> Range<usize> {
    if replace_default {
        0..content_len
    } else {
        range
    }
}

/// Horizontal scroll needed to keep `caret_x` inside `[0, viewport_width]`,
/// clamped to the scrollable range of `content_width`. Used for every frame so
/// long names stay navigable while short fields never scroll.
fn caret_follow_scroll(
    caret_x: f32,
    content_width: f32,
    viewport_width: f32,
    current_scroll: f32,
) -> f32 {
    let max_scroll = (content_width - viewport_width).max(0.0);
    let mut scroll = current_scroll.clamp(0.0, max_scroll);
    let caret_in_view = caret_x - scroll;
    if caret_in_view < 0.0 {
        scroll = caret_x;
    } else if caret_in_view > viewport_width {
        scroll = caret_x - viewport_width;
    }
    scroll.clamp(0.0, max_scroll)
}

/// Convert a viewport-local x (relative to the field's left edge) into a
/// content-local x in the shaped line.
fn viewport_x_to_content_x(view_x: f32, scroll_x: f32) -> f32 {
    view_x + scroll_x
}

/// Convert a content-local x from the shaped line into a viewport-local x.
fn content_x_to_viewport_x(content_x: f32, scroll_x: f32) -> f32 {
    content_x - scroll_x
}

/// Character boundary closest to a viewport-local x, accounting for scroll.
/// Mirrors `LineLayout::closest_index_for_x` over ascending `(index, x)`
/// glyph boundaries so the mapping is unit-testable without a shaped line.
fn closest_offset_for_view_x<I>(
    boundaries: I,
    view_x: f32,
    scroll_x: f32,
    content_len: usize,
) -> usize
where
    I: IntoIterator<Item = (usize, f32)>,
{
    let content_x = viewport_x_to_content_x(view_x, scroll_x);
    let mut prev_index = 0usize;
    let mut prev_x = 0.0f32;
    for (index, glyph_x) in boundaries {
        if glyph_x >= content_x {
            return if glyph_x - content_x < content_x - prev_x {
                index
            } else {
                prev_index
            };
        }
        prev_index = index;
        prev_x = glyph_x;
    }
    content_len
}

/// Apply the field's opt-in block-letter mode. Only ASCII is folded; UTF-8
/// lengths (and therefore caret/selection offsets) stay unchanged.
fn apply_case(text: &str, uppercase: bool) -> String {
    if uppercase {
        text.to_ascii_uppercase()
    } else {
        text.to_owned()
    }
}

/// The input is single-line. Newlines/tabs from paste or IME are folded to
/// spaces; a replacement containing only those control characters is ignored so
/// Enter can be used for focus movement without inserting a newline.
fn single_line_replacement(text: &str) -> Option<String> {
    if text.is_empty() {
        return Some(String::new());
    }
    let mut has_visible = false;
    let mut result = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' | '\r' | '\t' => result.push(' '),
            _ => {
                has_visible = true;
                result.push(ch);
            }
        }
    }
    has_visible.then_some(result)
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(new_text) = single_line_replacement(new_text) else {
            return;
        };
        let new_text = apply_case(&new_text, self.uppercase);
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let replace_default = should_replace_zero_default(
            self.numeric,
            self.numeric_pristine,
            self.pristine_covers_nonzero,
            &self.content,
            &new_text,
        );
        let range = effective_edit_range(range, self.content.len(), replace_default);

        self.content =
            (self.content[0..range.start].to_owned() + &new_text + &self.content[range.end..])
                .into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.marked_range.take();
        self.numeric_pristine = false;
        self.pristine_covers_nonzero = false;
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(new_text) = single_line_replacement(new_text) else {
            return;
        };
        let new_text = apply_case(&new_text, self.uppercase);
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let replace_default = should_replace_zero_default(
            self.numeric,
            self.numeric_pristine,
            self.pristine_covers_nonzero,
            &self.content,
            &new_text,
        );
        let range = effective_edit_range(range, self.content.len(), replace_default);

        self.content =
            (self.content[0..range.start].to_owned() + &new_text + &self.content[range.end..])
                .into();
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .map(|new_range| new_range.start + range.start..new_range.end + range.end)
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());

        self.numeric_pristine = false;
        self.pristine_covers_nonzero = false;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let scroll_x = self.scroll_x;
        Some(Bounds::from_corners(
            point(
                bounds.left() + last_layout.x_for_index(range.start) - scroll_x,
                bounds.top(),
            ),
            point(
                bounds.left() + last_layout.x_for_index(range.end) - scroll_x,
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;

        assert_eq!(last_layout.text, self.content);
        let content_x =
            viewport_x_to_content_x(f32::from(point.x - line_point.x), f32::from(self.scroll_x));
        let utf8_index = last_layout.index_for_x(px(content_x))?;
        Some(self.offset_to_utf16(utf8_index))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_x: f32,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), theme::ink_muted().into())
        } else {
            (content, style.color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked_range) = input.marked_range.as_ref() {
            vec![
                TextRun {
                    len: marked_range.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked_range.end - marked_range.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len() - marked_range.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let content_width = f32::from(line.width);
        let viewport_width = f32::from(bounds.size.width);
        let caret_x = f32::from(line.x_for_index(cursor));
        let scroll_x = if input.focus_handle.is_focused(window) {
            caret_follow_scroll(
                caret_x,
                content_width,
                viewport_width,
                f32::from(input.scroll_x),
            )
        } else {
            f32::from(input.scroll_x).clamp(0.0, (content_width - viewport_width).max(0.0))
        };
        let to_view =
            |content_x: Pixels| px(content_x_to_viewport_x(f32::from(content_x), scroll_x));

        let cursor_pos = to_view(line.x_for_index(cursor));
        let (selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(bounds.left() + cursor_pos, bounds.top()),
                        size(px(2.), bounds.bottom() - bounds.top()),
                    ),
                    theme::accent(),
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            bounds.left() + to_view(line.x_for_index(selected_range.start)),
                            bounds.top(),
                        ),
                        point(
                            bounds.left() + to_view(line.x_for_index(selected_range.end)),
                            bounds.bottom(),
                        ),
                    ),
                    theme::selection(),
                )),
                None,
            )
        };
        PrepaintState {
            line: Some(line),
            cursor,
            selection,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection)
        }
        let line = prepaint.line.take().unwrap();
        let scroll_x = px(prepaint.scroll_x);
        line.paint(
            point(bounds.origin.x - scroll_x, bounds.origin.y),
            window.line_height(),
            window,
            cx,
        )
        .unwrap();

        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }

        self.input.update(cx, |input, _cx| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_x = scroll_x;
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        div()
            .flex()
            .items_center()
            .key_context("TextInput")
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::backspace_word))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .h(px(30.))
            .w_full()
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(gpui::rgb(0xC5D1DD))
            .bg(theme::field_bg())
            .text_size(px(13.))
            .line_height(px(18.))
            .text_color(theme::ink())
            .overflow_hidden()
            .when(focused, |this| {
                this.border_2()
                    .border_color(theme::accent())
                    .bg(theme::white())
            })
            .child(
                div()
                    .h_full()
                    .w_full()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .child(TextElement { input: cx.entity() }),
            )
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(input_key_bindings());
}

fn input_key_bindings() -> [KeyBinding; 13] {
    [
        KeyBinding::new("backspace", Backspace, None),
        KeyBinding::new("ctrl-backspace", BackspaceWord, Some("TextInput")),
        KeyBinding::new("delete", Delete, None),
        KeyBinding::new("left", Left, None),
        KeyBinding::new("right", Right, None),
        KeyBinding::new("shift-left", SelectLeft, None),
        KeyBinding::new("shift-right", SelectRight, None),
        KeyBinding::new("secondary-a", SelectAll, None),
        KeyBinding::new("secondary-v", Paste, None),
        KeyBinding::new("secondary-c", Copy, None),
        KeyBinding::new("secondary-x", Cut, None),
        KeyBinding::new("home", Home, None),
        KeyBinding::new("end", End, None),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gstin_uppercase_mode_preserves_offsets_and_unicode() {
        assert_eq!(apply_case("ab12z", true), "AB12Z");
        assert_eq!(apply_case("ab12z", false), "ab12z");
        // Non-ASCII is deliberately untouched.
        assert_eq!(apply_case("क a", true), "क A");
        for text in ["27abcde1234f1z5", "क", "a-1"] {
            assert_eq!(apply_case(text, true).len(), text.len());
        }
    }

    #[test]
    fn ctrl_backspace_is_registered_for_text_inputs() {
        let expected = KeyBinding::new("ctrl-backspace", BackspaceWord, Some("TextInput"));
        assert!(
            input_key_bindings()
                .iter()
                .any(|binding| binding.keystrokes() == expected.keystrokes()
                    && binding.action().name() == expected.action().name())
        );
    }

    #[test]
    fn word_delete_preserves_suffix_and_handles_selection_and_unicode() {
        assert_eq!(word_backspace_range("Class Eight Book", 16..16), 12..16);
        assert_eq!(word_backspace_range("Book   ", 7..7), 0..7);
        assert_eq!(word_backspace_range("9876543210", 10..10), 0..10);
        assert_eq!(word_backspace_range("ABC-123", 7..7), 4..7);
        assert_eq!(word_backspace_range("first second third", 12..12), 6..12);
        assert_eq!(
            word_backspace_range("नाम पुस्तक", "नाम पुस्तक".len().."नाम पुस्तक".len()),
            "नाम ".len().."नाम पुस्तक".len()
        );
        assert_eq!(word_backspace_range("selected", 1..5), 1..5);
        assert_eq!(word_backspace_range("", 0..0), 0..0);
    }

    fn close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.001,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn zero_default_detection_rejects_values_and_barcodes() {
        for text in ["0", "0.0", "0.00", "-0", "+0.00", "000.0000"] {
            assert!(is_zero_default(text), "{text}");
        }
        for text in [
            "", ".", "0.5", "0.50", "5", "015", "12", "-5", "+5", "abc", "0-0", "1,000.00",
            "00.50", "0 0",
        ] {
            assert!(!is_zero_default(text), "{text}");
        }
    }

    #[test]
    fn replace_decision_is_opt_in_and_pristine_only() {
        // Opted-in numeric field still showing its programmatic zero default.
        assert!(should_replace_zero_default(true, true, false, "0", "5"));
        assert!(should_replace_zero_default(
            true, true, false, "0.00", "015"
        ));
        // Non-zero pristine default (quantity `1`) replaces wholesale too.
        assert!(should_replace_zero_default(true, true, true, "1", "2"));
        assert!(should_replace_zero_default(true, true, true, "1", "2.5"));
        // Deliberate / non-default values are never replaced.
        assert!(!should_replace_zero_default(true, true, false, "015", "5"));
        assert!(!should_replace_zero_default(true, true, false, "0.5", "5"));
        assert!(!should_replace_zero_default(
            true, true, false, "250.00", "5"
        ));
        // First edit already consumed, or field not numeric.
        assert!(!should_replace_zero_default(true, false, true, "1", "2"));
        assert!(!should_replace_zero_default(
            false, true, false, "0.00", "5"
        ));
        // Empty insertion (delete/backspace/IME unmark) never collapses the field.
        assert!(!should_replace_zero_default(true, true, false, "0.00", ""));
        // Ordinary text field with a long name.
        assert!(!should_replace_zero_default(
            false,
            true,
            false,
            "A4 sheets",
            "5"
        ));
    }

    #[test]
    fn effective_edit_range_preserves_selection_unless_replacing_default() {
        // A normal selected replacement keeps the selected range.
        assert_eq!(effective_edit_range(3..6, 10, false), 3..6);
        // A caret insertion keeps its empty range.
        assert_eq!(effective_edit_range(4..4, 10, false), 4..4);
        // Replacing a pristine default widens to the whole content.
        assert_eq!(effective_edit_range(1..2, 4, true), 0..4);
    }

    #[test]
    fn viewport_and_content_x_are_inverse_under_scroll() {
        close(viewport_x_to_content_x(10.0, 0.0), 10.0);
        close(viewport_x_to_content_x(10.0, 30.0), 40.0);
        close(content_x_to_viewport_x(40.0, 30.0), 10.0);
        close(
            content_x_to_viewport_x(viewport_x_to_content_x(7.5, 12.5), 12.5),
            7.5,
        );
    }

    #[test]
    fn caret_follow_sets_offsets_for_start_middle_and_end() {
        // Content narrower than the viewport never scrolls.
        close(caret_follow_scroll(5.0, 40.0, 100.0, 0.0), 0.0);
        // Caret already visible keeps the current offset.
        close(caret_follow_scroll(60.0, 400.0, 100.0, 20.0), 20.0);
        // Caret past the right edge scrolls it to the right edge.
        close(caret_follow_scroll(180.0, 400.0, 100.0, 20.0), 80.0);
        // Caret before the left edge scrolls it to the left edge.
        close(caret_follow_scroll(12.0, 400.0, 100.0, 80.0), 12.0);
        // Home/left boundary backs all the way out.
        close(caret_follow_scroll(0.0, 400.0, 100.0, 80.0), 0.0);
        // End clamps to the maximum scrollable offset.
        close(caret_follow_scroll(400.0, 400.0, 100.0, 0.0), 300.0);
        // A stale/oversized scroll is clamped to the scrollable range; the caret
        // at 350 then sits at view x=50 and keeps that clamped offset.
        close(caret_follow_scroll(350.0, 400.0, 100.0, 999.0), 300.0);
        // If clamping alone would push the caret off the left, it is brought
        // back to the left edge (view x=0).
        close(caret_follow_scroll(90.0, 400.0, 100.0, 999.0), 90.0);
    }

    #[test]
    fn closest_offset_maps_view_x_through_scroll() {
        // Glyph boundaries for "abc" in content coordinates.
        let bounds = [(0usize, 0.0f32), (1, 10.0), (2, 20.0)];
        // Without scroll, x=4 is nearer boundary 0 (distance 4 vs 6).
        assert_eq!(closest_offset_for_view_x(bounds, 4.0, 0.0, 3), 0);
        // x=8 is nearer boundary 1 (distance 2 vs 8).
        assert_eq!(closest_offset_for_view_x(bounds, 8.0, 0.0, 3), 1);
        // With the field scrolled right by 20, view x=0 maps to content x=20.
        assert_eq!(closest_offset_for_view_x(bounds, 0.0, 20.0, 3), 2);
        // Past the last visible boundary maps to the end of the content.
        assert_eq!(closest_offset_for_view_x(bounds, 25.0, 20.0, 3), 3);
        // Empty content maps to index 0.
        assert_eq!(
            closest_offset_for_view_x(std::iter::empty::<(usize, f32)>(), 5.0, 0.0, 0),
            0
        );
    }

    #[test]
    fn scroll_mapping_preserves_caret_when_navigating_long_name() {
        // Simulate walking a long name left-to-right: each caret position should
        // remain within the viewport after caret_follow_scroll is applied.
        let content_width = 500.0f32;
        let viewport = 100.0f32;
        let mut scroll = 0.0f32;
        for x in [0.0, 40.0, 99.0, 100.0, 150.0, 260.0, 499.0, 500.0] {
            scroll = caret_follow_scroll(x, content_width, viewport, scroll);
            let view_x = content_x_to_viewport_x(x, scroll);
            assert!(
                (0.0..=viewport).contains(&view_x),
                "caret {x} at view {view_x} with scroll {scroll}"
            );
        }
    }
}
