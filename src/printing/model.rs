//! Pure sticker-label domain model and batch builder.
//!
//! No GPUI, storage, transport or device dependency. The builder validates the
//! whole selected batch, derives the printed name/size, converts every physical
//! millimetre value to printer dots and returns immutable TSPL bytes. It never
//! opens a printer and never silently rewrites user text.
//!
//! Confirmed constraints live in `docs/printing-plan.md`. Business rules that
//! are still unconfirmed by the owner are intentionally left out rather than
//! invented: no GST math, no catalog/rate lookup, no stock or purchase effect.

use std::error::Error;
use std::fmt;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::tspl;

/// Millimetres per inch, used for every physical-to-dot conversion.
pub const MM_PER_INCH: f64 = 25.4;
/// Default TSC TE244 reference resolution from the supplied README.
pub const DEFAULT_DPI: u32 = 203;
/// Printer-safe default currency mark. The rupee glyph needs a verified font.
pub const DEFAULT_CURRENCY_MARK: &str = "Rs.";

/// Hard cap on the number of labels a single job may generate. Larger batches
/// must be split by the operator; the UI adds an extra confirmation above 100
/// labels before this limit is reached.
pub const MAX_LABELS_PER_JOB: u32 = 500;

// ---------------------------------------------------------------------------
// Printer target
// ---------------------------------------------------------------------------

/// Where a rendered job would be sent. This module never sends anything; the
/// target is carried by settings and interpreted by the transport lane.
///
/// Serde uses an adjacent tag so a scalar newtype (`OsQueue`) and a struct
/// variant (`RawTcp`) serialize uniformly, e.g.
/// `{"kind":"os_queue","value":"TE244"}` and
/// `{"kind":"raw_tcp","value":{"host":"10.0.0.5","port":9100}}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum PrinterTarget {
    /// A printer queue installed in the OS (USB or shared/network queue).
    OsQueue(String),
    /// A raw TCP print server (JetDirect-style, normally port 9100).
    RawTcp { host: String, port: u16 },
}

impl Default for PrinterTarget {
    /// Unconfigured by default. Choosing a queue or host is a user decision, so
    /// no invented target is selected here.
    fn default() -> Self {
        Self::OsQueue(String::new())
    }
}

/// One user-named printer target. Several may coexist (for example an installed
/// USB queue and a raw TCP host). The UI lists them by `name` and persists the
/// chosen `id` in [`StickerSettings::selected_target_id`].
///
/// `id` is a stable opaque key (a UUID or slug) assigned when the target is
/// created; it is what `selected_target_id` stores, so renaming a target never
/// loses the selection. It is not shown to the operator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedPrinterTarget {
    pub id: String,
    pub name: String,
    pub target: PrinterTarget,
}

// ---------------------------------------------------------------------------
// Configurable choices
// ---------------------------------------------------------------------------

/// Which snapshot text is printed as the sticker price.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceSource {
    /// Selling price exactly as entered on the purchase line snapshot.
    SellingPrice,
    /// MRP exactly as entered on the purchase line snapshot.
    Mrp,
    /// Print no price at all and skip price validation.
    Hidden,
}

impl Default for PriceSource {
    fn default() -> Self {
        Self::SellingPrice
    }
}

/// Which date, if any, is printed on the sticker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateSource {
    /// The purchase bill date captured on the line snapshot.
    PurchaseBillDate,
    /// The caller-supplied "today" string from the batch input.
    Today,
    /// Print no date at all.
    Hidden,
}

impl Default for DateSource {
    fn default() -> Self {
        Self::PurchaseBillDate
    }
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// A positioned text field. All physical values are millimetres; the renderer
/// converts them with the layout's per-axis DPI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextElement {
    pub visible: bool,
    pub x_mm: f64,
    pub y_mm: f64,
    /// TSPL bitmap font name, e.g. `"0"`. Default font 0 is 8x12 dots.
    pub font: String,
    /// TSPL rotation in degrees: 0, 90, 180 or 270.
    pub rotation: u16,
    pub x_multiplier: u32,
    pub y_multiplier: u32,
}

/// The item-name field. In addition to a normal text position it carries the
/// width budget used to keep the default 50 mm line from overflowing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NameElement {
    pub visible: bool,
    pub x_mm: f64,
    pub y_mm: f64,
    pub font: String,
    pub rotation: u16,
    pub x_multiplier: u32,
    pub y_multiplier: u32,
    /// Maximum printed width in millimetres allowed before the name is refused.
    pub max_width_mm: f64,
    /// Lowest horizontal multiplier the renderer may fall back to.
    pub min_x_multiplier: u32,
    /// Conservative per-character advance width in dots at multiplier 1 for the
    /// configured bitmap font. Default 8 dots for TSPL font `"0"`. This is a
    /// deliberately pessimistic approximation, not exact font metrics.
    pub font_char_width_dots: u32,
}

impl NameElement {
    fn as_text(&self) -> TextElement {
        TextElement {
            visible: self.visible,
            x_mm: self.x_mm,
            y_mm: self.y_mm,
            font: self.font.clone(),
            rotation: self.rotation,
            x_multiplier: self.x_multiplier,
            y_multiplier: self.y_multiplier,
        }
    }
}

/// A Code 128 barcode field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BarcodeElement {
    pub visible: bool,
    pub x_mm: f64,
    pub y_mm: f64,
    /// TSPL barcode type. Code 128 is `"128"`.
    pub code_type: String,
    /// Barcode height in printer dots (TSPL height parameter).
    pub height_dots: u32,
    /// Print the human-readable line under the bars.
    pub readable: bool,
    pub rotation: u16,
    /// Narrow bar width in dots.
    pub narrow_dots: u32,
    /// Wide bar width in dots.
    pub wide_dots: u32,
}

/// The size box drawn at the bottom-right of the reference sticker. Every
/// corner and the enclosed size text are independently adjustable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SizeBoxElement {
    pub visible: bool,
    pub x1_mm: f64,
    pub y1_mm: f64,
    pub x2_mm: f64,
    pub y2_mm: f64,
    /// Box line thickness in dots.
    pub thickness: u32,
    /// The size digits inside the box.
    pub text: TextElement,
    /// Conservative per-character advance width in dots at multiplier 1 for the
    /// size text's bitmap font. Default 8 dots for TSPL font `"0"`. A
    /// deliberately pessimistic bound, not exact font metrics.
    #[serde(default = "default_size_char_width_dots")]
    pub font_char_width_dots: u32,
    /// Conservative per-character line height in dots at multiplier 1. Default
    /// 12 dots for TSPL font `"0"`.
    #[serde(default = "default_size_char_height_dots")]
    pub font_char_height_dots: u32,
}

fn default_size_char_width_dots() -> u32 {
    8
}

fn default_size_char_height_dots() -> u32 {
    12
}

/// Full physical layout of one sticker. The first preset approximates the
/// supplied 50x25 mm / 3 mm gap / 203 dpi reference, but every value is editable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StickerLayout {
    pub label_width_mm: f64,
    pub label_height_mm: f64,
    pub gap_mm: f64,
    pub dpi_x: u32,
    pub dpi_y: u32,
    /// TSPL DIRECTION 0 or 1.
    pub direction: u8,
    pub reference_x: i32,
    pub reference_y: i32,
    pub offset_mm: f64,
    pub name: NameElement,
    pub price: TextElement,
    pub barcode: BarcodeElement,
    /// The human-readable product-code line printed separately from the bars.
    pub code_text: TextElement,
    pub date: TextElement,
    pub size_box: SizeBoxElement,
}

impl Default for StickerLayout {
    fn default() -> Self {
        // The sample geometry expressed in millimetres at 203 dpi. The sample
        // dot coordinates round-trip through `geometry()` to the same dots.
        Self {
            label_width_mm: 50.0,
            label_height_mm: 25.0,
            gap_mm: 3.0,
            dpi_x: DEFAULT_DPI,
            dpi_y: DEFAULT_DPI,
            direction: 1,
            reference_x: 0,
            reference_y: 0,
            offset_mm: 0.0,
            name: NameElement {
                visible: true,
                x_mm: 2.252_216_748_768_473,
                y_mm: 1.251_231_527_093_596,
                font: "0".to_string(),
                rotation: 0,
                x_multiplier: 1,
                y_multiplier: 1,
                max_width_mm: 46.0,
                min_x_multiplier: 1,
                font_char_width_dots: 8,
            },
            price: TextElement {
                visible: true,
                x_mm: 33.157_635_467_980_3,
                y_mm: 1.251_231_527_093_596,
                font: "0".to_string(),
                rotation: 0,
                x_multiplier: 1,
                y_multiplier: 1,
            },
            barcode: BarcodeElement {
                visible: true,
                x_mm: 2.252_216_748_768_473,
                y_mm: 6.756_650_246_305_418,
                code_type: "128".to_string(),
                height_dots: 62,
                readable: false,
                rotation: 0,
                narrow_dots: 2,
                wide_dots: 4,
            },
            code_text: TextElement {
                visible: true,
                x_mm: 2.252_216_748_768_473,
                y_mm: 15.515_270_935_960_59,
                font: "0".to_string(),
                rotation: 0,
                x_multiplier: 1,
                y_multiplier: 1,
            },
            date: TextElement {
                visible: true,
                x_mm: 18.768_472_906_403_94,
                y_mm: 20.770_443_349_753_69,
                font: "0".to_string(),
                rotation: 0,
                x_multiplier: 1,
                y_multiplier: 1,
            },
            size_box: SizeBoxElement {
                visible: true,
                x1_mm: 41.540_886_699_507_38,
                y1_mm: 14.514_285_714_285_714,
                x2_mm: 48.297_536_945_812_81,
                y2_mm: 22.522_167_487_684_73,
                thickness: 1,
                text: TextElement {
                    visible: true,
                    x_mm: 42.792_118_226_600_984,
                    y_mm: 16.015_763_546_798_027,
                    font: "0".to_string(),
                    rotation: 0,
                    x_multiplier: 2,
                    y_multiplier: 2,
                },
                font_char_width_dots: 8,
                font_char_height_dots: 12,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Persisted, per-user sticker configuration. `settings::load_settings` and
/// `settings::save_settings` own the on-disk form; this type is pure data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StickerSettings {
    pub layout: StickerLayout,
    /// Every named target the operator has configured. Empty by default: no
    /// printer is invented or pre-selected.
    #[serde(default)]
    pub targets: Vec<NamedPrinterTarget>,
    /// Id of the target currently chosen, or `None` when none is selected.
    #[serde(default)]
    pub selected_target_id: Option<String>,
    pub price_source: PriceSource,
    pub date_source: DateSource,
    /// Prefix printed before the price. Validated as printable ASCII without
    /// double quotes before any job is rendered. Ignored when the price is
    /// hidden, in which case it is not validated either.
    pub currency_mark: String,
}

impl Default for StickerSettings {
    fn default() -> Self {
        Self {
            layout: StickerLayout::default(),
            targets: Vec::new(),
            selected_target_id: None,
            price_source: PriceSource::default(),
            date_source: DateSource::default(),
            currency_mark: DEFAULT_CURRENCY_MARK.to_string(),
        }
    }
}

impl StickerSettings {
    /// The configured target matching `selected_target_id`, if any.
    ///
    /// Returns `None` when nothing is selected or the stored id no longer
    /// exists, so a stale selection never silently falls back to a different
    /// printer. The transport lane takes this resolved `&PrinterTarget`.
    pub fn selected_target(&self) -> Option<&PrinterTarget> {
        let id = self.selected_target_id.as_deref()?;
        self.targets
            .iter()
            .find(|named| named.id == id)
            .map(|named| &named.target)
    }

    /// Look up a named target by its opaque id.
    pub fn target_by_id(&self, id: &str) -> Option<&NamedPrinterTarget> {
        self.targets.iter().find(|named| named.id == id)
    }
}

// ---------------------------------------------------------------------------
// Batch input / output
// ---------------------------------------------------------------------------

/// One purchase line captured at print time. Nothing here reads the item
/// master, stock, rate or tax: the strings are the user's current-line text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickerLineSnapshot {
    pub seq: u64,
    pub item_name: String,
    pub group: String,
    pub custom_group: String,
    pub barcode: String,
    pub selling_price: String,
    pub mrp: String,
    pub bill_date: String,
    /// Existing Stickers field. `Some(0)` skips the row; `None` is blank and
    /// needs `copies_override`. Never multiplied by quantity.
    #[serde(default)]
    pub stickers: Option<u32>,
}

/// A whole selection submitted for one print action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickerBatchInput {
    pub lines: Vec<StickerLineSnapshot>,
    /// Count used to fill rows whose `stickers` field is blank. `Some(0)` skips
    /// those rows; `None` reports `MissingCopies`.
    pub copies_override: Option<u32>,
    /// Caller-supplied date text; required only when the date source is `Today`.
    pub today_date: Option<String>,
}

/// One validated label. `price` and `date` are `None` when omitted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedLabel {
    pub seq: u64,
    pub item_name: String,
    /// Display name: the full snapshot name, or the name with the size token
    /// removed for a built-in Uniforms row with at least two words.
    pub printed_name: String,
    /// Extracted size token, or empty when none applies.
    pub size: String,
    /// Exact stored barcode text.
    pub barcode: String,
    /// Final display price (currency mark + original price text), or `None`.
    pub price: Option<String>,
    /// Final date text, or `None`.
    pub date: Option<String>,
    /// Total labels for this row. Never Stickers x quantity.
    pub copies: u32,
}

/// A fully rendered, immutable job. `tspl` is exactly what would be submitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelJob {
    pub tspl: Vec<u8>,
    pub labels: Vec<PreparedLabel>,
    pub label_count: u32,
    pub label_width_dots: u32,
    pub label_height_dots: u32,
}

/// A named validation failure. `seq` is `None` for settings/layout issues.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelIssue {
    pub seq: Option<u64>,
    pub field: &'static str,
    pub message: String,
}

impl fmt::Display for LabelIssue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.seq {
            Some(seq) => write!(formatter, "row {seq}: {}: {}", self.field, self.message),
            None => write!(formatter, "{}: {}", self.field, self.message),
        }
    }
}

impl Error for LabelIssue {}

/// A layout conversion failure, mapped to a [`LabelIssue`] with `seq = None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutError {
    pub field: &'static str,
    pub message: String,
}

impl LayoutError {
    fn new(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}

impl fmt::Display for LayoutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.field, self.message)
    }
}

impl Error for LayoutError {}

// ---------------------------------------------------------------------------
// Millimetre -> dot conversion and layout geometry
// ---------------------------------------------------------------------------

fn to_dots(millimetres: f64, dpi: u32, field: &'static str) -> Result<u32, LayoutError> {
    if dpi == 0 {
        return Err(LayoutError::new(
            field,
            "printer DPI must be greater than zero",
        ));
    }
    if !millimetres.is_finite() {
        return Err(LayoutError::new(field, "must be a finite number"));
    }
    if millimetres < 0.0 {
        return Err(LayoutError::new(field, "cannot be negative"));
    }
    let dots = millimetres * f64::from(dpi) / MM_PER_INCH;
    if !dots.is_finite() || dots > f64::from(u32::MAX) {
        return Err(LayoutError::new(field, "is outside the printable range"));
    }
    Ok(dots.round() as u32)
}

/// Convert a millimetre length to printer dots with nearest-integer rounding.
/// Rejects NaN, infinities, negative values and values outside `u32`.
pub fn mm_to_dots(millimetres: f64, dpi: u32) -> Result<u32, LayoutError> {
    to_dots(millimetres, dpi, "Length")
}

/// Format a millimetre value for a TSPL header without trailing noise.
pub fn format_mm(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0 {
        return format!("{}", value as i64);
    }
    let mut text = format!("{value:.3}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text.is_empty() || text == "-" {
        text = "0".to_string();
    }
    text
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextGeometry {
    pub visible: bool,
    pub x: u32,
    pub y: u32,
    pub font: String,
    pub rotation: u16,
    pub x_multiplier: u32,
    pub y_multiplier: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarcodeGeometry {
    pub visible: bool,
    pub x: u32,
    pub y: u32,
    pub code_type: String,
    pub height: u32,
    pub readable: bool,
    pub rotation: u16,
    pub narrow: u32,
    pub wide: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoxGeometry {
    pub visible: bool,
    pub x1: u32,
    pub y1: u32,
    pub x2: u32,
    pub y2: u32,
    pub thickness: u32,
}

/// Validated dot-space geometry for one label. Produced only by
/// [`StickerLayout::geometry`], so every value here is already in bounds.
#[derive(Clone, Debug, PartialEq)]
pub struct LabelGeometry {
    pub label_width_mm: f64,
    pub label_height_mm: f64,
    pub gap_mm: f64,
    pub offset_mm: f64,
    pub width_dots: u32,
    pub height_dots: u32,
    pub gap_dots: u32,
    pub offset_dots: u32,
    pub direction: u8,
    pub reference_x: i32,
    pub reference_y: i32,
    pub name: TextGeometry,
    pub price: TextGeometry,
    pub barcode: BarcodeGeometry,
    pub code_text: TextGeometry,
    pub date: TextGeometry,
    pub size_box: BoxGeometry,
    pub size_text: TextGeometry,
    pub name_max_width_dots: u32,
    pub name_font_char_width_dots: u32,
    pub name_min_x_multiplier: u32,
    /// Conservative size-text character width/height used to keep the size
    /// token inside its box.
    pub size_box_char_width_dots: u32,
    pub size_box_char_height_dots: u32,
}

impl StickerLayout {
    /// Validate the layout and convert it to printer dots. Fails instead of
    /// clipping when a value is non-finite, negative or outside the label.
    pub fn geometry(&self) -> Result<LabelGeometry, LayoutError> {
        if self.dpi_x == 0 {
            return Err(LayoutError::new(
                "DPI",
                "horizontal DPI must be greater than zero",
            ));
        }
        if self.dpi_y == 0 {
            return Err(LayoutError::new(
                "DPI",
                "vertical DPI must be greater than zero",
            ));
        }
        if self.direction > 1 {
            return Err(LayoutError::new("Direction", "direction must be 0 or 1"));
        }

        let width_dots = to_dots(self.label_width_mm, self.dpi_x, "Label width")?;
        let height_dots = to_dots(self.label_height_mm, self.dpi_y, "Label height")?;
        if width_dots == 0 {
            return Err(LayoutError::new("Label width", "must be greater than zero"));
        }
        if height_dots == 0 {
            return Err(LayoutError::new(
                "Label height",
                "must be greater than zero",
            ));
        }

        let gap_dots = to_dots(self.gap_mm, self.dpi_y, "Gap")?;
        let offset_dots = to_dots(self.offset_mm, self.dpi_y, "Offset")?;
        if u64::from(offset_dots) > u64::from(height_dots) {
            return Err(LayoutError::new("Offset", "cannot exceed the label height"));
        }

        let (name, name_max_width_dots) = self.name_geometry(width_dots, height_dots)?;
        let price = self.text_geometry(&self.price, "Price", width_dots, height_dots)?;
        let barcode = self.barcode_geometry(width_dots, height_dots)?;
        let code_text =
            self.text_geometry(&self.code_text, "Code text", width_dots, height_dots)?;
        let date = self.text_geometry(&self.date, "Date", width_dots, height_dots)?;
        let (size_box, size_text) = self.size_box_geometry(width_dots, height_dots)?;

        Ok(LabelGeometry {
            label_width_mm: self.label_width_mm,
            label_height_mm: self.label_height_mm,
            gap_mm: self.gap_mm,
            offset_mm: self.offset_mm,
            width_dots,
            height_dots,
            gap_dots,
            offset_dots,
            direction: self.direction,
            reference_x: self.reference_x,
            reference_y: self.reference_y,
            name,
            price,
            barcode,
            code_text,
            date,
            size_box,
            size_text,
            name_max_width_dots,
            name_font_char_width_dots: self.name.font_char_width_dots,
            name_min_x_multiplier: self.name.min_x_multiplier,
            size_box_char_width_dots: self.size_box.font_char_width_dots,
            size_box_char_height_dots: self.size_box.font_char_height_dots,
        })
    }

    fn name_geometry(
        &self,
        width_dots: u32,
        height_dots: u32,
    ) -> Result<(TextGeometry, u32), LayoutError> {
        if self.name.min_x_multiplier == 0 || self.name.min_x_multiplier > self.name.x_multiplier {
            return Err(LayoutError::new(
                "Item name",
                "minimum multiplier must be between 1 and the configured multiplier",
            ));
        }
        if self.name.font_char_width_dots == 0 {
            return Err(LayoutError::new(
                "Item name",
                "font character width must be at least 1",
            ));
        }
        let geometry =
            self.text_geometry(&self.name.as_text(), "Item name", width_dots, height_dots)?;
        let max_width_dots = to_dots(self.name.max_width_mm, self.dpi_x, "Item name")?;
        if max_width_dots == 0 {
            return Err(LayoutError::new(
                "Item name",
                "maximum width must be greater than zero",
            ));
        }
        if u64::from(geometry.x) + u64::from(max_width_dots) > u64::from(width_dots) {
            return Err(LayoutError::new(
                "Item name",
                "name width extends beyond the label width",
            ));
        }
        Ok((geometry, max_width_dots))
    }

    fn text_geometry(
        &self,
        element: &TextElement,
        field: &'static str,
        width_dots: u32,
        height_dots: u32,
    ) -> Result<TextGeometry, LayoutError> {
        if element.font.trim().is_empty() {
            return Err(LayoutError::new(field, "font name is required"));
        }
        if !is_print_safe(&element.font) {
            return Err(LayoutError::new(
                field,
                "font name contains characters that cannot be printed safely",
            ));
        }
        if element.x_multiplier == 0 || element.y_multiplier == 0 {
            return Err(LayoutError::new(
                field,
                "text multipliers must be at least 1",
            ));
        }
        if !matches!(element.rotation, 0 | 90 | 180 | 270) {
            return Err(LayoutError::new(
                field,
                "rotation must be 0, 90, 180 or 270",
            ));
        }
        let x = to_dots(element.x_mm, self.dpi_x, field)?;
        let y = to_dots(element.y_mm, self.dpi_y, field)?;
        if x >= width_dots {
            return Err(LayoutError::new(
                field,
                "x position is outside the label width",
            ));
        }
        if y >= height_dots {
            return Err(LayoutError::new(
                field,
                "y position is outside the label height",
            ));
        }
        Ok(TextGeometry {
            visible: element.visible,
            x,
            y,
            font: element.font.clone(),
            rotation: element.rotation,
            x_multiplier: element.x_multiplier,
            y_multiplier: element.y_multiplier,
        })
    }

    fn barcode_geometry(
        &self,
        width_dots: u32,
        height_dots: u32,
    ) -> Result<BarcodeGeometry, LayoutError> {
        if self.barcode.code_type.trim().is_empty() {
            return Err(LayoutError::new("Barcode", "barcode type is required"));
        }
        if !is_print_safe(&self.barcode.code_type) {
            return Err(LayoutError::new(
                "Barcode",
                "barcode type contains characters that cannot be printed safely",
            ));
        }
        if self.barcode.height_dots == 0 {
            return Err(LayoutError::new(
                "Barcode",
                "barcode height must be at least 1 dot",
            ));
        }
        if self.barcode.narrow_dots == 0 || self.barcode.wide_dots == 0 {
            return Err(LayoutError::new(
                "Barcode",
                "bar widths must be at least 1 dot",
            ));
        }
        if !matches!(self.barcode.rotation, 0 | 90 | 180 | 270) {
            return Err(LayoutError::new(
                "Barcode",
                "rotation must be 0, 90, 180 or 270",
            ));
        }
        let x = to_dots(self.barcode.x_mm, self.dpi_x, "Barcode")?;
        let y = to_dots(self.barcode.y_mm, self.dpi_y, "Barcode")?;
        let bar_height = u64::from(self.barcode.height_dots);
        let fits = match self.barcode.rotation {
            // A quarter turn swaps the printed axes: the bar length runs
            // vertically and the barcode height becomes the horizontal extent.
            90 | 270 => {
                u64::from(x) + bar_height <= u64::from(width_dots)
                    && u64::from(y) < u64::from(height_dots)
            }
            _ => {
                u64::from(x) < u64::from(width_dots)
                    && u64::from(y) + bar_height <= u64::from(height_dots)
            }
        };
        if !fits {
            return Err(LayoutError::new(
                "Barcode",
                "barcode position or height is outside the label",
            ));
        }
        Ok(BarcodeGeometry {
            visible: self.barcode.visible,
            x,
            y,
            code_type: self.barcode.code_type.clone(),
            height: self.barcode.height_dots,
            readable: self.barcode.readable,
            rotation: self.barcode.rotation,
            narrow: self.barcode.narrow_dots,
            wide: self.barcode.wide_dots,
        })
    }

    fn size_box_geometry(
        &self,
        width_dots: u32,
        height_dots: u32,
    ) -> Result<(BoxGeometry, TextGeometry), LayoutError> {
        let x1 = to_dots(self.size_box.x1_mm, self.dpi_x, "Size box")?;
        let y1 = to_dots(self.size_box.y1_mm, self.dpi_y, "Size box")?;
        let x2 = to_dots(self.size_box.x2_mm, self.dpi_x, "Size box")?;
        let y2 = to_dots(self.size_box.y2_mm, self.dpi_y, "Size box")?;
        if x2 <= x1 || y2 <= y1 {
            return Err(LayoutError::new(
                "Size box",
                "must have positive width and height",
            ));
        }
        if x2 > width_dots || y2 > height_dots {
            return Err(LayoutError::new("Size box", "is outside the label bounds"));
        }
        if self.size_box.thickness == 0 {
            return Err(LayoutError::new(
                "Size box",
                "line thickness must be at least 1 dot",
            ));
        }
        if self.size_box.font_char_width_dots == 0 || self.size_box.font_char_height_dots == 0 {
            return Err(LayoutError::new(
                "Size box",
                "conservative character size must be at least 1 dot",
            ));
        }
        let text = self.text_geometry(&self.size_box.text, "Size text", width_dots, height_dots)?;
        Ok((
            BoxGeometry {
                visible: self.size_box.visible,
                x1,
                y1,
                x2,
                y2,
                thickness: self.size_box.thickness,
            },
            text,
        ))
    }
}

// ---------------------------------------------------------------------------
// Text safety, uniform size extraction and price grammar
// ---------------------------------------------------------------------------

/// True when a dynamic value is safe to embed inside a quoted TSPL command.
/// Allows printable ASCII only and forbids the double quote, so CR, LF, NUL,
/// non-ASCII and quote characters can never break out of `"..."`.
pub(crate) fn is_print_safe(value: &str) -> bool {
    value.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) && !value.as_bytes().contains(&b'"')
}

fn safe_issue(seq: Option<u64>, field: &'static str, safe: bool) -> Option<LabelIssue> {
    if safe {
        None
    } else {
        Some(LabelIssue {
            seq,
            field,
            message: format!(
                "{field} contains characters that cannot be printed safely (printable ASCII without '\"' required)"
            ),
        })
    }
}

/// Built-in Uniforms rule: empty `custom_group` and the group display label
/// equal to `Uniforms` case-insensitively. A custom group named "Uniforms" is
/// therefore excluded.
pub fn is_builtin_uniform(group: &str, custom_group: &str) -> bool {
    custom_group.trim().is_empty() && group.trim().eq_ignore_ascii_case("Uniforms")
}

/// Derive `(printed_name, size)` from a snapshot name. For built-in Uniforms
/// with at least two whitespace-separated words, the final token becomes the
/// size and is removed from the display name. Every other row keeps the full
/// (surrounding-trimmed) name and an empty size.
pub fn split_uniform_size(item_name: &str, group: &str, custom_group: &str) -> (String, String) {
    let trimmed = item_name.trim();
    if !is_builtin_uniform(group, custom_group) {
        return (trimmed.to_string(), String::new());
    }
    match trimmed.rsplit_once(|character: char| character.is_whitespace()) {
        Some((head, tail)) if !head.trim().is_empty() && !tail.is_empty() => {
            (head.trim_end().to_string(), tail.to_string())
        }
        _ => (trimmed.to_string(), String::new()),
    }
}

/// Parse the price grammar exactly as the purchase parser does: trim
/// surrounding whitespace; allow one optional leading `+` (a leading `-`
/// reaches the named negative-value error); require at least one ASCII digit;
/// permit at most one `.`; disallow commas/grouping, exponent, internal
/// whitespace and trailing text. Zero (`0`, `0.00`) is valid; blank and partial
/// text are not.
///
/// The original numeric text is preserved by the caller for printing; only the
/// trimmed copy is validated here.
pub fn validate_price_text(text: &str) -> Result<Decimal, &'static str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("enter a value");
    }
    let unsigned = trimmed
        .strip_prefix('-')
        .or_else(|| trimmed.strip_prefix('+'))
        .unwrap_or(trimmed);
    let digits = unsigned.bytes().filter(u8::is_ascii_digit).count();
    let dots = unsigned.bytes().filter(|byte| *byte == b'.').count();
    if digits == 0
        || dots > 1
        || unsigned
            .bytes()
            .any(|byte| !byte.is_ascii_digit() && byte != b'.')
    {
        return Err("enter a decimal number");
    }
    let value = Decimal::from_str_exact(trimmed).map_err(|_| "number is too large or precise")?;
    if value < Decimal::ZERO {
        return Err("cannot be negative");
    }
    Ok(value)
}

/// Choose the largest horizontal text multiplier in `[minimum, preferred]` that
/// keeps `char_count` characters within `max_width_dots`, or `None` when even
/// the minimum still overflows. Uses a conservative fixed character width.
pub fn fitting_name_multiplier(
    char_count: usize,
    preferred: u32,
    minimum: u32,
    char_width_dots: u32,
    max_width_dots: u32,
) -> Option<u32> {
    if minimum == 0 || char_width_dots == 0 {
        return None;
    }
    let mut multiplier = preferred.max(minimum);
    loop {
        let width = (char_count as u64) * u64::from(char_width_dots) * u64::from(multiplier);
        if width <= u64::from(max_width_dots) {
            return Some(multiplier);
        }
        if multiplier == minimum {
            return None;
        }
        multiplier -= 1;
    }
}

/// Conservative upper bound, in printer dots, on the width of a Code 128
/// barcode for `char_count` payload characters at `narrow_dots` per module.
///
/// Counts the start, checksum and stop symbols plus the ten-module quiet zones
/// on each side, so a label that passes this bound still prints even with a
/// worst-case encoder. It is deliberately pessimistic, not exact.
pub fn code128_width_dots(char_count: usize, narrow_dots: u32) -> u64 {
    let modules: u64 = 11 * (char_count as u64 + 2) + 13 + 20;
    modules.saturating_mul(u64::from(narrow_dots.max(1)))
}

/// A row issue when the barcode's conservative width does not fit the printable
/// label. Respects a quarter-turn rotation, where the span runs vertically.
fn barcode_width_issue(seq: u64, barcode: &str, geometry: &LabelGeometry) -> Option<LabelIssue> {
    if !geometry.barcode.visible {
        return None;
    }
    let span = code128_width_dots(barcode.chars().count(), geometry.barcode.narrow);
    let (anchor, limit) = match geometry.barcode.rotation {
        90 | 270 => (
            u64::from(geometry.barcode.y),
            u64::from(geometry.height_dots),
        ),
        _ => (
            u64::from(geometry.barcode.x),
            u64::from(geometry.width_dots),
        ),
    };
    if anchor.saturating_add(span) > limit {
        Some(row_issue(
            seq,
            "Barcode",
            "barcode is too wide for the configured label",
        ))
    } else {
        None
    }
}

/// A row issue when the size token would not stay inside its drawn box, using
/// the conservative per-character metrics. Returns `None` when no size or no
/// box/text is printed.
fn size_text_fit_issue(seq: u64, size: &str, geometry: &LabelGeometry) -> Option<LabelIssue> {
    if size.is_empty() || !geometry.size_box.visible || !geometry.size_text.visible {
        return None;
    }
    let width = size.chars().count() as u128
        * u128::from(geometry.size_box_char_width_dots)
        * u128::from(geometry.size_text.x_multiplier);
    let height = u128::from(geometry.size_box_char_height_dots)
        * u128::from(geometry.size_text.y_multiplier);
    let inside = u128::from(geometry.size_text.x) >= u128::from(geometry.size_box.x1)
        && u128::from(geometry.size_text.y) >= u128::from(geometry.size_box.y1)
        && u128::from(geometry.size_text.x) + width <= u128::from(geometry.size_box.x2)
        && u128::from(geometry.size_text.y) + height <= u128::from(geometry.size_box.y2);
    if inside {
        None
    } else {
        Some(row_issue(
            seq,
            "Size text",
            "size does not fit inside the configured size box",
        ))
    }
}

// ---------------------------------------------------------------------------
// Batch builder
// ---------------------------------------------------------------------------

enum Copies {
    Skip,
    Missing,
    Use(u32),
}

fn resolve_copies(stickers: Option<u32>, override_copies: Option<u32>) -> Copies {
    match stickers {
        Some(0) => Copies::Skip,
        Some(count) => Copies::Use(count),
        None => match override_copies {
            Some(0) => Copies::Skip,
            Some(count) => Copies::Use(count),
            None => Copies::Missing,
        },
    }
}

fn row_issue(seq: u64, field: &'static str, message: impl Into<String>) -> LabelIssue {
    LabelIssue {
        seq: Some(seq),
        field,
        message: message.into(),
    }
}

/// Validate the whole selected batch, then render one immutable TSPL job.
///
/// Every selected row is validated before any bytes are produced: any issue
/// returns `Err` with the complete list, and no partial job is emitted. Rows
/// whose resolved copy count is zero are skipped, not errors. A batch with no
/// selected rows returns an empty job (`label_count == 0`, empty `tspl`).
pub fn build_label_job(
    settings: &StickerSettings,
    input: &StickerBatchInput,
) -> Result<LabelJob, Vec<LabelIssue>> {
    let geometry = match settings.layout.geometry() {
        Ok(geometry) => geometry,
        Err(error) => {
            return Err(vec![LabelIssue {
                seq: None,
                field: error.field,
                message: error.message,
            }]);
        }
    };

    let mut issues: Vec<LabelIssue> = Vec::new();

    // The currency mark only ever reaches the label through a shown price, so
    // when the price is hidden it is neither printed nor validated.
    if settings.price_source != PriceSource::Hidden && !is_print_safe(&settings.currency_mark) {
        issues.push(LabelIssue {
            seq: None,
            field: "Currency mark",
            message: "currency mark contains characters that cannot be printed safely".to_string(),
        });
    }

    struct Pending {
        label: PreparedLabel,
        name_multiplier: u32,
    }
    let mut pending: Vec<Pending> = Vec::new();

    for line in &input.lines {
        let copies = match resolve_copies(line.stickers, input.copies_override) {
            Copies::Skip => continue,
            Copies::Missing => {
                issues.push(row_issue(
                    line.seq,
                    "Stickers",
                    "enter the number of stickers to print",
                ));
                continue;
            }
            Copies::Use(count) => count,
        };

        if line.item_name.trim().is_empty() {
            issues.push(row_issue(line.seq, "Item name", "enter the item name"));
        }
        if line.barcode.trim().is_empty() {
            issues.push(row_issue(line.seq, "Barcode", "enter the barcode"));
        }
        if let Some(issue) = safe_issue(Some(line.seq), "Barcode", is_print_safe(&line.barcode)) {
            issues.push(issue);
        }
        if !line.barcode.trim().is_empty() && is_print_safe(&line.barcode) {
            if let Some(issue) = barcode_width_issue(line.seq, &line.barcode, &geometry) {
                issues.push(issue);
            }
        }

        let (printed_name, size) =
            split_uniform_size(&line.item_name, &line.group, &line.custom_group);
        if let Some(issue) = safe_issue(Some(line.seq), "Item name", is_print_safe(&printed_name)) {
            issues.push(issue);
        }
        if !size.is_empty() {
            if let Some(issue) = safe_issue(Some(line.seq), "Size", is_print_safe(&size)) {
                issues.push(issue);
            }
            if let Some(issue) = size_text_fit_issue(line.seq, &size, &geometry) {
                issues.push(issue);
            }
        }

        let price = match settings.price_source {
            PriceSource::Hidden => None,
            // The original numeric text is preserved (trimmed only of
            // surrounding whitespace); "005.00" stays "005.00".
            PriceSource::SellingPrice => match validate_price_text(&line.selling_price) {
                Ok(_) => Some(format!(
                    "{}{}",
                    settings.currency_mark,
                    line.selling_price.trim()
                )),
                Err(message) => {
                    issues.push(row_issue(line.seq, "Selling price", message));
                    None
                }
            },
            PriceSource::Mrp => match validate_price_text(&line.mrp) {
                Ok(_) => Some(format!("{}{}", settings.currency_mark, line.mrp.trim())),
                Err(message) => {
                    issues.push(row_issue(line.seq, "MRP", message));
                    None
                }
            },
        };

        let date = match settings.date_source {
            DateSource::Hidden => None,
            DateSource::PurchaseBillDate => {
                if line.bill_date.trim().is_empty() {
                    None
                } else {
                    Some(line.bill_date.clone())
                }
            }
            DateSource::Today => match &input.today_date {
                Some(today) if !today.trim().is_empty() => Some(today.clone()),
                _ => {
                    issues.push(row_issue(line.seq, "Date", "today's date is required"));
                    None
                }
            },
        };
        if let Some(value) = &date {
            if let Some(issue) = safe_issue(Some(line.seq), "Date", is_print_safe(value)) {
                issues.push(issue);
            }
        }

        let name_multiplier = if settings.layout.name.visible {
            match fitting_name_multiplier(
                printed_name.chars().count(),
                settings.layout.name.x_multiplier,
                settings.layout.name.min_x_multiplier,
                geometry.name_font_char_width_dots,
                geometry.name_max_width_dots,
            ) {
                Some(multiplier) => multiplier,
                None => {
                    issues.push(row_issue(
                        line.seq,
                        "Item name",
                        "item name does not fit the configured label width",
                    ));
                    settings.layout.name.min_x_multiplier
                }
            }
        } else {
            settings.layout.name.x_multiplier
        };

        pending.push(Pending {
            label: PreparedLabel {
                seq: line.seq,
                item_name: line.item_name.clone(),
                printed_name,
                size,
                barcode: line.barcode.clone(),
                price,
                date,
                copies,
            },
            name_multiplier,
        });
    }

    if !issues.is_empty() {
        return Err(issues);
    }

    let total: u64 = pending
        .iter()
        .map(|pending| u64::from(pending.label.copies))
        .sum();
    if total > u64::from(MAX_LABELS_PER_JOB) {
        return Err(vec![LabelIssue {
            seq: None,
            field: "Stickers",
            message: format!(
                "this batch requests {total} labels; one job is limited to \
                 {MAX_LABELS_PER_JOB} labels (split the batch)"
            ),
        }]);
    }
    let label_count = total as u32;

    let tspl_bytes = if pending.is_empty() {
        Vec::new()
    } else {
        let labels: Vec<tspl::RenderLabel<'_>> = pending
            .iter()
            .map(|pending| tspl::RenderLabel {
                label: &pending.label,
                name_x_multiplier: pending.name_multiplier,
            })
            .collect();
        match tspl::build_tspl(&geometry, &labels) {
            Ok(bytes) => bytes,
            Err(render_issues) => return Err(render_issues),
        }
    };

    let labels = pending.into_iter().map(|pending| pending.label).collect();
    Ok(LabelJob {
        tspl: tspl_bytes,
        labels,
        label_count,
        label_width_dots: geometry.width_dots,
        label_height_dots: geometry.height_dots,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(
        seq: u64,
        name: &str,
        group: &str,
        custom: &str,
        barcode: &str,
        price: &str,
        mrp: &str,
        date: &str,
        stickers: Option<u32>,
    ) -> StickerLineSnapshot {
        StickerLineSnapshot {
            seq,
            item_name: name.to_string(),
            group: group.to_string(),
            custom_group: custom.to_string(),
            barcode: barcode.to_string(),
            selling_price: price.to_string(),
            mrp: mrp.to_string(),
            bill_date: date.to_string(),
            stickers,
        }
    }

    fn batch(lines: Vec<StickerLineSnapshot>) -> StickerBatchInput {
        StickerBatchInput {
            lines,
            copies_override: None,
            today_date: None,
        }
    }

    fn default_line() -> StickerLineSnapshot {
        line(
            1,
            "KPS TRACK SUIT 30",
            "Uniforms",
            "",
            "A7297",
            "1150",
            "1500",
            "19/10/2026",
            Some(2),
        )
    }

    #[test]
    fn default_layout_maps_reference_geometry() {
        let geometry = StickerLayout::default().geometry().unwrap();
        assert_eq!(geometry.width_dots, 400);
        assert_eq!(geometry.height_dots, 200);
        assert_eq!(geometry.gap_dots, 24);
        assert_eq!(geometry.name.x, 18);
        assert_eq!(geometry.name.y, 10);
        assert_eq!(geometry.price.x, 265);
        assert_eq!(geometry.barcode.x, 18);
        assert_eq!(geometry.barcode.y, 54);
        assert_eq!(geometry.barcode.height, 62);
        assert_eq!(geometry.code_text.y, 124);
        assert_eq!(geometry.date.x, 150);
        assert_eq!(geometry.date.y, 166);
        assert_eq!((geometry.size_box.x1, geometry.size_box.y1), (332, 116));
        assert_eq!((geometry.size_box.x2, geometry.size_box.y2), (386, 180));
        assert_eq!((geometry.size_text.x, geometry.size_text.y), (342, 128));
    }

    #[test]
    fn mm_to_dots_rounds_nearest_and_rejects_invalid() {
        assert_eq!(mm_to_dots(50.0, 203).unwrap(), 400);
        assert_eq!(mm_to_dots(25.0, 203).unwrap(), 200);
        assert_eq!(mm_to_dots(3.0, 203).unwrap(), 24);
        assert!(mm_to_dots(f64::NAN, 203).is_err());
        assert!(mm_to_dots(f64::INFINITY, 203).is_err());
        assert!(mm_to_dots(-1.0, 203).is_err());
        assert!(mm_to_dots(1.0, 0).is_err());
    }

    #[test]
    fn uniform_detection_and_size_extraction() {
        assert!(is_builtin_uniform("Uniforms", ""));
        assert!(is_builtin_uniform(" uniforms ", " "));
        assert!(!is_builtin_uniform("Uniforms", "House Uniforms"));
        assert!(!is_builtin_uniform("Shirts", ""));

        assert_eq!(
            split_uniform_size("KPS TRACK SUIT 30", "Uniforms", ""),
            ("KPS TRACK SUIT".to_string(), "30".to_string())
        );
        assert_eq!(
            split_uniform_size("TRACK SUIT", "Uniforms", ""),
            ("TRACK".to_string(), "SUIT".to_string())
        );
        assert_eq!(
            split_uniform_size("TRACK", "Uniforms", ""),
            ("TRACK".to_string(), String::new())
        );
        // A custom category named "Uniforms" is not built-in: full name, no size.
        assert_eq!(
            split_uniform_size("KPS TRACK SUIT 30", "Uniforms", "KPS Uniforms"),
            ("KPS TRACK SUIT 30".to_string(), String::new())
        );
        assert_eq!(
            split_uniform_size("Shirt", "Shirts", ""),
            ("Shirt".to_string(), String::new())
        );
    }

    #[test]
    fn happy_path_builds_exact_bytes() {
        let job = build_label_job(&StickerSettings::default(), &batch(vec![default_line()]))
            .expect("valid batch");
        assert_eq!(job.label_count, 2);
        assert_eq!(job.labels.len(), 1);
        let label = &job.labels[0];
        assert_eq!(label.item_name, "KPS TRACK SUIT 30");
        assert_eq!(label.printed_name, "KPS TRACK SUIT");
        assert_eq!(label.size, "30");
        assert_eq!(label.barcode, "A7297");
        assert_eq!(label.price.as_deref(), Some("Rs.1150"));
        assert_eq!(label.date.as_deref(), Some("19/10/2026"));
        assert_eq!(label.copies, 2);

        let text = String::from_utf8(job.tspl).unwrap();
        for expected in [
            "SIZE 50 mm,25 mm",
            "GAP 3 mm,0 mm",
            "DIRECTION 1",
            "REFERENCE 0,0",
            "OFFSET 0 mm",
            "CODEPAGE 1252",
            "BARCODE 18,54,\"128\",62,0,0,2,4,\"A7297\"",
            "PRINT 1,2",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in {text}");
        }
    }

    #[test]
    fn hidden_price_skips_validation_and_command() {
        let mut settings = StickerSettings::default();
        settings.price_source = PriceSource::Hidden;
        let mut row = default_line();
        row.selling_price = "not a price".to_string();
        let job = build_label_job(&settings, &batch(vec![row])).unwrap();
        assert!(job.labels[0].price.is_none());
        let text = String::from_utf8(job.tspl).unwrap();
        assert!(!text.contains("Rs."));
    }

    #[test]
    fn mrp_source_uses_snapshot_text() {
        let mut settings = StickerSettings::default();
        settings.price_source = PriceSource::Mrp;
        let job = build_label_job(&settings, &batch(vec![default_line()])).unwrap();
        // Selling price is ignored; MRP (1500) is used exactly.
        assert_eq!(job.labels[0].price.as_deref(), Some("Rs.1500"));
    }

    #[test]
    fn malformed_prices_are_rejected() {
        for bad in [
            "", "abc", "1,000", "1e3", "1.2.3", "-5", "10 20", "12.3.4x", "+", ".",
        ] {
            let mut row = default_line();
            row.selling_price = bad.to_string();
            let result = build_label_job(&StickerSettings::default(), &batch(vec![row]));
            assert!(result.is_err(), "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn zero_and_original_price_text_are_preserved() {
        let mut zero = default_line();
        zero.selling_price = "0".to_string();
        let job = build_label_job(&StickerSettings::default(), &batch(vec![zero])).unwrap();
        assert_eq!(job.labels[0].price.as_deref(), Some("Rs.0"));

        let mut exact = default_line();
        exact.selling_price = "005.00".to_string();
        let job = build_label_job(&StickerSettings::default(), &batch(vec![exact])).unwrap();
        assert_eq!(job.labels[0].price.as_deref(), Some("Rs.005.00"));
    }

    #[test]
    fn blank_stickers_needs_override_and_zero_skips() {
        let mut row = default_line();
        row.stickers = None;
        let err = build_label_job(&StickerSettings::default(), &batch(vec![row.clone()]))
            .expect_err("blank without override");
        assert_eq!(err[0].field, "Stickers");
        assert_eq!(err[0].seq, Some(1));

        let mut input = batch(vec![row]);
        input.copies_override = Some(4);
        let job = build_label_job(&StickerSettings::default(), &input).unwrap();
        assert_eq!(job.labels[0].copies, 4);

        let mut zero = default_line();
        zero.stickers = Some(0);
        let job = build_label_job(&StickerSettings::default(), &batch(vec![zero])).unwrap();
        assert_eq!(job.label_count, 0);
        assert!(job.labels.is_empty());
        assert!(job.tspl.is_empty());
    }

    #[test]
    fn copies_are_totals_never_multiplied() {
        let mut row = default_line();
        row.stickers = Some(7);
        let job = build_label_job(&StickerSettings::default(), &batch(vec![row])).unwrap();
        assert_eq!(job.labels[0].copies, 7);
        assert_eq!(job.label_count, 7);
    }

    #[test]
    fn date_sources_map_exactly() {
        // Purchase bill date by default.
        let job =
            build_label_job(&StickerSettings::default(), &batch(vec![default_line()])).unwrap();
        assert_eq!(job.labels[0].date.as_deref(), Some("19/10/2026"));

        // Blank purchase date is omitted.
        let mut blank = default_line();
        blank.bill_date = "  ".to_string();
        let job = build_label_job(&StickerSettings::default(), &batch(vec![blank])).unwrap();
        assert!(job.labels[0].date.is_none());

        // Today requires the caller-supplied string.
        let mut settings = StickerSettings::default();
        settings.date_source = DateSource::Today;
        let err =
            build_label_job(&settings, &batch(vec![default_line()])).expect_err("today missing");
        assert_eq!(err[0].field, "Date");
        let mut input = batch(vec![default_line()]);
        input.today_date = Some("05/12/2026".to_string());
        let job = build_label_job(&settings, &input).unwrap();
        assert_eq!(job.labels[0].date.as_deref(), Some("05/12/2026"));

        // Hidden omits regardless.
        settings.date_source = DateSource::Hidden;
        let job = build_label_job(&settings, &batch(vec![default_line()])).unwrap();
        assert!(job.labels[0].date.is_none());
    }

    #[test]
    fn barcode_must_be_nonblank_printable_ascii() {
        for bad in ["", "  ", "AB\nCD", "AB\"CD", "AB\u{e9}CD"] {
            let mut row = default_line();
            row.barcode = bad.to_string();
            let result = build_label_job(&StickerSettings::default(), &batch(vec![row]));
            assert!(result.is_err(), "expected barcode {bad:?} rejected");
        }
    }

    #[test]
    fn name_with_unsafe_characters_is_rejected() {
        let mut row = default_line();
        row.item_name = "TRACK\u{20b9}SUIT".to_string();
        let err = build_label_job(&StickerSettings::default(), &batch(vec![row]))
            .expect_err("non-ascii name");
        assert!(err.iter().any(|issue| issue.field == "Item name"));
    }

    #[test]
    fn any_issue_aborts_the_whole_batch() {
        let good = default_line();
        let mut bad = line(2, "SHIRT", "Shirts", "", "B0001", "", "500", "", Some(1));
        bad.selling_price = "oops".to_string();
        let err =
            build_label_job(&StickerSettings::default(), &batch(vec![good, bad])).unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].seq, Some(2));
        assert_eq!(err[0].field, "Selling price");
    }

    #[test]
    fn long_name_overflow_is_a_named_error() {
        let mut row = default_line();
        row.item_name = "A".repeat(100);
        let err = build_label_job(&StickerSettings::default(), &batch(vec![row])).unwrap_err();
        assert!(err.iter().any(|issue| issue.field == "Item name"));
        assert!(err[0].message.contains("does not fit"));
    }

    #[test]
    fn name_multiplier_is_reduced_in_the_output_bytes() {
        let mut settings = StickerSettings::default();
        // 20 chars * 8 dots = 160 at x1, 320 at x2, 480 at x3.
        settings.layout.name.x_multiplier = 3;
        settings.layout.name.max_width_mm = 20.0; // 160 dots
        let mut row = default_line();
        row.group = "Shirts".to_string();
        row.item_name = "ABCDEFGHIJKLMNOPQRST".to_string();
        let job = build_label_job(&settings, &batch(vec![row])).unwrap();
        let text = String::from_utf8(job.tspl).unwrap();
        assert!(
            text.contains("\"0\",0,1,1,\"ABCDEFGHIJKLMNOPQRST\""),
            "expected reduced x multiplier in {text}"
        );
    }

    #[test]
    fn fitting_multiplier_reduces_then_fails() {
        // 30 chars at 8 dots: 240 dots at x1, 480 at x2.
        assert_eq!(fitting_name_multiplier(30, 2, 1, 8, 400), Some(1));
        assert_eq!(fitting_name_multiplier(30, 2, 1, 8, 200), None);
        assert_eq!(fitting_name_multiplier(10, 1, 1, 8, 80), Some(1));
    }

    #[test]
    fn invalid_layout_is_rejected() {
        let mut settings = StickerSettings::default();
        settings.layout.label_width_mm = 0.0;
        assert!(build_label_job(&settings, &batch(vec![default_line()])).is_err());

        let mut settings = StickerSettings::default();
        settings.layout.size_box.x2_mm = 60.0;
        assert!(build_label_job(&settings, &batch(vec![default_line()])).is_err());
    }

    #[test]
    fn printer_target_round_trips_through_json() {
        let queue = PrinterTarget::OsQueue("TE244".to_string());
        let json = serde_json::to_string(&queue).unwrap();
        assert!(json.contains("\"os_queue\""), "{json}");
        assert_eq!(serde_json::from_str::<PrinterTarget>(&json).unwrap(), queue);

        let tcp = PrinterTarget::RawTcp {
            host: "10.0.0.5".to_string(),
            port: 9100,
        };
        let json = serde_json::to_string(&tcp).unwrap();
        assert!(json.contains("\"raw_tcp\""), "{json}");
        assert_eq!(serde_json::from_str::<PrinterTarget>(&json).unwrap(), tcp);
    }

    #[test]
    fn named_printer_targets_coexist_and_round_trip() {
        let targets = vec![
            NamedPrinterTarget {
                id: "usb".to_string(),
                name: "USB TE244".to_string(),
                target: PrinterTarget::OsQueue("TE244".to_string()),
            },
            NamedPrinterTarget {
                id: "lan".to_string(),
                name: "LAN printer".to_string(),
                target: PrinterTarget::RawTcp {
                    host: "10.0.0.5".to_string(),
                    port: 9100,
                },
            },
        ];
        let json = serde_json::to_string(&targets).unwrap();
        let back: Vec<NamedPrinterTarget> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, targets);
    }

    #[test]
    fn default_settings_have_no_target_and_no_selection() {
        let settings = StickerSettings::default();
        assert!(settings.targets.is_empty());
        assert_eq!(settings.selected_target_id, None);
        assert!(settings.selected_target().is_none());
    }

    #[test]
    fn selected_target_resolves_and_missing_id_is_none() {
        let mut settings = StickerSettings::default();
        settings.targets.push(NamedPrinterTarget {
            id: "usb".to_string(),
            name: "USB".to_string(),
            target: PrinterTarget::OsQueue("TE244".to_string()),
        });
        let expected = PrinterTarget::OsQueue("TE244".to_string());
        settings.selected_target_id = Some("usb".to_string());
        assert_eq!(settings.selected_target(), Some(&expected));
        settings.selected_target_id = Some("removed".to_string());
        assert!(settings.selected_target().is_none());
    }

    #[test]
    fn price_grammar_accepts_zero_and_short_forms_but_not_negatives() {
        for ok in ["0", "0.00", "005.00", "+5", ".5", "1.", " 1150 "] {
            assert!(validate_price_text(ok).is_ok(), "expected {ok:?} valid");
        }
        assert_eq!(validate_price_text("-5").unwrap_err(), "cannot be negative");
        assert_eq!(
            validate_price_text("-0.30").unwrap_err(),
            "cannot be negative"
        );
        for bad in [
            "", "   ", "+", ".", "-", "--5", "1..0", "1,0", "1e3", "10 20",
        ] {
            assert!(
                validate_price_text(bad).is_err(),
                "expected {bad:?} invalid"
            );
        }
    }

    #[test]
    fn hidden_price_skips_currency_mark_validation() {
        let mut settings = StickerSettings::default();
        settings.price_source = PriceSource::Hidden;
        settings.currency_mark = "Rs.\u{20b9}".to_string();
        let job = build_label_job(&settings, &batch(vec![default_line()])).unwrap();
        assert!(job.labels[0].price.is_none());

        settings.price_source = PriceSource::SellingPrice;
        let err = build_label_job(&settings, &batch(vec![default_line()])).unwrap_err();
        assert_eq!(err[0].field, "Currency mark");
    }

    #[test]
    fn label_total_is_capped_at_500() {
        let mut at_cap = default_line();
        at_cap.stickers = Some(MAX_LABELS_PER_JOB);
        let job = build_label_job(&StickerSettings::default(), &batch(vec![at_cap])).unwrap();
        assert_eq!(job.label_count, MAX_LABELS_PER_JOB);

        let mut over = default_line();
        over.stickers = Some(MAX_LABELS_PER_JOB + 1);
        let err = build_label_job(&StickerSettings::default(), &batch(vec![over])).unwrap_err();
        assert_eq!(err[0].field, "Stickers");
        assert_eq!(err[0].seq, None);

        // Two rows that individually pass but sum above the cap.
        let mut first = default_line();
        first.stickers = Some(300);
        let mut second = default_line();
        second.seq = 2;
        second.stickers = Some(300);
        let err =
            build_label_job(&StickerSettings::default(), &batch(vec![first, second])).unwrap_err();
        assert_eq!(err[0].field, "Stickers");
    }

    #[test]
    fn barcode_width_bound_must_fit_the_label() {
        // The default five-character code fits the 400-dot label.
        assert!(build_label_job(&StickerSettings::default(), &batch(vec![default_line()])).is_ok());

        // A long Code 128 payload exceeds the conservative bound.
        let mut row = default_line();
        row.barcode = "A".repeat(40);
        let err = build_label_job(&StickerSettings::default(), &batch(vec![row])).unwrap_err();
        assert!(err.iter().any(|issue| issue.field == "Barcode"));

        assert!(code128_width_dots(5, 2) < code128_width_dots(40, 2));
        assert_eq!(code128_width_dots(0, 2), (2 * 11 + 33) * 2);
    }

    #[test]
    fn size_text_must_stay_inside_its_box() {
        // Default "30" fits inside the default size box.
        assert!(build_label_job(&StickerSettings::default(), &batch(vec![default_line()])).is_ok());

        // A narrower box overflows the conservative text bound.
        let mut settings = StickerSettings::default();
        settings.layout.size_box.x2_mm = 44.0;
        let err = build_label_job(&settings, &batch(vec![default_line()])).unwrap_err();
        assert!(err.iter().any(|issue| issue.field == "Size text"));
    }

    #[test]
    fn price_original_text_is_preserved_without_surrounding_whitespace() {
        let mut row = default_line();
        row.selling_price = " 005.00 ".to_string();
        let job = build_label_job(&StickerSettings::default(), &batch(vec![row])).unwrap();
        assert_eq!(job.labels[0].price.as_deref(), Some("Rs.005.00"));
    }

    #[test]
    fn golden_single_label_stream_is_byte_exact() {
        let job = build_label_job(&StickerSettings::default(), &batch(vec![default_line()]))
            .expect("valid batch");
        let expected = r#"SIZE 50 mm,25 mm
GAP 3 mm,0 mm
DIRECTION 1
REFERENCE 0,0
OFFSET 0 mm
SET PEEL OFF
SET CUTTER OFF
SET TEAR ON
CODEPAGE 1252
CLS
TEXT 18,10,"0",0,1,1,"KPS TRACK SUIT"
TEXT 265,10,"0",0,1,1,"Rs.1150"
BARCODE 18,54,"128",62,0,0,2,4,"A7297"
TEXT 18,124,"0",0,1,1,"A7297"
TEXT 150,166,"0",0,1,1,"19/10/2026"
BOX 332,116,386,180,1
TEXT 342,128,"0",0,2,2,"30"
PRINT 1,2
"#;
        assert_eq!(String::from_utf8(job.tspl).unwrap(), expected);
    }

    #[test]
    fn edited_label_gap_offset_and_position_change_the_commands() {
        let mut settings = StickerSettings::default();
        settings.layout.label_width_mm = 60.0;
        settings.layout.label_height_mm = 30.0;
        settings.layout.gap_mm = 4.0;
        settings.layout.offset_mm = 1.0;
        // Every geometry position is independent: move only the price.
        settings.layout.price.x_mm = 40.0;
        let mut row = default_line();
        row.stickers = Some(1);
        let job = build_label_job(&settings, &batch(vec![row])).unwrap();
        let text = String::from_utf8(job.tspl).unwrap();
        assert!(
            text.starts_with("SIZE 60 mm,30 mm\nGAP 4 mm,0 mm\n"),
            "{text}"
        );
        assert!(text.contains("OFFSET 1 mm\n"), "{text}");
        // 40 mm at 203 dpi is 319.7 -> 320 dots.
        assert!(
            text.contains("TEXT 320,10,\"0\",0,1,1,\"Rs.1150\""),
            "{text}"
        );
    }

    #[test]
    fn per_axis_dpi_convert_independently() {
        let mut layout = StickerLayout::default();
        layout.dpi_x = 203;
        layout.dpi_y = 300;
        let geometry = layout.geometry().unwrap();
        assert_eq!(geometry.width_dots, 400); // 50 mm at 203 dpi
        assert_eq!(geometry.height_dots, 295); // 25 mm at 300 dpi, nearest
        assert_eq!(geometry.name.x, 18); // horizontal DPI drives x
        assert_eq!(geometry.name.y, 15); // vertical DPI drives y
    }
}
