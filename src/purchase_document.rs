//! Typed purchase-document domain boundary.
//!
//! This module is pure: it depends on the pricing engine, exact decimals,
//! UUIDs and serialization, never on SQLite or UI entities. Persistence lives in
//! [`crate::storage`] and consumes these types in one direction only.
//!
//! Two ideas are kept deliberately separate:
//!
//! * The **raw capture** stores every entered character, including blank,
//!   zero and partially typed numeric text. It never carries trusted totals.
//! * The **frozen calculation snapshot** is derived once by the existing
//!   pricing engine and then stored as canonical decimal strings. Reopening a
//!   document reads the stored snapshot; it is not recomputed with a future
//!   calculator.
//!
//! A purchase draft save never creates or updates an item or party master. Item and
//! party references are nullable, and a link is only ever claimed through an
//! explicit [`IdentityResolution`] method, never inferred from a duplicate name.
//! Historical line prices stay frozen while party contact details are read live
//! from the parties table on reopen.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::pricing::{self, BillAdjustmentInput, DiscountKind, GstInput, PriceError};

/// Calculation-policy marker stored alongside a frozen snapshot. Bump only when
/// the meaning of a derived value changes; readers must trust the stored
/// numbers, not a new policy.
pub const CALCULATION_POLICY_VERSION: i32 = 1;

// ---------------------------------------------------------------------------
// Modes and small enums
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscountMode {
    Percent,
    Rupees,
}

impl DiscountMode {
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Percent => "percent",
            Self::Rupees => "rupees",
        }
    }

    pub fn from_key(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("percent") {
            Some(Self::Percent)
        } else if value.eq_ignore_ascii_case("rupees") {
            Some(Self::Rupees)
        } else {
            None
        }
    }

    /// Item and bill discounts both map rupee input to a per-unit priced kind.
    /// The bill calculator reinterprets the resulting amount as a flat
    /// bill-level rupee deduction; see [`crate::pricing`].
    pub const fn pricing_kind(self) -> DiscountKind {
        match self {
            Self::Percent => DiscountKind::Percent,
            Self::Rupees => DiscountKind::RupeesPerUnit,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GstMode {
    SgstCgst,
    Igst,
}

impl GstMode {
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::SgstCgst => "sgst_cgst",
            Self::Igst => "igst",
        }
    }

    pub fn from_key(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("sgst_cgst") {
            Some(Self::SgstCgst)
        } else if value.eq_ignore_ascii_case("igst") {
            Some(Self::Igst)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentMode {
    Cash,
    Credit,
}

impl PaymentMode {
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Cash => "cash",
            Self::Credit => "credit",
        }
    }

    pub fn from_key(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("cash") {
            Some(Self::Cash)
        } else if value.eq_ignore_ascii_case("credit") {
            Some(Self::Credit)
        } else {
            None
        }
    }
}

/// How a line's nullable catalog link was established. A new catalog candidate
/// is a note to the user, not a created master record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityResolution {
    /// No catalog item is linked; the line is identified by its captured text.
    Unresolved,
    /// A catalog item was chosen explicitly by the user.
    ExplicitManual,
    /// A catalog item was linked by an exact barcode match.
    ExactBarcode,
    /// The line looks like a new catalog item; no master row exists yet.
    NewCatalogCandidate,
    /// A master row was genuinely created by the user's explicit Add action.
    /// Never assigned by a draft save, autosave or mere typing.
    CreatedOnAdd,
}

impl IdentityResolution {
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Unresolved => "unresolved",
            Self::ExplicitManual => "explicit_manual",
            Self::ExactBarcode => "exact_barcode",
            Self::NewCatalogCandidate => "new_catalog_candidate",
            Self::CreatedOnAdd => "created_on_add",
        }
    }

    pub fn from_key(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("unresolved") {
            Some(Self::Unresolved)
        } else if value.eq_ignore_ascii_case("explicit_manual") {
            Some(Self::ExplicitManual)
        } else if value.eq_ignore_ascii_case("exact_barcode") {
            Some(Self::ExactBarcode)
        } else if value.eq_ignore_ascii_case("new_catalog_candidate") {
            Some(Self::NewCatalogCandidate)
        } else if value.eq_ignore_ascii_case("created_on_add") {
            Some(Self::CreatedOnAdd)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Generated barcode number space (single shared source)
// ---------------------------------------------------------------------------

/// Lowest number a generated `J` code may carry. The exact code is
/// `format!("J{number:06}")`, so the first possible code is `J100000`.
pub const BARCODE_NUMBER_MIN: i64 = 100_000;
/// Highest number a generated `J` code may carry (`J999999`).
pub const BARCODE_NUMBER_MAX: i64 = 999_999;

/// Render a reserved number as `J` + six digits, or `None` when it is outside
/// the reserved number space. This is the only formatting path; storage and the
/// UI share it instead of duplicating the range constants.
pub fn generated_barcode(number: i64) -> Option<String> {
    (BARCODE_NUMBER_MIN..=BARCODE_NUMBER_MAX)
        .contains(&number)
        .then(|| format!("J{number:06}"))
}

// ---------------------------------------------------------------------------
// Capture types (raw entered input)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupplierCapture {
    /// Nullable link to an existing party master. A name is never auto-merged.
    pub party_id: Option<Uuid>,
    pub name: String,
    pub contact: String,
    pub address: String,
    pub gstin: String,
    pub email: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineCapture {
    /// Stable per-document line identity.
    pub line_id: Uuid,
    /// Nullable link to an existing item master.
    pub item_id: Option<Uuid>,
    pub identity_resolution: IdentityResolution,
    pub barcode: String,
    pub item_name: String,
    pub group: String,
    pub custom_group: String,
    pub size: String,
    pub hsn: String,
    pub quantity: String,
    pub vendor_rate: String,
    pub item_discount_mode: DiscountMode,
    pub item_discount_value: String,
    pub gst_mode: GstMode,
    pub sgst: String,
    pub cgst: String,
    pub igst: String,
    pub mrp: String,
    pub selling_price: String,
    pub sticker_quantity: String,
    /// Stable insertion order within the document. Distinct from the line UUID.
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillAdjustmentCapture {
    pub discount_mode: DiscountMode,
    pub discount_value: String,
    pub freight: String,
    /// Blank means automatic whole-rupee rounding; an entered value (including
    /// `0`) is a manual signed adjustment. Blank and explicit zero stay distinct.
    pub roundoff: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurchaseCapture {
    pub document_id: Uuid,
    pub supplier: SupplierCapture,
    pub supplier_invoice_number: String,
    pub bill_date: String,
    pub payment_mode: PaymentMode,
    pub lines: Vec<LineCapture>,
    pub adjustment: BillAdjustmentCapture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityIssueKind {
    /// No catalog item is linked; the line is identified only by typed text.
    Unresolved,
    /// The line looks like a new catalog item, but no master row has been
    /// created. Creating one requires the explicit Add command.
    NewCandidate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityIssue {
    pub line_id: Uuid,
    pub seq: u64,
    pub item_name: String,
    pub kind: IdentityIssueKind,
}

impl PurchaseCapture {
    /// Structural identity/order validation, independent of price completeness.
    pub fn validate(&self) -> Result<(), CaptureError> {
        if self.document_id.is_nil() {
            return Err(CaptureError::NilDocumentId);
        }
        let mut seen_ids = BTreeSet::new();
        let mut seen_seq = BTreeSet::new();
        for line in &self.lines {
            if line.line_id.is_nil() {
                return Err(CaptureError::NilLineId { seq: line.seq });
            }
            if !seen_ids.insert(line.line_id) {
                return Err(CaptureError::DuplicateLineId {
                    line_id: line.line_id,
                });
            }
            if line.seq == 0 {
                return Err(CaptureError::ZeroLineSequence { index: 0 });
            }
            if !seen_seq.insert(line.seq) {
                return Err(CaptureError::DuplicateLineSequence { seq: line.seq });
            }
            if let Some(item_id) = line.item_id {
                if item_id.is_nil() {
                    return Err(CaptureError::NilItemId {
                        line_id: line.line_id,
                    });
                }
            }
            let linked = line.item_id.is_some();
            let consistent = match line.identity_resolution {
                IdentityResolution::Unresolved | IdentityResolution::NewCatalogCandidate => !linked,
                IdentityResolution::ExplicitManual
                | IdentityResolution::ExactBarcode
                | IdentityResolution::CreatedOnAdd => linked,
            };
            if !consistent {
                return Err(CaptureError::InconsistentIdentity {
                    line_id: line.line_id,
                    resolution: line.identity_resolution,
                    has_item: linked,
                });
            }
        }
        Ok(())
    }

    /// Lines whose catalog identity is not yet resolved. Unresolved and
    /// new-candidate lines are both reported; a new candidate is a note to the
    /// user, not a created master record. This is informational and never
    /// blocks a draft save.
    pub fn identity_issues(&self) -> Vec<IdentityIssue> {
        self.lines
            .iter()
            .filter_map(|line| {
                let kind = match line.identity_resolution {
                    IdentityResolution::Unresolved => IdentityIssueKind::Unresolved,
                    IdentityResolution::NewCatalogCandidate => IdentityIssueKind::NewCandidate,
                    _ => return None,
                };
                Some(IdentityIssue {
                    line_id: line.line_id,
                    seq: line.seq,
                    item_name: line.item_name.clone(),
                    kind,
                })
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Frozen calculation snapshot
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineCalculation {
    pub line_id: Uuid,
    pub unit_after_discount: String,
    pub unit_gst: String,
    pub unit_including_gst: String,
    pub quantity: String,
    pub taxable_total: String,
    pub gst_total: String,
    pub total: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillCalculation {
    pub items_total: String,
    pub item_gst: String,
    pub bill_discount: String,
    pub freight: String,
    pub roundoff: String,
    pub precision_adjustment: String,
    pub payable: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalculationSnapshot {
    pub policy_version: i32,
    pub lines: Vec<LineCalculation>,
    pub bill: BillCalculation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IssueScope {
    Line { line_id: Uuid, seq: u64 },
    Bill,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletenessIssue {
    pub scope: IssueScope,
    pub field: String,
    pub message: String,
}

/// Canonical decimal text: normalized (no trailing zeros) and exactly
/// round-trippable. `Decimal::ZERO` renders as `"0"`.
fn canonical(value: Decimal) -> String {
    value.normalize().to_string()
}

/// Price every line and the bill through the existing engine.
///
/// Returns a complete snapshot, or the named issues that prevented one. An
/// empty line list is incomplete rather than a zero-value bill. Callers can
/// never supply trusted totals.
pub fn compute_calculation(
    capture: &PurchaseCapture,
) -> Result<CalculationSnapshot, Vec<CompletenessIssue>> {
    if capture.lines.is_empty() {
        return Err(vec![CompletenessIssue {
            scope: IssueScope::Bill,
            field: "lines".to_owned(),
            message: "add at least one line before the bill can be priced".to_owned(),
        }]);
    }

    let mut issues = Vec::new();
    let mut line_amounts = Vec::with_capacity(capture.lines.len());
    for line in &capture.lines {
        let gst = match line.gst_mode {
            GstMode::SgstCgst => GstInput::Split {
                sgst: &line.sgst,
                cgst: &line.cgst,
            },
            GstMode::Igst => GstInput::Integrated(&line.igst),
        };
        match pricing::line_amounts(&pricing::LineInput {
            vendor_rate: &line.vendor_rate,
            quantity: &line.quantity,
            discount_kind: line.item_discount_mode.pricing_kind(),
            discount: &line.item_discount_value,
            gst,
        }) {
            Ok(amounts) => line_amounts.push((line.line_id, amounts)),
            Err(error) => issues.push(line_issue(line, &error)),
        }
    }
    if !issues.is_empty() {
        return Err(issues);
    }

    let priced: Vec<pricing::LineAmounts> = line_amounts
        .iter()
        .map(|(_, amounts)| amounts.clone())
        .collect();
    let bill = match pricing::bill_amounts(
        &priced,
        &BillAdjustmentInput {
            discount_kind: capture.adjustment.discount_mode.pricing_kind(),
            discount: &capture.adjustment.discount_value,
            freight: &capture.adjustment.freight,
            roundoff: &capture.adjustment.roundoff,
        },
    ) {
        Ok(bill) => bill,
        Err(error) => {
            return Err(vec![CompletenessIssue {
                scope: IssueScope::Bill,
                field: error.field.to_owned(),
                message: error.message.to_owned(),
            }]);
        }
    };

    let lines = line_amounts
        .into_iter()
        .map(|(line_id, amounts)| LineCalculation {
            line_id,
            unit_after_discount: canonical(amounts.unit_after_discount),
            unit_gst: canonical(amounts.unit_gst),
            unit_including_gst: canonical(amounts.unit_including_gst),
            quantity: canonical(amounts.quantity),
            taxable_total: canonical(amounts.taxable_total),
            gst_total: canonical(amounts.gst_total),
            total: canonical(amounts.total),
        })
        .collect();

    Ok(CalculationSnapshot {
        policy_version: CALCULATION_POLICY_VERSION,
        lines,
        bill: BillCalculation {
            items_total: canonical(bill.items_total),
            item_gst: canonical(bill.item_gst),
            bill_discount: canonical(bill.bill_discount),
            freight: canonical(bill.freight),
            roundoff: canonical(bill.roundoff),
            precision_adjustment: canonical(bill.precision_adjustment),
            payable: canonical(bill.payable),
        },
    })
}

fn line_issue(line: &LineCapture, error: &PriceError) -> CompletenessIssue {
    CompletenessIssue {
        scope: IssueScope::Line {
            line_id: line.line_id,
            seq: line.seq,
        },
        field: error.field.to_owned(),
        message: error.message.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Change history
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeScope {
    Document,
    Supplier,
    Adjustment,
    Line,
}

impl ChangeScope {
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Supplier => "supplier",
            Self::Adjustment => "adjustment",
            Self::Line => "line",
        }
    }

    pub fn from_key(value: &str) -> Option<Self> {
        match value {
            "document" => Some(Self::Document),
            "supplier" => Some(Self::Supplier),
            "adjustment" => Some(Self::Adjustment),
            "line" => Some(Self::Line),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentChange {
    pub scope: ChangeScope,
    pub line_id: Option<Uuid>,
    pub field: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttributionSnapshot {
    pub user_id: Option<Uuid>,
    pub user_display_name: Option<String>,
    pub device_id: Option<Uuid>,
    pub device_display_name: Option<String>,
    /// Optional and honest: `None` when the caller did not provide an address.
    pub client_ip: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurchaseHistoryOperation {
    pub document_id: Uuid,
    pub revision: i64,
    pub parent_revision: Option<i64>,
    /// `"create"` for revision 1, `"edit"` for later revisions.
    pub operation: String,
    pub occurred_at_ms: i64,
    pub attribution: AttributionSnapshot,
    pub changes: Vec<DocumentChange>,
}

// ---------------------------------------------------------------------------
// Saved / loaded / search shapes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPurchaseDocument {
    pub capture: PurchaseCapture,
    pub calculation: Option<CalculationSnapshot>,
    pub issues: Vec<CompletenessIssue>,
    pub revision: i64,
    pub parent_revision: Option<i64>,
    pub attribution: AttributionSnapshot,
    pub saved_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartyDisplay {
    /// Live party details read from the parties table on reopen.
    Linked {
        party_id: Uuid,
        name: String,
        address: Option<String>,
        phone: Option<String>,
        gstin: Option<String>,
        email: Option<String>,
    },
    /// No catalog party is linked; the captured text is shown unresolved.
    Unresolved { entered_name: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedPurchaseDocument {
    pub document: SavedPurchaseDocument,
    pub party_display: PartyDisplay,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurchaseSearchResult {
    pub document_id: Uuid,
    pub supplier_invoice_number: String,
    pub supplier_name: Option<String>,
    pub bill_date: String,
    /// Stored bill payment mode (`cash`/`credit`); used by the compact search
    /// dropdown without loading the whole document.
    pub payment_mode: String,
    pub status: String,
    pub revision: i64,
    /// Frozen payable when the document was priced; `None` when incomplete.
    pub saved_payable: Option<String>,
}

// ---------------------------------------------------------------------------
// Save request / receipt
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurchaseAttribution {
    pub user_id: Option<Uuid>,
    pub device_id: Option<Uuid>,
    pub client_ip: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavePurchaseCapture {
    pub command_id: Uuid,
    /// `0` creates the document; otherwise it must equal the current revision.
    pub expected_revision: i64,
    pub capture: PurchaseCapture,
    pub attribution: PurchaseAttribution,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPurchaseReceipt {
    pub command_id: Uuid,
    pub document_id: Uuid,
    pub revision: i64,
    pub parent_revision: Option<i64>,
    /// Database-local, monotonically increasing operation order.
    pub local_sequence: i64,
    pub issues: Vec<CompletenessIssue>,
    /// Advisory only; duplicate supplier invoice numbers are never blocked.
    pub duplicate_invoice_warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureError {
    NilDocumentId,
    MissingLineSequence {
        index: usize,
    },
    InvalidLineSequence {
        index: usize,
    },
    ZeroLineSequence {
        index: usize,
    },
    DuplicateLineSequence {
        seq: u64,
    },
    NilLineId {
        seq: u64,
    },
    DuplicateLineId {
        line_id: Uuid,
    },
    NilItemId {
        line_id: Uuid,
    },
    InconsistentIdentity {
        line_id: Uuid,
        resolution: IdentityResolution,
        has_item: bool,
    },
    InvalidMode {
        field: &'static str,
        value: String,
    },
    MalformedSnapshot(&'static str),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NilDocumentId => formatter.write_str("document id must not be nil"),
            Self::MissingLineSequence { index } => write!(
                formatter,
                "line {index} has no insertion sequence; refusing to mint an unstable id"
            ),
            Self::InvalidLineSequence { index } => {
                write!(formatter, "line {index} has an invalid insertion sequence")
            }
            Self::ZeroLineSequence { index } => {
                write!(formatter, "line {index} has insertion sequence 0")
            }
            Self::DuplicateLineSequence { seq } => {
                write!(formatter, "insertion sequence {seq} is duplicated")
            }
            Self::NilLineId { seq } => write!(formatter, "line {seq} id must not be nil"),
            Self::DuplicateLineId { line_id } => {
                write!(formatter, "line id {line_id} is duplicated")
            }
            Self::NilItemId { line_id } => {
                write!(formatter, "line {line_id} claims a nil item link")
            }
            Self::InconsistentIdentity {
                line_id,
                resolution,
                has_item,
            } => write!(
                formatter,
                "line {line_id} resolution {} disagrees with item link present={has_item}",
                resolution.as_key()
            ),
            Self::InvalidMode { field, value } => {
                write!(formatter, "unknown {field} value {value:?}")
            }
            Self::MalformedSnapshot(reason) => {
                write!(formatter, "snapshot is malformed: {reason}")
            }
        }
    }
}

impl std::error::Error for CaptureError {}

// ---------------------------------------------------------------------------
// Raw JSON -> capture fixture bridge (pure, read-only)
// ---------------------------------------------------------------------------

/// Convert an already supplied raw UI snapshot into typed capture input.
///
/// This opens no file, reads no live preview database and performs no writes.
/// It never trusts a totals field: the snapshot only contributes entered text.
///
/// `document_id` is caller-provided and stable. Every added row must carry a
/// unique positive `seq` that fits `u64`; the line UUID is derived
/// deterministically as UUIDv5 with the document UUID as namespace and the
/// sequence's eight big-endian bytes as the name. Re-capturing the same
/// document/sequence keeps the same line UUID. Missing, zero, duplicate or
/// otherwise invalid sequences are rejected rather than assigned new ids.
pub fn capture_from_ui_snapshot(
    document_id: Uuid,
    snapshot: &Value,
) -> Result<PurchaseCapture, CaptureError> {
    if document_id.is_nil() {
        return Err(CaptureError::NilDocumentId);
    }

    let supplier = snapshot.get("supplier").unwrap_or(&Value::Null);
    let bill = snapshot.get("bill").unwrap_or(&Value::Null);

    let supplier_capture = SupplierCapture {
        party_id: optional_uuid(supplier, "party_id", "party_id must be a UUID")?,
        name: text_field(supplier, "supplier_name", "supplier_name must be a string")?,
        contact: text_field(supplier, "contact", "contact must be a string")?,
        address: text_field(supplier, "address", "address must be a string")?,
        gstin: text_field(supplier, "gstin", "gstin must be a string")?,
        email: text_field(supplier, "email", "email must be a string")?,
    };

    let payment_mode = match mode_string(supplier, "payment_mode", "payment_mode must be a string")?
    {
        None => PaymentMode::Cash,
        Some(value) => PaymentMode::from_key(&value).ok_or(CaptureError::InvalidMode {
            field: "payment_mode",
            value,
        })?,
    };

    let adjustment = BillAdjustmentCapture {
        discount_mode: match mode_string(bill, "discount_mode", "discount_mode must be a string")? {
            None => DiscountMode::Percent,
            Some(value) => DiscountMode::from_key(&value).ok_or(CaptureError::InvalidMode {
                field: "discount_mode",
                value,
            })?,
        },
        discount_value: text_field(bill, "discount_value", "discount_value must be a string")?,
        freight: text_field(bill, "freight", "freight must be a string")?,
        roundoff: text_field(bill, "roundoff", "roundoff must be a string")?,
    };

    let mut lines = Vec::new();
    if let Some(lines_value) = snapshot.get("lines") {
        let array = lines_value
            .as_array()
            .ok_or(CaptureError::MalformedSnapshot("lines must be an array"))?;
        let mut seen_sequences = BTreeSet::new();
        for (index, line) in array.iter().enumerate() {
            let seq = match line.get("seq") {
                None | Some(Value::Null) => {
                    return Err(CaptureError::MissingLineSequence { index });
                }
                Some(value) => value
                    .as_u64()
                    .ok_or(CaptureError::InvalidLineSequence { index })?,
            };
            if seq == 0 {
                return Err(CaptureError::ZeroLineSequence { index });
            }
            if !seen_sequences.insert(seq) {
                return Err(CaptureError::DuplicateLineSequence { seq });
            }

            let item_id = optional_uuid(line, "item_id", "item_id must be a UUID")?;
            let identity_resolution = match mode_string(
                line,
                "identity_resolution",
                "identity_resolution must be a string",
            )? {
                None => {
                    if item_id.is_some() {
                        IdentityResolution::ExplicitManual
                    } else {
                        IdentityResolution::Unresolved
                    }
                }
                Some(value) => {
                    IdentityResolution::from_key(&value).ok_or(CaptureError::InvalidMode {
                        field: "identity_resolution",
                        value,
                    })?
                }
            };

            lines.push(LineCapture {
                line_id: Uuid::new_v5(&document_id, &seq.to_be_bytes()),
                item_id,
                identity_resolution,
                barcode: text_field(line, "barcode", "barcode must be a string")?,
                item_name: text_field(line, "item_name", "item_name must be a string")?,
                group: text_field(line, "group", "group must be a string")?,
                custom_group: text_field(line, "custom_group", "custom_group must be a string")?,
                size: text_field(line, "size", "size must be a string")?,
                hsn: text_field(line, "hsn", "hsn must be a string")?,
                quantity: text_field(line, "qty", "qty must be a string")?,
                vendor_rate: text_field(line, "rate", "rate must be a string")?,
                item_discount_mode: match mode_string(
                    line,
                    "discount_mode",
                    "discount_mode must be a string",
                )? {
                    None => DiscountMode::Percent,
                    Some(value) => {
                        DiscountMode::from_key(&value).ok_or(CaptureError::InvalidMode {
                            field: "discount_mode",
                            value,
                        })?
                    }
                },
                item_discount_value: text_field(
                    line,
                    "discount_value",
                    "discount_value must be a string",
                )?,
                gst_mode: match mode_string(line, "tax_mode", "tax_mode must be a string")? {
                    None => GstMode::SgstCgst,
                    Some(value) => GstMode::from_key(&value).ok_or(CaptureError::InvalidMode {
                        field: "tax_mode",
                        value,
                    })?,
                },
                sgst: text_field(line, "sgst", "sgst must be a string")?,
                cgst: text_field(line, "cgst", "cgst must be a string")?,
                igst: text_field(line, "igst", "igst must be a string")?,
                mrp: text_field(line, "mrp", "mrp must be a string")?,
                selling_price: text_field(line, "selling_price", "selling_price must be a string")?,
                sticker_quantity: text_field(line, "stickers", "stickers must be a string")?,
                seq,
            });
        }
    }

    let capture = PurchaseCapture {
        document_id,
        supplier: supplier_capture,
        supplier_invoice_number: text_field(
            supplier,
            "invoice_number",
            "invoice_number must be a string",
        )?,
        bill_date: text_field(supplier, "bill_date", "bill_date must be a string")?,
        payment_mode,
        lines,
        adjustment,
    };
    capture.validate()?;
    Ok(capture)
}

/// Raw capture plus the unresolved/new-candidate catalog identities discovered
/// while bridging. This is an additive companion to [`capture_from_ui_snapshot`]:
/// existing callers keep receiving a bare [`PurchaseCapture`], while callers that
/// need the advisory identity issues can opt into this result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureBridge {
    pub capture: PurchaseCapture,
    pub identity_issues: Vec<IdentityIssue>,
}

/// Bridge a raw UI snapshot and also report its unresolved/new-candidate
/// identities. Pure and read-only, exactly like [`capture_from_ui_snapshot`].
pub fn capture_bridge_from_ui_snapshot(
    document_id: Uuid,
    snapshot: &Value,
) -> Result<CaptureBridge, CaptureError> {
    let capture = capture_from_ui_snapshot(document_id, snapshot)?;
    let identity_issues = capture.identity_issues();
    Ok(CaptureBridge {
        capture,
        identity_issues,
    })
}

fn text_field(value: &Value, key: &str, label: &'static str) -> Result<String, CaptureError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(CaptureError::MalformedSnapshot(label)),
    }
}

fn mode_string(
    value: &Value,
    key: &str,
    label: &'static str,
) -> Result<Option<String>, CaptureError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(CaptureError::MalformedSnapshot(label)),
    }
}

fn optional_uuid(
    value: &Value,
    key: &str,
    label: &'static str,
) -> Result<Option<Uuid>, CaptureError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(None),
        Some(Value::String(text)) => Uuid::parse_str(text.trim())
            .map(Some)
            .map_err(|_| CaptureError::MalformedSnapshot(label)),
        Some(_) => Err(CaptureError::MalformedSnapshot(label)),
    }
}

// ---------------------------------------------------------------------------
// Nested before/after change derivation
// ---------------------------------------------------------------------------

/// Diff two captures into grouped child changes. `previous == None` describes a
/// create. Line additions and removals are emitted as single `line_added` /
/// `line_removed` changes; retained lines emit per-field changes.
pub fn document_changes(
    previous: Option<&PurchaseCapture>,
    next: &PurchaseCapture,
) -> Vec<DocumentChange> {
    let mut changes = Vec::new();
    let prev = previous;

    push(
        &mut changes,
        ChangeScope::Document,
        None,
        "supplier_invoice_number",
        prev.map(|p| p.supplier_invoice_number.clone()),
        Some(next.supplier_invoice_number.clone()),
    );
    push(
        &mut changes,
        ChangeScope::Document,
        None,
        "bill_date",
        prev.map(|p| p.bill_date.clone()),
        Some(next.bill_date.clone()),
    );
    push(
        &mut changes,
        ChangeScope::Document,
        None,
        "payment_mode",
        prev.map(|p| p.payment_mode.as_key().to_owned()),
        Some(next.payment_mode.as_key().to_owned()),
    );

    push(
        &mut changes,
        ChangeScope::Supplier,
        None,
        "party_id",
        prev.and_then(|p| p.supplier.party_id)
            .map(|id| id.to_string()),
        next.supplier.party_id.map(|id| id.to_string()),
    );
    push(
        &mut changes,
        ChangeScope::Supplier,
        None,
        "name",
        prev.map(|p| p.supplier.name.clone()),
        Some(next.supplier.name.clone()),
    );
    push(
        &mut changes,
        ChangeScope::Supplier,
        None,
        "contact",
        prev.map(|p| p.supplier.contact.clone()),
        Some(next.supplier.contact.clone()),
    );
    push(
        &mut changes,
        ChangeScope::Supplier,
        None,
        "address",
        prev.map(|p| p.supplier.address.clone()),
        Some(next.supplier.address.clone()),
    );
    push(
        &mut changes,
        ChangeScope::Supplier,
        None,
        "gstin",
        prev.map(|p| p.supplier.gstin.clone()),
        Some(next.supplier.gstin.clone()),
    );
    push(
        &mut changes,
        ChangeScope::Supplier,
        None,
        "email",
        prev.map(|p| p.supplier.email.clone()),
        Some(next.supplier.email.clone()),
    );

    push(
        &mut changes,
        ChangeScope::Adjustment,
        None,
        "discount_mode",
        prev.map(|p| p.adjustment.discount_mode.as_key().to_owned()),
        Some(next.adjustment.discount_mode.as_key().to_owned()),
    );
    push(
        &mut changes,
        ChangeScope::Adjustment,
        None,
        "discount_value",
        prev.map(|p| p.adjustment.discount_value.clone()),
        Some(next.adjustment.discount_value.clone()),
    );
    push(
        &mut changes,
        ChangeScope::Adjustment,
        None,
        "freight",
        prev.map(|p| p.adjustment.freight.clone()),
        Some(next.adjustment.freight.clone()),
    );
    push(
        &mut changes,
        ChangeScope::Adjustment,
        None,
        "roundoff",
        prev.map(|p| p.adjustment.roundoff.clone()),
        Some(next.adjustment.roundoff.clone()),
    );

    let next_ids: BTreeSet<Uuid> = next.lines.iter().map(|line| line.line_id).collect();
    for line in &next.lines {
        match prev.and_then(|p| p.lines.iter().find(|old| old.line_id == line.line_id)) {
            None => push(
                &mut changes,
                ChangeScope::Line,
                Some(line.line_id),
                "line_added",
                None,
                Some(line.item_name.clone()),
            ),
            Some(old) => diff_line(&mut changes, old, line),
        }
    }
    if let Some(previous) = prev {
        for old in &previous.lines {
            if !next_ids.contains(&old.line_id) {
                push(
                    &mut changes,
                    ChangeScope::Line,
                    Some(old.line_id),
                    "line_removed",
                    Some(old.item_name.clone()),
                    None,
                );
            }
        }
    }

    changes
}

fn diff_line(changes: &mut Vec<DocumentChange>, old: &LineCapture, new: &LineCapture) {
    let line_id = Some(new.line_id);
    let mut field = |name: &str, before: String, after: String| {
        push(
            changes,
            ChangeScope::Line,
            line_id,
            name,
            Some(before),
            Some(after),
        );
    };
    field(
        "item_id",
        old.item_id.map_or(String::new(), |id| id.to_string()),
        new.item_id.map_or(String::new(), |id| id.to_string()),
    );
    field(
        "identity_resolution",
        old.identity_resolution.as_key().to_owned(),
        new.identity_resolution.as_key().to_owned(),
    );
    field("barcode", old.barcode.clone(), new.barcode.clone());
    field("item_name", old.item_name.clone(), new.item_name.clone());
    field("group", old.group.clone(), new.group.clone());
    field(
        "custom_group",
        old.custom_group.clone(),
        new.custom_group.clone(),
    );
    field("size", old.size.clone(), new.size.clone());
    field("hsn", old.hsn.clone(), new.hsn.clone());
    field("quantity", old.quantity.clone(), new.quantity.clone());
    field(
        "vendor_rate",
        old.vendor_rate.clone(),
        new.vendor_rate.clone(),
    );
    field(
        "item_discount_mode",
        old.item_discount_mode.as_key().to_owned(),
        new.item_discount_mode.as_key().to_owned(),
    );
    field(
        "item_discount_value",
        old.item_discount_value.clone(),
        new.item_discount_value.clone(),
    );
    field(
        "gst_mode",
        old.gst_mode.as_key().to_owned(),
        new.gst_mode.as_key().to_owned(),
    );
    field("sgst", old.sgst.clone(), new.sgst.clone());
    field("cgst", old.cgst.clone(), new.cgst.clone());
    field("igst", old.igst.clone(), new.igst.clone());
    field("mrp", old.mrp.clone(), new.mrp.clone());
    field(
        "selling_price",
        old.selling_price.clone(),
        new.selling_price.clone(),
    );
    field(
        "sticker_quantity",
        old.sticker_quantity.clone(),
        new.sticker_quantity.clone(),
    );
    field("seq", old.seq.to_string(), new.seq.to_string());
}

fn push(
    changes: &mut Vec<DocumentChange>,
    scope: ChangeScope,
    line_id: Option<Uuid>,
    field: &str,
    before: Option<String>,
    after: Option<String>,
) {
    if before != after {
        changes.push(DocumentChange {
            scope,
            line_id,
            field: field.to_owned(),
            before,
            after,
        });
    }
}

/// Parse a canonical decimal string. Exposed for storage snapshots so tests and
/// readers can verify exact round-tripping without float conversion.
pub fn parse_canonical(value: &str) -> Result<Decimal, rust_decimal::Error> {
    Decimal::from_str(value)
}
