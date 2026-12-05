//! Pure barcode-sticker printing core (phase P0).
//!
//! This module owns the sticker domain model, the TSPL renderer and per-user
//! settings persistence. It depends on no GPUI, storage, transport or device
//! API and never opens a printer. The frozen API is re-exported here so the
//! transport, history and UI lanes have one stable import path.
//!
//! `history` is declared below because its file is present and compiles. It is
//! owned by its own lane; this core module never opens the history database.
//!
//! `transport` remains owned by the transport lane and is not declared here
//! until that module compiles in this tree; declaring a broken module would
//! break the whole crate. The hand-off notes list the remaining errors.

pub mod history;
pub mod model;
pub mod settings;
pub mod tspl;

pub use model::{
    BarcodeElement, DEFAULT_CURRENCY_MARK, DEFAULT_DPI, DateSource, LabelGeometry, LabelIssue,
    LabelJob, LayoutError, MAX_LABELS_PER_JOB, MM_PER_INCH, NameElement, NamedPrinterTarget,
    PreparedLabel, PriceSource, PrinterTarget, SizeBoxElement, StickerBatchInput, StickerLayout,
    StickerLineSnapshot, StickerSettings, TextElement, build_label_job, code128_width_dots,
    fitting_name_multiplier, format_mm, is_builtin_uniform, mm_to_dots, split_uniform_size,
    validate_price_text,
};
pub use settings::{SETTINGS_SCHEMA_VERSION, SettingsError, load_settings, save_settings};
