//! Typed sale-document domain boundary.
//!
//! Mirrors [`crate::purchase_document`] wherever mechanics are shared and
//! diverges only where the business flow differs: a sale line's rate is the
//! final GST-inclusive selling price, sale bills never compute GST, and MRP is
//! display/reference text that never enters totals.
//!
//! This module is pure: it depends on the shared pricing engine, exact
//! decimals, UUIDs and serialization, never on SQLite or UI entities.
//! Persistence lives in [`crate::storage`] and consumes these types in one
//! direction only.
//!
//! Two ideas are kept deliberately separate, exactly as on purchases:
//!
//! * The **raw capture** stores every entered character, including blank,
//!   zero and partially typed numeric text. It never carries trusted totals.
//! * The **frozen calculation snapshot** is derived once by the shared pricing
//!   engine fed zero-GST line amounts, then stored as canonical decimal
//!   strings. Reopening a document reads the stored snapshot; it is not
//!   recomputed with a future calculator.
//!
//! No rounding or discount math is implemented here: line amounts and bill
//! adjustments come from [`crate::pricing`], with the sale feed passing a
//! literal zero GST rate. A draft save never creates or updates an item or
//! party master; a party link is claimed only through an explicit
//! [`IdentityResolution`] method, never inferred from a duplicate name.

use std::collections::BTreeSet;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::pricing::{self, BillAdjustmentInput, GstInput, PriceError};

// Sale mechanics shared with purchases are reused, not duplicated: the
// discount/payment modes, catalog-identity resolution, bill-adjustment
// capture, structural error taxonomy and completeness issue shapes are the
// purchase definitions under sale-facing names.
pub use crate::purchase_document::CaptureError as SaleCaptureError;
pub use crate::purchase_document::parse_canonical;
pub use crate::purchase_document::{
    BillAdjustmentCapture, CompletenessIssue, DiscountMode, IdentityIssue, IdentityIssueKind,
    IdentityResolution, IssueScope, PaymentMode,
};

/// Calculation-policy marker stored alongside a frozen sale snapshot. Kept
/// separate from the purchase marker so the two seams can evolve
/// independently; readers must trust the stored numbers, not a new policy.
pub const SALE_CALCULATION_POLICY_VERSION: i32 = 1;

// ---------------------------------------------------------------------------
// Capture types (raw entered input)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomerCapture {
    /// Nullable link to an existing party master. A walk-in sale records no
    /// party; typed customer text stays text and is never auto-merged.
    pub party_id: Option<Uuid>,
    pub name: String,
    pub contact: String,
    pub address: String,
    pub gstin: String,
    pub email: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaleLineCapture {
    /// Stable per-document line identity.
    pub line_id: Uuid,
    /// Nullable link to an existing item master.
    pub item_id: Option<Uuid>,
    pub identity_resolution: IdentityResolution,
    pub barcode: String,
    pub item_name: String,
    pub group: String,
    pub quantity: String,
    /// GST-inclusive selling price; the only rate a sale line has.
    pub selling_price: String,
    pub item_discount_mode: DiscountMode,
    pub item_discount_value: String,
    /// Display/reference only. Never enters sale totals.
    pub mrp: String,
    /// Stable insertion order within the document. Distinct from the line UUID.
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaleCapture {
    pub document_id: Uuid,
    pub customer: CustomerCapture,
    pub sale_number: String,
    pub bill_date: String,
    pub payment_mode: PaymentMode,
    pub lines: Vec<SaleLineCapture>,
    pub adjustment: BillAdjustmentCapture,
}

impl SaleCapture {
    /// Structural identity/order validation, independent of price completeness.
    /// Same rules and error taxonomy as the purchase capture.
    pub fn validate(&self) -> Result<(), SaleCaptureError> {
        if self.document_id.is_nil() {
            return Err(SaleCaptureError::NilDocumentId);
        }
        let mut seen_ids = BTreeSet::new();
        let mut seen_seq = BTreeSet::new();
        for line in &self.lines {
            if line.line_id.is_nil() {
                return Err(SaleCaptureError::NilLineId { seq: line.seq });
            }
            if !seen_ids.insert(line.line_id) {
                return Err(SaleCaptureError::DuplicateLineId {
                    line_id: line.line_id,
                });
            }
            if line.seq == 0 {
                return Err(SaleCaptureError::ZeroLineSequence { index: 0 });
            }
            if !seen_seq.insert(line.seq) {
                return Err(SaleCaptureError::DuplicateLineSequence { seq: line.seq });
            }
            if let Some(item_id) = line.item_id {
                if item_id.is_nil() {
                    return Err(SaleCaptureError::NilItemId {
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
                return Err(SaleCaptureError::InconsistentIdentity {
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
    /// user, not a created master record. Informational, never blocking.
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
pub struct SaleLineCalculation {
    pub line_id: Uuid,
    pub unit_after_discount: String,
    /// Always `"0"`: sale lines never compute GST.
    pub unit_gst: String,
    pub unit_including_gst: String,
    pub quantity: String,
    pub taxable_total: String,
    /// Always `"0"`: sale lines never compute GST.
    pub gst_total: String,
    pub total: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaleBillCalculation {
    pub items_total: String,
    /// Always `"0"`: sale bills never add tax on top of the line totals.
    pub item_gst: String,
    pub bill_discount: String,
    pub freight: String,
    pub roundoff: String,
    pub precision_adjustment: String,
    pub payable: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaleCalculationSnapshot {
    pub policy_version: i32,
    pub lines: Vec<SaleLineCalculation>,
    pub bill: SaleBillCalculation,
}

/// Canonical decimal text: normalized (no trailing zeros) and exactly
/// round-trippable. `Decimal::ZERO` renders as `"0"`.
fn canonical(value: Decimal) -> String {
    value.normalize().to_string()
}

/// Price every line and the bill through the shared engine.
///
/// Each line feeds the engine a zero GST rate so the selling price is treated
/// as the final GST-inclusive unit price; bill discount, freight and round-off
/// come from the shared [`pricing::bill_amounts`] unchanged. Returns a
/// complete snapshot, or the named issues that prevented one. An empty line
/// list is incomplete rather than a zero-value bill. Callers can never supply
/// trusted totals, and MRP never reaches the calculator.
pub fn compute_calculation(
    capture: &SaleCapture,
) -> Result<SaleCalculationSnapshot, Vec<CompletenessIssue>> {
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
        match pricing::line_amounts(&pricing::LineInput {
            vendor_rate: &line.selling_price,
            quantity: &line.quantity,
            discount_kind: line.item_discount_mode.pricing_kind(),
            discount: &line.item_discount_value,
            gst: GstInput::Integrated("0"),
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
                field: sale_field(error.field).to_owned(),
                message: error.message.to_owned(),
            }]);
        }
    };

    let lines = line_amounts
        .into_iter()
        .map(|(line_id, amounts)| SaleLineCalculation {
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

    Ok(SaleCalculationSnapshot {
        policy_version: SALE_CALCULATION_POLICY_VERSION,
        lines,
        bill: SaleBillCalculation {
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

/// The shared engine names its rate field for purchases; surface it with the
/// sale vocabulary. Every other named error (Quantity, Item discount, Bill
/// discount, Freight, Round-off, Bill payable) already reads correctly for
/// sales, and GST errors are unreachable because the sale feed always passes a
/// literal zero rate.
fn sale_field(field: &'static str) -> &'static str {
    if field == "Purchase Rate" {
        "Selling Price"
    } else {
        field
    }
}

fn line_issue(line: &SaleLineCapture, error: &PriceError) -> CompletenessIssue {
    CompletenessIssue {
        scope: IssueScope::Line {
            line_id: line.line_id,
            seq: line.seq,
        },
        field: sale_field(error.field).to_owned(),
        message: error.message.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Raw JSON -> capture fixture bridge (pure, read-only)
// ---------------------------------------------------------------------------

/// Convert an already supplied raw UI snapshot into typed capture input.
///
/// This opens no file, reads no live preview database and performs no writes.
/// It never trusts a totals field: the snapshot only contributes entered text.
/// The JSON shape mirrors the purchase bridge:
///
/// ```json
/// {
///   "customer": {
///     "party_id": "<optional uuid>", "customer_name": "", "contact": "",
///     "address": "", "gstin": "", "email": "",
///     "sale_number": "", "bill_date": "", "payment_mode": "cash"
///   },
///   "bill": { "discount_mode": "percent", "discount_value": "",
///             "freight": "", "roundoff": "" },
///   "lines": [{ "seq": 1, "item_id": null, "identity_resolution": null,
///               "barcode": "", "item_name": "", "group": "", "qty": "",
///               "rate": "", "discount_mode": "percent",
///               "discount_value": "", "mrp": "" }]
/// }
/// ```
///
/// `rate` is the GST-inclusive selling price. `document_id` is
/// caller-provided and stable. Every added row must carry a unique positive
/// `seq` that fits `u64`; the line UUID is derived deterministically as
/// UUIDv5 with the document UUID as namespace and the sequence's eight
/// big-endian bytes as the name — the identical rule the purchase bridge uses.
/// Re-capturing the same document/sequence keeps the same line UUID. Missing,
/// zero, duplicate or otherwise invalid sequences are rejected rather than
/// assigned new ids.
pub fn capture_from_ui_snapshot(
    document_id: Uuid,
    snapshot: &Value,
) -> Result<SaleCapture, SaleCaptureError> {
    if document_id.is_nil() {
        return Err(SaleCaptureError::NilDocumentId);
    }

    let customer = snapshot.get("customer").unwrap_or(&Value::Null);
    let bill = snapshot.get("bill").unwrap_or(&Value::Null);

    let customer_capture = CustomerCapture {
        party_id: optional_uuid(customer, "party_id", "party_id must be a UUID")?,
        name: text_field(customer, "customer_name", "customer_name must be a string")?,
        contact: text_field(customer, "contact", "contact must be a string")?,
        address: text_field(customer, "address", "address must be a string")?,
        gstin: text_field(customer, "gstin", "gstin must be a string")?,
        email: text_field(customer, "email", "email must be a string")?,
    };

    let payment_mode = match mode_string(customer, "payment_mode", "payment_mode must be a string")?
    {
        None => PaymentMode::Cash,
        Some(value) => PaymentMode::from_key(&value).ok_or(SaleCaptureError::InvalidMode {
            field: "payment_mode",
            value,
        })?,
    };

    let adjustment = BillAdjustmentCapture {
        discount_mode: match mode_string(bill, "discount_mode", "discount_mode must be a string")? {
            None => DiscountMode::Percent,
            Some(value) => DiscountMode::from_key(&value).ok_or(SaleCaptureError::InvalidMode {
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
            .ok_or(SaleCaptureError::MalformedSnapshot(
                "lines must be an array",
            ))?;
        let mut seen_sequences = BTreeSet::new();
        for (index, line) in array.iter().enumerate() {
            let seq = match line.get("seq") {
                None | Some(Value::Null) => {
                    return Err(SaleCaptureError::MissingLineSequence { index });
                }
                Some(value) => value
                    .as_u64()
                    .ok_or(SaleCaptureError::InvalidLineSequence { index })?,
            };
            if seq == 0 {
                return Err(SaleCaptureError::ZeroLineSequence { index });
            }
            if !seen_sequences.insert(seq) {
                return Err(SaleCaptureError::DuplicateLineSequence { seq });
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
                    IdentityResolution::from_key(&value).ok_or(SaleCaptureError::InvalidMode {
                        field: "identity_resolution",
                        value,
                    })?
                }
            };

            lines.push(SaleLineCapture {
                line_id: Uuid::new_v5(&document_id, &seq.to_be_bytes()),
                item_id,
                identity_resolution,
                barcode: text_field(line, "barcode", "barcode must be a string")?,
                item_name: text_field(line, "item_name", "item_name must be a string")?,
                group: text_field(line, "group", "group must be a string")?,
                quantity: text_field(line, "qty", "qty must be a string")?,
                selling_price: text_field(line, "rate", "rate must be a string")?,
                item_discount_mode: match mode_string(
                    line,
                    "discount_mode",
                    "discount_mode must be a string",
                )? {
                    None => DiscountMode::Percent,
                    Some(value) => {
                        DiscountMode::from_key(&value).ok_or(SaleCaptureError::InvalidMode {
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
                mrp: text_field(line, "mrp", "mrp must be a string")?,
                seq,
            });
        }
    }

    let capture = SaleCapture {
        document_id,
        customer: customer_capture,
        sale_number: text_field(customer, "sale_number", "sale_number must be a string")?,
        bill_date: text_field(customer, "bill_date", "bill_date must be a string")?,
        payment_mode,
        lines,
        adjustment,
    };
    capture.validate()?;
    Ok(capture)
}

/// Raw capture plus the unresolved/new-candidate catalog identities discovered
/// while bridging. Additive companion to [`capture_from_ui_snapshot`], exactly
/// like the purchase bridge pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaleCaptureBridge {
    pub capture: SaleCapture,
    pub identity_issues: Vec<IdentityIssue>,
}

/// Bridge a raw UI snapshot and also report its unresolved/new-candidate
/// identities. Pure and read-only, exactly like [`capture_from_ui_snapshot`].
pub fn capture_bridge_from_ui_snapshot(
    document_id: Uuid,
    snapshot: &Value,
) -> Result<SaleCaptureBridge, SaleCaptureError> {
    let capture = capture_from_ui_snapshot(document_id, snapshot)?;
    let identity_issues = capture.identity_issues();
    Ok(SaleCaptureBridge {
        capture,
        identity_issues,
    })
}

fn text_field(value: &Value, key: &str, label: &'static str) -> Result<String, SaleCaptureError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(SaleCaptureError::MalformedSnapshot(label)),
    }
}

fn mode_string(
    value: &Value,
    key: &str,
    label: &'static str,
) -> Result<Option<String>, SaleCaptureError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(SaleCaptureError::MalformedSnapshot(label)),
    }
}

fn optional_uuid(
    value: &Value,
    key: &str,
    label: &'static str,
) -> Result<Option<Uuid>, SaleCaptureError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(None),
        Some(Value::String(text)) => Uuid::parse_str(text.trim())
            .map(Some)
            .map_err(|_| SaleCaptureError::MalformedSnapshot(label)),
        Some(_) => Err(SaleCaptureError::MalformedSnapshot(label)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::currency;

    fn customer() -> CustomerCapture {
        CustomerCapture {
            party_id: None,
            name: "Walk-in".to_owned(),
            contact: String::new(),
            address: String::new(),
            gstin: String::new(),
            email: String::new(),
        }
    }

    fn line(seq: u64, rate: &str, qty: &str) -> SaleLineCapture {
        SaleLineCapture {
            line_id: Uuid::new_v4(),
            item_id: None,
            identity_resolution: IdentityResolution::Unresolved,
            barcode: String::new(),
            item_name: format!("Item {seq}"),
            group: String::new(),
            quantity: qty.to_owned(),
            selling_price: rate.to_owned(),
            item_discount_mode: DiscountMode::Percent,
            item_discount_value: "0".to_owned(),
            mrp: String::new(),
            seq,
        }
    }

    fn capture(lines: Vec<SaleLineCapture>, adjustment: BillAdjustmentCapture) -> SaleCapture {
        let document_id = Uuid::new_v4();
        let mut capture = SaleCapture {
            document_id,
            customer: customer(),
            sale_number: "S-1".to_owned(),
            bill_date: "10/12/2026".to_owned(),
            payment_mode: PaymentMode::Cash,
            lines,
            adjustment,
        };
        // Derive line ids with the same UUIDv5 rule the bridge uses, so
        // whole-snapshot comparisons in these tests are exact.
        for line in &mut capture.lines {
            line.line_id = Uuid::new_v5(&document_id, &line.seq.to_be_bytes());
        }
        capture
    }

    fn adjustment(
        discount_mode: DiscountMode,
        discount_value: &str,
        freight: &str,
        roundoff: &str,
    ) -> BillAdjustmentCapture {
        BillAdjustmentCapture {
            discount_mode,
            discount_value: discount_value.to_owned(),
            freight: freight.to_owned(),
            roundoff: roundoff.to_owned(),
        }
    }

    /// Exact bill reconciliation and the zero-GST guarantees, checked on every
    /// priced snapshot in this module.
    fn assert_zero_gst_and_invariant(snapshot: &SaleCalculationSnapshot) {
        assert_eq!(snapshot.policy_version, SALE_CALCULATION_POLICY_VERSION);
        assert_eq!(snapshot.bill.item_gst, "0");
        for line in &snapshot.lines {
            assert_eq!(line.unit_gst, "0");
            assert_eq!(line.gst_total, "0");
            assert_eq!(line.unit_including_gst, line.unit_after_discount);
        }
        let items = parse_canonical(&snapshot.bill.items_total).unwrap();
        let discount = parse_canonical(&snapshot.bill.bill_discount).unwrap();
        let freight = parse_canonical(&snapshot.bill.freight).unwrap();
        let roundoff = parse_canonical(&snapshot.bill.roundoff).unwrap();
        let precision = parse_canonical(&snapshot.bill.precision_adjustment).unwrap();
        let payable = parse_canonical(&snapshot.bill.payable).unwrap();
        assert_eq!(
            payable,
            items - discount + freight + roundoff + precision,
            "payable must reconcile exactly"
        );
    }

    #[test]
    fn quantity_times_selling_price_is_the_line_total() {
        let capture = capture(
            vec![line(1, "100", "3")],
            adjustment(DiscountMode::Percent, "0", "0", ""),
        );
        let snapshot = compute_calculation(&capture).unwrap();
        assert_zero_gst_and_invariant(&snapshot);

        let only = &snapshot.lines[0];
        assert_eq!(only.quantity, "3");
        assert_eq!(only.unit_after_discount, "100");
        assert_eq!(only.taxable_total, "300");
        assert_eq!(only.total, "300");
        assert_eq!(snapshot.bill.items_total, "300");
        assert_eq!(snapshot.bill.payable, "300");
        assert_eq!(snapshot.bill.roundoff, "0");
        assert_eq!(
            currency(parse_canonical(&snapshot.bill.payable).unwrap()),
            "₹300.00"
        );
    }

    #[test]
    fn item_discount_percent_and_rupees_agree_per_unit() {
        let mut percent = capture(
            vec![line(1, "200", "5")],
            adjustment(DiscountMode::Percent, "0", "0", ""),
        );
        percent.lines[0].item_discount_value = "25".to_owned();
        let mut rupees = percent.clone();
        rupees.lines[0].item_discount_mode = DiscountMode::Rupees;
        rupees.lines[0].item_discount_value = "50".to_owned();

        let percent = compute_calculation(&percent).unwrap();
        let rupees = compute_calculation(&rupees).unwrap();
        assert_zero_gst_and_invariant(&percent);
        assert_eq!(percent, rupees);
        assert_eq!(percent.lines[0].unit_after_discount, "150");
        assert_eq!(percent.lines[0].total, "750");
        assert_eq!(percent.bill.payable, "750");
    }

    #[test]
    fn bill_discount_percent_and_flat_rupees_apply_once() {
        let base = vec![line(1, "100", "8")];
        let percent = compute_calculation(&capture(
            base.clone(),
            adjustment(DiscountMode::Percent, "10", "0", ""),
        ))
        .unwrap();
        let flat = compute_calculation(&capture(
            base,
            adjustment(DiscountMode::Rupees, "80", "0", ""),
        ))
        .unwrap();
        assert_zero_gst_and_invariant(&percent);
        assert_eq!(percent.bill.bill_discount, "80");
        assert_eq!(percent.bill.payable, "720");
        assert_eq!(flat.bill.bill_discount, "80");
        assert_eq!(flat.bill.payable, "720");

        // A bill discount cannot exceed the subtotal.
        let over = capture(
            vec![line(1, "100", "8")],
            adjustment(DiscountMode::Rupees, "800.01", "0", ""),
        );
        let issues = compute_calculation(&over).unwrap_err();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].scope, IssueScope::Bill);
        assert_eq!(issues[0].field, "Bill discount");
    }

    #[test]
    fn freight_sign_moves_the_payable_both_ways() {
        let plus = compute_calculation(&capture(
            vec![line(1, "100", "1")],
            adjustment(DiscountMode::Percent, "0", "40", ""),
        ))
        .unwrap();
        assert_eq!(plus.bill.freight, "40");
        assert_eq!(plus.bill.payable, "140");

        let minus = compute_calculation(&capture(
            vec![line(1, "100", "1")],
            adjustment(DiscountMode::Percent, "0", "-40", ""),
        ))
        .unwrap();
        assert_eq!(minus.bill.freight, "-40");
        assert_eq!(minus.bill.payable, "60");
        assert_zero_gst_and_invariant(&minus);

        // A negative payable is never produced; it is a named bill issue.
        let under = capture(
            vec![line(1, "100", "1")],
            adjustment(DiscountMode::Percent, "0", "-200", ""),
        );
        let issues = compute_calculation(&under).unwrap_err();
        assert_eq!(issues[0].field, "Bill payable");
    }

    #[test]
    fn auto_roundoff_targets_whole_rupees_from_the_unrounded_base() {
        // 100.495 straight to the whole rupee is 100; rounding the paise first
        // would wrongly carry 100.495 -> 100.50 -> 101.
        let base = capture(
            vec![line(1, "100.495", "1")],
            adjustment(DiscountMode::Percent, "0", "0", ""),
        );
        let snapshot = compute_calculation(&base).unwrap();
        assert_zero_gst_and_invariant(&snapshot);
        assert_eq!(snapshot.bill.items_total, "100.495");
        assert_eq!(snapshot.bill.payable, "100");
        assert_eq!(snapshot.bill.roundoff, "-0.495");
        assert_eq!(snapshot.bill.precision_adjustment, "0");
    }

    #[test]
    fn exact_whole_rupee_midpoint_cases_round_away_from_zero() {
        // Owner-confirmed convention shared with purchases: ₹10.50 -> ₹11.00,
        // ₹10.49 -> ₹10.00 (auto whole-rupee round-off only at the bill).
        for (rate, expected_payable, expected_roundoff) in
            [("10.50", "11", "0.5"), ("10.49", "10", "-0.49")]
        {
            let bill = capture(
                vec![line(1, rate, "1")],
                adjustment(DiscountMode::Percent, "0", "0", ""),
            );
            let snapshot = compute_calculation(&bill).unwrap();
            assert_zero_gst_and_invariant(&snapshot);
            assert_eq!(snapshot.bill.payable, expected_payable, "rate {rate}");
            assert_eq!(snapshot.bill.roundoff, expected_roundoff);
            assert_eq!(
                currency(parse_canonical(&snapshot.bill.payable).unwrap()),
                format!("₹{expected_payable}.00")
            );
        }
    }

    #[test]
    fn manual_roundoff_is_exact_and_exposes_the_sub_paise_residual() {
        // 10.135 with a manual `0`: the user's exact value is preserved (not
        // replaced by the automatic one) and the 0.005 residual is reported,
        // never hidden.
        let bill = capture(
            vec![line(1, "10.135", "1")],
            adjustment(DiscountMode::Percent, "0", "0", "0"),
        );
        let snapshot = compute_calculation(&bill).unwrap();
        assert_zero_gst_and_invariant(&snapshot);
        assert_eq!(snapshot.bill.roundoff, "0");
        assert_eq!(snapshot.bill.payable, "10.14");
        assert_eq!(snapshot.bill.precision_adjustment, "0.005");
    }

    #[test]
    fn blank_and_explicit_zero_roundoff_stay_distinct() {
        let auto = capture(
            vec![line(1, "10.135", "1")],
            adjustment(DiscountMode::Percent, "0", "0", ""),
        );
        let manual = capture(
            vec![line(1, "10.135", "1")],
            adjustment(DiscountMode::Percent, "0", "0", "0"),
        );
        let auto = compute_calculation(&auto).unwrap();
        let manual = compute_calculation(&manual).unwrap();
        // Automatic: whole rupee straight from the unrounded base.
        assert_eq!(auto.bill.payable, "10");
        assert_eq!(auto.bill.roundoff, "-0.135");
        assert_eq!(auto.bill.precision_adjustment, "0");
        // Manual zero: payable rounded to paise, residual reported.
        assert_eq!(manual.bill.payable, "10.14");
        assert_eq!(manual.bill.roundoff, "0");
        assert_eq!(manual.bill.precision_adjustment, "0.005");
    }

    #[test]
    fn mrp_never_enters_totals() {
        let mut with_mrp = capture(
            vec![line(1, "100", "3")],
            adjustment(DiscountMode::Percent, "0", "0", ""),
        );
        with_mrp.lines[0].mrp = "999.99".to_owned();
        let without_mrp = with_mrp.clone();
        with_mrp.lines[0].mrp = String::new();
        assert_eq!(
            compute_calculation(&with_mrp).unwrap(),
            compute_calculation(&without_mrp).unwrap(),
            "MRP is display/reference only and must not affect totals"
        );
    }

    #[test]
    fn empty_lines_are_incomplete_rather_than_a_zero_bill() {
        let empty = capture(Vec::new(), adjustment(DiscountMode::Percent, "0", "0", ""));
        let issues = compute_calculation(&empty).unwrap_err();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].scope, IssueScope::Bill);
        assert_eq!(issues[0].field, "lines");
    }

    #[test]
    fn invalid_line_text_reports_named_line_issues() {
        // A zero rate is a legal free item; blank and malformed rates are the
        // named issues, surfaced under the sale vocabulary rather than the
        // engine's purchase wording.
        let blank = line(1, "", "2");
        let bad = capture(
            vec![blank, line(2, "abc", "1")],
            adjustment(DiscountMode::Percent, "0", "0", ""),
        );
        let issues = compute_calculation(&bad).unwrap_err();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].field, "Selling Price");
        assert_eq!(issues[1].field, "Selling Price");
        assert!(matches!(issues[0].scope, IssueScope::Line { seq: 1, .. }));

        let zero_qty = capture(
            vec![line(1, "100", "0")],
            adjustment(DiscountMode::Percent, "0", "0", ""),
        );
        let issues = compute_calculation(&zero_qty).unwrap_err();
        assert_eq!(issues[0].field, "Quantity");
    }

    #[test]
    fn validate_rejects_broken_identity_structure() {
        let document_id = Uuid::new_v4();
        let mut capture = capture(
            vec![line(1, "100", "1"), line(2, "100", "1")],
            adjustment(DiscountMode::Percent, "0", "0", ""),
        );
        capture.document_id = document_id;
        assert_eq!(capture.validate(), Ok(()));

        capture.document_id = Uuid::nil();
        assert_eq!(capture.validate(), Err(SaleCaptureError::NilDocumentId));
        capture.document_id = document_id;

        let duplicate_id = capture.lines[0].line_id;
        capture.lines[1].line_id = duplicate_id;
        assert_eq!(
            capture.validate(),
            Err(SaleCaptureError::DuplicateLineId {
                line_id: duplicate_id
            })
        );
        capture.lines[1].line_id = Uuid::new_v4();

        capture.lines[1].seq = 1;
        assert_eq!(
            capture.validate(),
            Err(SaleCaptureError::DuplicateLineSequence { seq: 1 })
        );
        capture.lines[1].seq = 2;

        capture.lines[0].seq = 0;
        assert_eq!(
            capture.validate(),
            Err(SaleCaptureError::ZeroLineSequence { index: 0 })
        );
        capture.lines[0].seq = 1;

        let item_id = Uuid::new_v4();
        capture.lines[0].item_id = Some(item_id);
        assert_eq!(
            capture.validate(),
            Err(SaleCaptureError::InconsistentIdentity {
                line_id: capture.lines[0].line_id,
                resolution: IdentityResolution::Unresolved,
                has_item: true,
            })
        );
        capture.lines[0].identity_resolution = IdentityResolution::ExplicitManual;
        assert_eq!(capture.validate(), Ok(()));
        capture.lines[0].item_id = Some(Uuid::nil());
        assert_eq!(
            capture.validate(),
            Err(SaleCaptureError::NilItemId {
                line_id: capture.lines[0].line_id,
            })
        );
    }

    #[test]
    fn identity_issues_report_unresolved_and_new_candidates() {
        let mut capture = capture(
            vec![line(1, "100", "1"), line(2, "100", "1")],
            adjustment(DiscountMode::Percent, "0", "0", ""),
        );
        capture.lines[0].identity_resolution = IdentityResolution::NewCatalogCandidate;
        capture.lines[1].identity_resolution = IdentityResolution::ExactBarcode;
        capture.lines[1].item_id = Some(Uuid::new_v4());

        let issues = capture.identity_issues();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].seq, 1);
        assert_eq!(issues[0].kind, IdentityIssueKind::NewCandidate);
    }

    #[test]
    fn bridge_derives_stable_line_ids_from_document_uuid_and_sequence() {
        let document_id = Uuid::new_v4();
        let snapshot = serde_json::json!({
            "customer": {
                "customer_name": "Walk-in",
                "sale_number": "S-9",
                "bill_date": "10/12/2026",
                "payment_mode": "credit"
            },
            "bill": {
                "discount_mode": "percent",
                "discount_value": "0",
                "freight": "0",
                "roundoff": ""
            },
            "lines": [
                { "seq": 1, "item_name": "Book", "qty": "2", "rate": "150.50",
                  "mrp": "180", "discount_mode": "percent", "discount_value": "0" },
                { "seq": 2, "item_name": "Pen", "qty": "1", "rate": "20" }
            ]
        });

        let first = capture_from_ui_snapshot(document_id, &snapshot).unwrap();
        let second = capture_from_ui_snapshot(document_id, &snapshot).unwrap();
        // Re-capturing the same document/sequence keeps the same line UUID.
        assert_eq!(first, second);
        for (index, expected_seq) in [1u64, 2].into_iter().enumerate() {
            assert_eq!(
                first.lines[index].line_id,
                Uuid::new_v5(&document_id, &expected_seq.to_be_bytes())
            );
        }
        // A different sequence derives a different id; a different document
        // namespace derives a different id for the same sequence.
        let other_document = capture_from_ui_snapshot(Uuid::new_v4(), &snapshot).unwrap();
        assert_ne!(other_document.lines[0].line_id, first.lines[0].line_id);

        assert_eq!(first.sale_number, "S-9");
        assert_eq!(first.bill_date, "10/12/2026");
        assert_eq!(first.payment_mode, PaymentMode::Credit);
        assert_eq!(first.customer.name, "Walk-in");
        assert!(first.customer.party_id.is_none());
        assert_eq!(first.lines[0].selling_price, "150.50");
        assert_eq!(first.lines[0].quantity, "2");
        assert_eq!(first.lines[0].mrp, "180");
        assert_eq!(
            first.lines[0].identity_resolution,
            IdentityResolution::Unresolved
        );
        // Defaults: missing mode keys fall back like the purchase bridge.
        assert_eq!(first.adjustment.discount_mode, DiscountMode::Percent);
        assert_eq!(first.lines[1].item_discount_mode, DiscountMode::Percent);
        assert_eq!(first.lines[1].mrp, "");
        assert_eq!(first.validate(), Ok(()));
    }

    #[test]
    fn bridge_rejects_broken_sequences_and_modes_without_minting_ids() {
        let document_id = Uuid::new_v4();
        let line = |seq: u64| serde_json::json!({ "seq": seq, "item_name": "Book", "qty": "1", "rate": "10" });

        let missing = serde_json::json!({ "lines": [{ "item_name": "Book" }] });
        assert_eq!(
            capture_from_ui_snapshot(document_id, &missing),
            Err(SaleCaptureError::MissingLineSequence { index: 0 })
        );

        let zero = serde_json::json!({ "lines": [line(0)] });
        assert_eq!(
            capture_from_ui_snapshot(document_id, &zero),
            Err(SaleCaptureError::ZeroLineSequence { index: 0 })
        );

        let duplicate = serde_json::json!({ "lines": [line(1), line(1)] });
        assert_eq!(
            capture_from_ui_snapshot(document_id, &duplicate),
            Err(SaleCaptureError::DuplicateLineSequence { seq: 1 })
        );

        let invalid = serde_json::json!({
            "lines": [{ "seq": "x", "item_name": "Book", "qty": "1", "rate": "10" }]
        });
        assert_eq!(
            capture_from_ui_snapshot(document_id, &invalid),
            Err(SaleCaptureError::InvalidLineSequence { index: 0 })
        );

        let bad_mode = serde_json::json!({
            "customer": { "payment_mode": "upi" },
            "lines": [line(1)]
        });
        assert_eq!(
            capture_from_ui_snapshot(document_id, &bad_mode),
            Err(SaleCaptureError::InvalidMode {
                field: "payment_mode",
                value: "upi".to_owned(),
            })
        );

        let bad_lines = serde_json::json!({ "lines": "not-an-array" });
        assert_eq!(
            capture_from_ui_snapshot(document_id, &bad_lines),
            Err(SaleCaptureError::MalformedSnapshot(
                "lines must be an array"
            ))
        );

        assert_eq!(
            capture_from_ui_snapshot(Uuid::nil(), &serde_json::json!({})),
            Err(SaleCaptureError::NilDocumentId)
        );
    }

    #[test]
    fn bridge_reports_identity_issues_and_defaults_payment_to_cash() {
        let document_id = Uuid::new_v4();
        let snapshot = serde_json::json!({
            "lines": [{ "seq": 1, "item_name": "Book", "qty": "1", "rate": "10" }]
        });
        let bridge = capture_bridge_from_ui_snapshot(document_id, &snapshot).unwrap();
        assert_eq!(bridge.capture.payment_mode, PaymentMode::Cash);
        assert_eq!(bridge.identity_issues.len(), 1);
        assert_eq!(
            bridge.identity_issues[0].kind,
            IdentityIssueKind::Unresolved
        );
    }

    #[test]
    fn snapshot_decimal_strings_round_trip_exactly() {
        let bill = capture(
            vec![line(1, "0.135", "3")],
            adjustment(DiscountMode::Rupees, "0.01", "-0.005", ""),
        );
        let snapshot = compute_calculation(&bill).unwrap();
        assert_zero_gst_and_invariant(&snapshot);
        // Canonical text: normalized, no trailing zeros, exactly parseable.
        assert_eq!(snapshot.lines[0].total, "0.405");
        assert_eq!(snapshot.bill.items_total, "0.405");
        assert_eq!(snapshot.bill.bill_discount, "0.01");
        assert_eq!(snapshot.bill.freight, "-0.005");
        for line in &snapshot.lines {
            for (field, text) in [
                ("unit_after_discount", &line.unit_after_discount),
                ("unit_gst", &line.unit_gst),
                ("unit_including_gst", &line.unit_including_gst),
                ("quantity", &line.quantity),
                ("taxable_total", &line.taxable_total),
                ("gst_total", &line.gst_total),
                ("total", &line.total),
            ] {
                let parsed = parse_canonical(text)
                    .unwrap_or_else(|error| panic!("{field} round trip: {error}"));
                assert_eq!(parsed.normalize().to_string(), *text, "{field}");
            }
        }
    }
}
