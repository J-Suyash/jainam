//! Purchase arithmetic only, independent of stock valuation and accounting.
//!
//! Item discount precedes GST. Bill adjustments never rewrite item amounts.
//! Intermediate calculations keep decimal precision; rounding happens at the
//! bill boundary. This is not a GST classification or input-credit policy.

use std::fmt;

use rust_decimal::{Decimal, RoundingStrategy};

#[derive(Clone, Copy, Debug)]
pub enum DiscountKind {
    Percent,
    RupeesPerUnit,
}

#[derive(Clone, Copy, Debug)]
pub enum GstInput<'a> {
    Split { sgst: &'a str, cgst: &'a str },
    Integrated(&'a str),
}

pub struct LineInput<'a> {
    pub vendor_rate: &'a str,
    pub quantity: &'a str,
    pub discount_kind: DiscountKind,
    pub discount: &'a str,
    pub gst: GstInput<'a>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LineAmounts {
    pub unit_after_discount: Decimal,
    pub unit_gst: Decimal,
    pub unit_including_gst: Decimal,
    pub quantity: Decimal,
    pub taxable_total: Decimal,
    pub gst_total: Decimal,
    pub total: Decimal,
}

pub struct BillAdjustmentInput<'a> {
    /// Bill-level discount kind. [`DiscountKind::RupeesPerUnit`] is reused from
    /// item discounts, but at bill level it means a **flat rupee amount**
    /// subtracted once from the bill subtotal (a bill discount), not a rate per
    /// unit. [`DiscountKind::Percent`] is the percentage of the bill subtotal.
    pub discount_kind: DiscountKind,
    pub discount: &'a str,
    pub freight: &'a str,
    /// Blank means automatic whole-rupee adjustment. A value, including zero,
    /// is a manual signed adjustment, kept exactly as entered (at most two
    /// decimal places) and taking priority over automatic rounding. Any residual
    /// between the rounded payable and this exact value is reported in
    /// [`BillAmounts::precision_adjustment`] rather than hidden.
    pub roundoff: &'a str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BillAmounts {
    pub items_total: Decimal,
    pub item_gst: Decimal,
    pub bill_discount: Decimal,
    pub freight: Decimal,
    /// Automatic whole-rupee adjustment (`payable - unrounded base`), or the
    /// user's exact manual adjustment when one was entered.
    pub roundoff: Decimal,
    /// Exact residual needed to reconcile the rounded payable with the entered
    /// amounts. Always [`Decimal::ZERO`] for automatic rounding; for a manual
    /// round-off it absorbs sub-paise disagreement between the exact manual
    /// value and the two-decimal payable. The invariant
    /// `payable = items_total - bill_discount + freight + roundoff + precision_adjustment`
    /// always holds exactly.
    pub precision_adjustment: Decimal,
    pub payable: Decimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriceError {
    pub field: &'static str,
    pub message: &'static str,
}

impl fmt::Display for PriceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl std::error::Error for PriceError {}

pub fn line_amounts(input: &LineInput<'_>) -> Result<LineAmounts, PriceError> {
    let rate = non_negative(input.vendor_rate, "Purchase Rate", false)?;
    let quantity = non_negative(input.quantity, "Quantity", false)?;
    if quantity == Decimal::ZERO {
        return Err(error("Quantity", "must be greater than zero"));
    }
    let discount = discount_amount(rate, input.discount_kind, input.discount, "Item discount")?;
    let unit_after_discount = checked(rate.checked_sub(discount))?;
    let gst_rate = match input.gst {
        GstInput::Split { sgst, cgst } => {
            let sgst = percentage(sgst, "SGST")?;
            let cgst = percentage(cgst, "CGST")?;
            if sgst != cgst {
                return Err(error("GST", "SGST and CGST must be equal"));
            }
            let combined = checked(sgst.checked_add(cgst))?;
            if combined > Decimal::from(100) {
                return Err(error("GST", "combined GST must be at most 100 percent"));
            }
            combined
        }
        GstInput::Integrated(igst) => percentage(igst, "IGST")?,
    };
    let unit_gst = percent_of(unit_after_discount, gst_rate)?;
    let unit_including_gst = checked(unit_after_discount.checked_add(unit_gst))?;
    Ok(LineAmounts {
        unit_after_discount,
        unit_gst,
        unit_including_gst,
        quantity,
        taxable_total: checked(unit_after_discount.checked_mul(quantity))?,
        gst_total: checked(unit_gst.checked_mul(quantity))?,
        total: checked(unit_including_gst.checked_mul(quantity))?,
    })
}

pub fn bill_amounts(
    lines: &[LineAmounts],
    adjustments: &BillAdjustmentInput<'_>,
) -> Result<BillAmounts, PriceError> {
    let mut items_total = Decimal::ZERO;
    let mut item_gst = Decimal::ZERO;
    for line in lines {
        items_total = checked(items_total.checked_add(line.total))?;
        item_gst = checked(item_gst.checked_add(line.gst_total))?;
    }
    let bill_discount = discount_amount(
        items_total,
        adjustments.discount_kind,
        adjustments.discount,
        "Bill discount",
    )?;
    let freight = parse_decimal(adjustments.freight, "Freight", true)?;
    let before_roundoff =
        checked(checked(items_total.checked_sub(bill_discount))?.checked_add(freight))?;
    let (roundoff, precision_adjustment, payable) = if adjustments.roundoff.trim().is_empty() {
        // Round the whole rupee straight from the unrounded base. Rounding the
        // paise first and then the rupee would double-round (100.495 would
        // wrongly become 101 instead of 100).
        let payable =
            before_roundoff.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
        let roundoff = checked(payable.checked_sub(before_roundoff))?;
        (roundoff, Decimal::ZERO, payable)
    } else {
        let roundoff = parse_decimal(adjustments.roundoff, "Round-off", false)?;
        if roundoff.scale() > 2 {
            return Err(error("Round-off", "use at most two decimal places"));
        }
        let payable = rounded_bill(checked(before_roundoff.checked_add(roundoff))?);
        let precision_adjustment =
            checked(checked(payable.checked_sub(before_roundoff))?.checked_sub(roundoff))?;
        (roundoff, precision_adjustment, payable)
    };
    if payable < Decimal::ZERO {
        return Err(error("Bill payable", "cannot be negative"));
    }
    Ok(BillAmounts {
        items_total,
        item_gst,
        bill_discount,
        freight,
        roundoff,
        precision_adjustment,
        payable,
    })
}

/// Two-decimal presentation only. Rounds explicitly with midpoint-away-from-zero
/// so the shown value agrees with how the final bill settles, and follows the
/// [`crate::money::Money`] sign convention (`-₹0.30`, not `₹-0.30`). Never feed
/// this formatted text back into further arithmetic; use the original decimal.
pub fn currency(value: Decimal) -> String {
    let rounded = value.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    let magnitude = rounded.abs();
    if rounded.is_sign_negative() && !magnitude.is_zero() {
        format!("-₹{magnitude:.2}")
    } else {
        format!("₹{magnitude:.2}")
    }
}

fn discount_amount(
    basis: Decimal,
    kind: DiscountKind,
    text: &str,
    field: &'static str,
) -> Result<Decimal, PriceError> {
    let amount = match kind {
        DiscountKind::Percent => percent_of(basis, percentage(text, field)?)?,
        DiscountKind::RupeesPerUnit => non_negative(text, field, true)?,
    };
    if amount > basis {
        return Err(error(field, "cannot exceed the amount being discounted"));
    }
    Ok(amount)
}

fn percentage(text: &str, field: &'static str) -> Result<Decimal, PriceError> {
    let value = non_negative(text, field, true)?;
    if value > Decimal::from(100) {
        return Err(error(field, "must be between 0 and 100"));
    }
    Ok(value)
}

fn percent_of(basis: Decimal, percent: Decimal) -> Result<Decimal, PriceError> {
    checked(checked(basis.checked_mul(percent))?.checked_div(Decimal::from(100)))
}

fn non_negative(
    text: &str,
    field: &'static str,
    blank_is_zero: bool,
) -> Result<Decimal, PriceError> {
    let value = parse_decimal(text, field, blank_is_zero)?;
    if value < Decimal::ZERO {
        Err(error(field, "cannot be negative"))
    } else {
        Ok(value)
    }
}

fn parse_decimal(
    text: &str,
    field: &'static str,
    blank_is_zero: bool,
) -> Result<Decimal, PriceError> {
    let text = text.trim();
    if text.is_empty() {
        return if blank_is_zero {
            Ok(Decimal::ZERO)
        } else {
            Err(error(field, "enter a value"))
        };
    }
    let unsigned = text
        .strip_prefix('-')
        .or_else(|| text.strip_prefix('+'))
        .unwrap_or(text);
    let digits = unsigned.bytes().filter(u8::is_ascii_digit).count();
    if digits == 0
        || unsigned.bytes().any(|c| !c.is_ascii_digit() && c != b'.')
        || unsigned.bytes().filter(|c| *c == b'.').count() > 1
    {
        return Err(error(field, "enter a decimal number"));
    }
    Decimal::from_str_exact(text).map_err(|_| error(field, "number is too large or precise"))
}

fn rounded_bill(value: Decimal) -> Decimal {
    value.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
}

fn checked(value: Option<Decimal>) -> Result<Decimal, PriceError> {
    value.ok_or(error("Amount", "number is outside the supported range"))
}

fn error(field: &'static str, message: &'static str) -> PriceError {
    PriceError { field, message }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line<'a>(
        rate: &'a str,
        qty: &'a str,
        kind: DiscountKind,
        discount: &'a str,
        gst: &'a str,
    ) -> LineInput<'a> {
        LineInput {
            vendor_rate: rate,
            quantity: qty,
            discount_kind: kind,
            discount,
            gst: GstInput::Integrated(gst),
        }
    }

    #[test]
    fn owners_example_percent_and_rupee_discounts_match_per_unit() {
        let pct = line_amounts(&line("200", "5", DiscountKind::Percent, "25", "0")).unwrap();
        let rs = line_amounts(&line("200", "5", DiscountKind::RupeesPerUnit, "50", "0")).unwrap();
        assert_eq!(pct, rs);
        assert_eq!(currency(pct.unit_after_discount), "₹150.00");
        assert_eq!(currency(pct.total), "₹750.00");
    }

    #[test]
    fn tax_is_applied_after_discount_and_split_matches_integrated() {
        let input = LineInput {
            gst: GstInput::Split {
                sgst: "6",
                cgst: "6",
            },
            ..line("200", "5", DiscountKind::Percent, "25", "0")
        };
        let split = line_amounts(&input).unwrap();
        let integrated =
            line_amounts(&line("200", "5", DiscountKind::Percent, "25", "12")).unwrap();
        assert_eq!(split, integrated);
        assert_eq!(currency(split.unit_including_gst), "₹168.00");
        assert_eq!(currency(split.total), "₹840.00");
    }

    #[test]
    fn bill_adjustments_do_not_rewrite_item_rates() {
        let item = line_amounts(&line("200", "5", DiscountKind::Percent, "25", "12")).unwrap();
        let bill = bill_amounts(
            std::slice::from_ref(&item),
            &BillAdjustmentInput {
                discount_kind: DiscountKind::Percent,
                discount: "5",
                freight: "417",
                roundoff: "0",
            },
        )
        .unwrap();
        assert_eq!(currency(bill.bill_discount), "₹42.00");
        assert_eq!(currency(bill.payable), "₹1215.00");
        assert_eq!(currency(item.unit_including_gst), "₹168.00");
        assert_eq!(currency(item.gst_total), "₹90.00");
    }

    #[test]
    fn intermediate_units_and_lines_are_not_rounded() {
        let item = line_amounts(&line("0.05", "3", DiscountKind::Percent, "10", "0")).unwrap();
        assert_eq!(item.total.to_string(), "0.1350");
        let bill = bill_amounts(
            &[item],
            &BillAdjustmentInput {
                discount_kind: DiscountKind::Percent,
                discount: "0",
                freight: "0",
                roundoff: "0",
            },
        )
        .unwrap();
        assert_eq!(currency(bill.payable), "₹0.14");
    }

    #[test]
    fn manual_roundoff_overrides_automatic_and_negative_freight_reduces_payable() {
        let item = line_amounts(&line("150.30", "1", DiscountKind::Percent, "0", "0")).unwrap();
        let mut adjustment = BillAdjustmentInput {
            discount_kind: DiscountKind::Percent,
            discount: "0",
            freight: "-10",
            roundoff: "",
        };
        let auto = bill_amounts(std::slice::from_ref(&item), &adjustment).unwrap();
        assert_eq!(currency(auto.roundoff), "-₹0.30");
        assert_eq!(currency(auto.payable), "₹140.00");
        adjustment.roundoff = "0.20";
        let manual = bill_amounts(&[item], &adjustment).unwrap();
        assert_eq!(currency(manual.payable), "₹140.50");
    }

    #[test]
    fn incomplete_or_invalid_input_never_becomes_zero_or_nan() {
        for quantity in ["-1", "0", "NaN", "1e100", "1.2.3"] {
            assert!(
                line_amounts(&line("200", quantity, DiscountKind::Percent, "25", "0")).is_err()
            );
        }
        assert!(line_amounts(&line("200", "1", DiscountKind::Percent, "101", "0")).is_err());
        assert!(line_amounts(&line("200", "1", DiscountKind::RupeesPerUnit, "201", "0")).is_err());
        assert!(line_amounts(&line("-", "1", DiscountKind::Percent, "0", "0")).is_err());
    }

    fn assert_invariant(bill: &BillAmounts) {
        let expected = bill.items_total - bill.bill_discount
            + bill.freight
            + bill.roundoff
            + bill.precision_adjustment;
        assert_eq!(bill.payable, expected, "payable must reconcile exactly");
    }

    fn split_line<'a>(sgst: &'a str, cgst: &'a str) -> LineInput<'a> {
        LineInput {
            vendor_rate: "100",
            quantity: "1",
            discount_kind: DiscountKind::Percent,
            discount: "0",
            gst: GstInput::Split { sgst, cgst },
        }
    }

    fn bill_of<'a>(
        item: &LineAmounts,
        kind: DiscountKind,
        discount: &'a str,
        freight: &'a str,
        roundoff: &'a str,
    ) -> Result<BillAmounts, PriceError> {
        bill_amounts(
            std::slice::from_ref(item),
            &BillAdjustmentInput {
                discount_kind: kind,
                discount,
                freight,
                roundoff,
            },
        )
    }

    #[test]
    fn auto_rounding_uses_unrounded_base_and_reconciles_exactly() {
        // 100.495 straight to the whole rupee is 100; rounding to paise first
        // would wrongly carry 100.495 -> 100.50 -> 101.
        let item = line_amounts(&line("100.495", "1", DiscountKind::Percent, "0", "0")).unwrap();
        let bill = bill_of(&item, DiscountKind::Percent, "0", "0", "").unwrap();
        assert_eq!(
            bill.items_total,
            Decimal::from_str_exact("100.495").unwrap()
        );
        assert_eq!(bill.payable, Decimal::from(100));
        assert_eq!(currency(bill.payable), "₹100.00");
        assert_eq!(bill.roundoff, Decimal::from_str_exact("-0.495").unwrap());
        assert_eq!(bill.precision_adjustment, Decimal::ZERO);
        assert_invariant(&bill);
    }

    #[test]
    fn positive_whole_rupee_midpoint_rounds_away_from_zero() {
        let item = line_amounts(&line("100.5", "1", DiscountKind::Percent, "0", "0")).unwrap();
        let bill = bill_of(&item, DiscountKind::Percent, "0", "0", "").unwrap();
        assert_eq!(bill.payable, Decimal::from(101));
        assert_eq!(currency(bill.payable), "₹101.00");
        assert_eq!(bill.roundoff, Decimal::from_str_exact("0.5").unwrap());
        assert_eq!(bill.precision_adjustment, Decimal::ZERO);
        assert_invariant(&bill);
    }

    #[test]
    fn manual_roundoff_keeps_entered_value_and_exposes_sub_paise_residual() {
        let item = line_amounts(&line("0.135", "1", DiscountKind::Percent, "0", "0")).unwrap();
        let bill = bill_of(&item, DiscountKind::Percent, "0", "0", "0").unwrap();
        // The user's exact value is preserved, not replaced by the automatic one.
        assert_eq!(bill.roundoff, Decimal::ZERO);
        assert_eq!(bill.payable, Decimal::from_str_exact("0.14").unwrap());
        assert_eq!(
            bill.precision_adjustment,
            Decimal::from_str_exact("0.005").unwrap()
        );
        assert_invariant(&bill);
    }

    #[test]
    fn negative_payable_is_rejected() {
        let item = line_amounts(&line("10", "1", DiscountKind::Percent, "0", "0")).unwrap();
        assert!(bill_of(&item, DiscountKind::Percent, "0", "-20", "").is_err());
        assert!(bill_of(&item, DiscountKind::Percent, "0", "-20", "0").is_err());
    }

    #[test]
    fn gst_split_must_be_mirrored_and_combined_bounded() {
        assert_eq!(
            line_amounts(&split_line("6", "9")).unwrap_err().field,
            "GST"
        );
        let mirrored = line_amounts(&split_line("9", "9")).unwrap();
        let integrated = line_amounts(&line("100", "1", DiscountKind::Percent, "0", "18")).unwrap();
        assert_eq!(mirrored, integrated);
        assert_eq!(
            line_amounts(&split_line("60", "60")).unwrap_err().field,
            "GST"
        );
        assert!(line_amounts(&split_line("50", "50")).is_ok());
        assert!(line_amounts(&line("100", "1", DiscountKind::Percent, "0", "101")).is_err());
        assert!(line_amounts(&line("100", "1", DiscountKind::Percent, "0", "100")).is_ok());
    }

    #[test]
    fn blank_optional_values_default_to_zero() {
        let item = line_amounts(&LineInput {
            vendor_rate: "100",
            quantity: "1",
            discount_kind: DiscountKind::Percent,
            discount: "",
            gst: GstInput::Integrated(""),
        })
        .unwrap();
        assert_eq!(item.total, Decimal::from(100));
        let bill = bill_of(&item, DiscountKind::Percent, "", "", "").unwrap();
        assert_eq!(bill.bill_discount, Decimal::ZERO);
        assert_eq!(bill.freight, Decimal::ZERO);
        assert_eq!(bill.roundoff, Decimal::ZERO);
        assert_eq!(bill.precision_adjustment, Decimal::ZERO);
        assert_eq!(bill.payable, Decimal::from(100));
        assert_invariant(&bill);
    }

    #[test]
    fn flat_bill_discount_is_one_rupee_amount_with_bounds() {
        let item = line_amounts(&line("100", "8", DiscountKind::Percent, "0", "0")).unwrap();
        let equal = bill_of(&item, DiscountKind::RupeesPerUnit, "800", "0", "0").unwrap();
        assert_eq!(equal.bill_discount, Decimal::from(800));
        assert_eq!(equal.payable, Decimal::ZERO);
        assert_invariant(&equal);
        assert!(bill_of(&item, DiscountKind::RupeesPerUnit, "800.01", "0", "0").is_err());
        assert!(bill_of(&item, DiscountKind::RupeesPerUnit, "-1", "0", "0").is_err());
    }

    #[test]
    fn manual_roundoff_rejects_over_precision_and_malformed() {
        let item = line_amounts(&line("100", "1", DiscountKind::Percent, "0", "0")).unwrap();
        for bad in ["1.234", "abc", "1.2.3", "1e2", "-", "NaN"] {
            assert!(
                bill_of(&item, DiscountKind::Percent, "0", "0", bad).is_err(),
                "roundoff {bad:?}"
            );
        }
        assert!(bill_of(&item, DiscountKind::Percent, "0", "0", "0.25").is_ok());
    }

    #[test]
    fn decimal_parser_accepts_signs_short_forms_and_trailing_point() {
        assert_eq!(parse_decimal("+5", "X", false).unwrap(), Decimal::from(5));
        assert_eq!(
            parse_decimal(".5", "X", false).unwrap(),
            Decimal::from_str_exact("0.5").unwrap()
        );
        assert_eq!(parse_decimal("1.", "X", false).unwrap(), Decimal::from(1));
        assert_eq!(
            parse_decimal("5", "X", false).unwrap(),
            parse_decimal("5.0", "X", false).unwrap()
        );
        assert_eq!(
            parse_decimal("-0.30", "X", false).unwrap(),
            Decimal::from_str_exact("-0.3").unwrap()
        );
        assert!(parse_decimal("", "X", false).is_err());
        assert_eq!(parse_decimal("", "X", true).unwrap(), Decimal::ZERO);
    }

    #[test]
    fn multi_line_mixed_taxes_sum_and_round_together() {
        let a = line_amounts(&line("100", "2", DiscountKind::Percent, "0", "12")).unwrap();
        let b = line_amounts(&LineInput {
            vendor_rate: "50",
            quantity: "3",
            discount_kind: DiscountKind::RupeesPerUnit,
            discount: "10",
            gst: GstInput::Split {
                sgst: "9",
                cgst: "9",
            },
        })
        .unwrap();
        let bill = bill_amounts(
            &[a, b],
            &BillAdjustmentInput {
                discount_kind: DiscountKind::Percent,
                discount: "0",
                freight: "0",
                roundoff: "",
            },
        )
        .unwrap();
        assert_eq!(bill.items_total, Decimal::from_str_exact("365.6").unwrap());
        assert_eq!(bill.item_gst, Decimal::from_str_exact("45.6").unwrap());
        assert_eq!(bill.payable, Decimal::from(366));
        assert_eq!(bill.roundoff, Decimal::from_str_exact("0.4").unwrap());
        assert_eq!(bill.precision_adjustment, Decimal::ZERO);
        assert_invariant(&bill);
    }

    #[test]
    fn out_of_range_amounts_are_reported_not_wrapped() {
        let max = "79228162514264337593543950335";
        assert!(line_amounts(&line(max, "2", DiscountKind::Percent, "0", "0")).is_err());
        let big = line_amounts(&line(max, "1", DiscountKind::Percent, "0", "0")).unwrap();
        assert!(
            bill_amounts(
                &[big.clone(), big],
                &BillAdjustmentInput {
                    discount_kind: DiscountKind::Percent,
                    discount: "0",
                    freight: "0",
                    roundoff: "0"
                },
            )
            .is_err()
        );
    }
}
