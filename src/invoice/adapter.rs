//! Frozen values only. Reconciliation checks never rerun the pricing engine.
//!
//! Ported from the supplied invoice preparation kit, using this app's domain
//! types directly. The DTO remains a sample, not authority to issue or print.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

use super::{CompletedSaleFacts, Result, require};
use crate::sale_document::{SaleCalculationSnapshot, SaleCapture};

// Deliberately pinned, not inferred from a future pricing policy constant.
const SUPPORTED_CALCULATION_POLICY_VERSION: i32 = 1;

pub const TEMPLATE_VERSION: &str = "jbh-invoice-integration-v1";
pub const MAX_ITEMS: usize = 100;
pub const MAX_PAYMENTS: usize = 8;
pub const MAX_AMOUNT: i64 = 9_999_999;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Invoice {
    pub schema_version: u32,
    pub sample: bool,
    pub template_version: String,
    pub title: String,
    pub number: String,
    pub date: String,
    pub time: String,
    pub copy_label: String,
    pub currency: String,
    pub show_mrp: bool,
    pub customer: Customer,
    pub items: Vec<Item>,
    pub quantity_total: String,
    pub summary_rows: Vec<SummaryRow>,
    pub total: String,
    pub paid: String,
    pub balance: String,
    pub amount_in_words: String,
    pub payments: Vec<Payment>,
    pub tax_summary: Vec<SummaryRow>,
    pub tax_note: String,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Customer {
    pub name: String,
    pub address: Vec<String>,
    pub phone: String,
    pub gstin: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub description: String,
    /// Exact frozen quantity, not a rounded display value or raw input.
    pub quantity: String,
    /// Captured MRP is reference-only; invalid reference text is omitted.
    pub mrp: String,
    /// Display of the frozen NET unit price after item discount. Not the raw
    /// entered selling price. Future templates must label this "Net rate".
    pub rate: String,
    /// Display of the frozen line total. Never derived from the printed rate.
    pub amount: String,
    pub hsn: String,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SummaryRow {
    pub label: String,
    pub amount: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payment {
    pub method: String,
    pub amount: String,
    pub reference: String,
}

pub(crate) fn text(value: &str, limit: usize, field: &str) -> Result<()> {
    require(
        value.chars().take(limit.saturating_add(1)).count() <= limit,
        &format!("{field} exceeds tested length"),
    )?;
    require(
        !value.chars().any(|c| {
            c.is_control()
                || matches!(c as u32,
                0x061c | 0x200e | 0x200f | 0x202a..=0x202e | 0x2066..=0x2069)
        }),
        &format!("{field} contains unsupported control text"),
    )
}

/// Parse bounded stored canonical decimal text, not raw entered text. No
/// whitespace, grouping, exponent, sign ambiguity, underflow or normalization.
pub fn decimal(raw: &str) -> Result<Decimal> {
    let unsigned = raw.strip_prefix('-').unwrap_or(raw);
    require(
        !unsigned.is_empty()
            && unsigned.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && unsigned.bytes().filter(|b| *b == b'.').count() <= 1
            && unsigned.bytes().any(|b| b.is_ascii_digit()),
        "not a plain canonical decimal",
    )?;
    let value = Decimal::from_str_exact(raw)?;
    require(
        value.normalize().to_string() == raw,
        "expected stored canonical decimal",
    )?;
    require(
        value.abs() <= Decimal::from(MAX_AMOUNT),
        "amount exceeds tested layout range",
    )?;
    Ok(value)
}

fn add(a: Decimal, b: Decimal) -> Result<Decimal> {
    a.checked_add(b).ok_or_else(|| "decimal overflow".into())
}

fn sub(a: Decimal, b: Decimal) -> Result<Decimal> {
    a.checked_sub(b).ok_or_else(|| "decimal overflow".into())
}

fn nonnegative(raw: &str) -> Result<Decimal> {
    let value = decimal(raw)?;
    require(value >= Decimal::ZERO, "negative sale amount")?;
    Ok(value)
}

/// Validate stored facts without recalculating discounts/tax using today's
/// pricing code. Matching line IDs and immutable completion facts are mandatory.
pub fn validate_facts(facts: &CompletedSaleFacts) -> Result<()> {
    require(
        !facts.document_id.is_nil() && facts.capture.document_id == facts.document_id,
        "document identity mismatch",
    )?;
    require(
        facts.revision > 0 && facts.completion.completed_revision == facts.revision,
        "completed revision mismatch",
    )?;
    require(
        facts.completion.completed_at_ms > 0,
        "missing completion timestamp",
    )?;
    require(
        facts.calculation == facts.completion.snapshot,
        "calculation/completion mismatch",
    )?;
    let total = validate_snapshot(&facts.capture, &facts.calculation, false)?;
    require(
        decimal(&facts.completion.total)? == total,
        "stored payable does not reconcile",
    )?;
    let paid = nonnegative(&facts.completion.paid)?;
    let balance = nonnegative(&facts.completion.balance)?;
    require(
        paid.scale() <= 2 && balance.scale() <= 2 && add(paid, balance)? == total,
        "payment balance mismatch",
    )?;
    require(
        facts.completion.payments.len() <= MAX_PAYMENTS,
        "too many payment rows",
    )?;
    let mut ids = BTreeSet::new();
    let mut payments = Decimal::ZERO;
    for payment in &facts.completion.payments {
        require(
            !payment.payment_id.is_nil() && ids.insert(payment.payment_id),
            "duplicate/invalid payment ID",
        )?;
        text(&payment.method, 24, "payment method")?;
        require(!payment.method.trim().is_empty(), "payment method missing")?;
        text(&payment.reference, 64, "payment reference")?;
        let amount = nonnegative(&payment.amount)?;
        require(
            amount > Decimal::ZERO && amount.scale() <= 2,
            "invalid settled payment",
        )?;
        payments = add(payments, amount)?;
    }
    require(payments == paid, "stored payment sum mismatch")
}

/// Shared frozen arithmetic/layout validation only. The draft path never
/// constructs a completion or calls the pricing engine. Its narrower first
/// implementation still requires resolved catalog links and a captured date;
/// only an unallocated draft number may be blank.
pub(crate) fn validate_snapshot(
    capture: &SaleCapture,
    calculation: &SaleCalculationSnapshot,
    draft: bool,
) -> Result<Decimal> {
    capture.validate().map_err(|e| e.to_string())?;
    require(
        capture.customer.party_id.is_none_or(|id| !id.is_nil()),
        "invalid captured customer identity",
    )?;
    require(
        calculation.policy_version == SUPPORTED_CALCULATION_POLICY_VERSION,
        "unsupported calculation policy",
    )?;
    require(
        !capture.lines.is_empty() && capture.lines.len() <= MAX_ITEMS,
        "unsupported item count",
    )?;
    text(&capture.sale_number, 32, "sale number")?;
    require(
        draft || !capture.sale_number.trim().is_empty(),
        "completed number missing",
    )?;
    // Keep the captured date. Never substitute completion time, today's date
    // or the fiscal-year fallback used by numbering on a blank-dated sale.
    require(
        crate::purchase_date::normalize(&capture.bill_date)?.is_some(),
        "bill date missing",
    )?;
    text(&capture.bill_date, 16, "bill date")?;
    text(&capture.customer.name, 100, "customer name")?;
    text(&capture.customer.contact, 32, "customer contact")?;
    text(&capture.customer.gstin, 24, "customer GSTIN")?;
    require(
        capture.customer.address.lines().count() <= 4,
        "too many address lines",
    )?;
    for line in capture.customer.address.lines() {
        text(line.trim_end_matches('\r'), 80, "customer address")?;
    }
    let by_id: BTreeMap<_, _> = calculation
        .lines
        .iter()
        .map(|line| (line.line_id, line))
        .collect();
    require(
        by_id.len() == calculation.lines.len() && by_id.len() == capture.lines.len(),
        "calculation line set mismatch",
    )?;
    let mut sum = Decimal::ZERO;
    for line in &capture.lines {
        require(line.item_id.is_some(), "rendered line lacks catalog link")?;
        text(&line.item_name, 160, "item description")?;
        require(
            !line.item_name.trim().is_empty(),
            "item description missing",
        )?;
        let priced = by_id.get(&line.line_id).ok_or("missing calculated line")?;
        let quantity = nonnegative(&priced.quantity)?;
        require(quantity > Decimal::ZERO, "quantity must be positive")?;
        require(priced.quantity.len() <= 10, "quantity exceeds layout range")?;
        let captured_quantity = Decimal::from_str_exact(line.quantity.trim())
            .map_err(|_| "invalid captured quantity")?;
        require(
            captured_quantity == quantity,
            "captured/frozen quantity mismatch",
        )?;
        for value in [
            &priced.unit_after_discount,
            &priced.unit_including_gst,
            &priced.taxable_total,
            &priced.total,
        ] {
            nonnegative(value)?;
        }
        require(
            decimal(&priced.unit_gst)?.is_zero() && decimal(&priced.gst_total)?.is_zero(),
            "unexpected calculated sale tax; policy review required",
        )?;
        require(
            priced.unit_including_gst == priced.unit_after_discount
                && priced.taxable_total == priced.total,
            "stored sale line GST invariant mismatch",
        )?;
        // Policy 1 multiplies exact frozen unit and quantity with Decimal's
        // checked arithmetic. This checks the frozen identity, not discounts,
        // catalog prices, printed rates or today's pricing engine.
        require(
            quantity
                .checked_mul(nonnegative(&priced.unit_including_gst)?)
                .ok_or("frozen line multiplication overflow")?
                == nonnegative(&priced.total)?,
            "frozen quantity/net-rate/amount mismatch",
        )?;
        sum = add(sum, decimal(&priced.total)?)?;
    }
    let bill = &calculation.bill;
    require(
        sum == nonnegative(&bill.items_total)?,
        "stored line sum mismatch",
    )?;
    require(
        decimal(&bill.item_gst)?.is_zero(),
        "unexpected calculated bill tax",
    )?;
    let discount = nonnegative(&bill.bill_discount)?;
    require(discount <= sum, "discount exceeds subtotal")?;
    let expected = add(
        add(
            add(sub(sum, discount)?, decimal(&bill.freight)?)?,
            decimal(&bill.roundoff)?,
        )?,
        decimal(&bill.precision_adjustment)?,
    )?;
    let total = nonnegative(&bill.payable)?;
    require(expected == total, "stored payable does not reconcile")?;
    require(total.scale() <= 2, "frozen payable has sub-paise precision")?;
    Ok(total)
}

/// INR display rounding only. Never feed this back into calculation/storage.
pub fn money(value: Decimal) -> String {
    let rounded = value.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    let sign = if rounded < Decimal::ZERO { "−" } else { "" };
    format!("{sign}{:.2}", rounded.abs())
}

/// Sample-only conversion; no option can disable the sample warning here.
/// Payments/balance describe completion time, not later returns or settlements.
pub fn prepare(facts: &CompletedSaleFacts) -> Result<Invoice> {
    validate_facts(facts)?;
    let mut invoice = prepare_priced_display(&facts.capture, &facts.calculation, "completed")?;
    invoice.paid = money(decimal(&facts.completion.paid)?);
    invoice.balance = money(decimal(&facts.completion.balance)?);
    invoice.payments = facts
        .completion
        .payments
        .iter()
        .map(|p| {
            Ok(Payment {
                method: match p.method.trim().to_ascii_lowercase().as_str() {
                    "cash" => "Cash".into(),
                    "upi" => "UPI".into(),
                    "bank" => "Bank".into(),
                    "card" => "Card".into(),
                    _ => p.method.clone(),
                },
                amount: money(decimal(&p.amount)?),
                reference: p.reference.clone(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    invoice.note = format!(
        "SAMPLE — NOT FOR ISSUE. Shop settings are unconfirmed. Captured customer details; completed revision {}. Payments and balance are as completed, before later adjustments.{}",
        facts.revision, invoice.note
    );
    Ok(invoice)
}

/// Private shared presentation mapping, called only after source-specific
/// validation. No settlement values are fabricated here: empty paid/balance
/// must be supplied by completed facts or explicitly hidden by DRAFT templates.
pub(crate) fn prepare_priced_display(
    capture: &SaleCapture,
    calculation: &SaleCalculationSnapshot,
    source_label: &str,
) -> Result<Invoice> {
    let mut lines: Vec<_> = capture.lines.iter().collect();
    lines.sort_by_key(|line| line.seq);
    let priced: BTreeMap<_, _> = calculation
        .lines
        .iter()
        .map(|line| (line.line_id, line))
        .collect();
    let mut quantity = Decimal::ZERO;
    let mut items = Vec::new();
    let mut shown_sum = Decimal::ZERO;
    for line in lines {
        let stored = priced[&line.line_id];
        quantity = add(quantity, decimal(&stored.quantity)?)?;
        let amount = decimal(&stored.total)?;
        shown_sum = add(
            shown_sum,
            amount.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero),
        )?;
        // Net rate is frozen after item discount, not the entered selling
        // price, MRP or today's default. Amount is independently frozen.
        let rate = decimal(&stored.unit_including_gst)?;
        let note = if rate.scale() > 2 || amount.scale() > 2 {
            format!(
                "Stored net rate {}; line amount {} before display rounding",
                stored.unit_including_gst, stored.total
            )
        } else {
            String::new()
        };
        let mrp = if line.mrp.trim().is_empty() {
            String::new()
        } else {
            // MRP is raw reference text; an invalid reference cannot change
            // the financial facts or block an otherwise valid completed sale.
            Decimal::from_str_exact(line.mrp.trim())
                .ok()
                .filter(|v| *v >= Decimal::ZERO && *v <= Decimal::from(MAX_AMOUNT))
                .map(money)
                .unwrap_or_default()
        };
        items.push(Item {
            description: line.item_name.clone(),
            quantity: stored.quantity.clone(),
            mrp,
            rate: money(rate),
            amount: money(amount),
            hsn: String::new(),
            note,
        });
    }
    let bill = &calculation.bill;
    let subtotal = decimal(&bill.items_total)?;
    let mut rows = vec![SummaryRow {
        label: "Displayed item subtotal".into(),
        amount: money(shown_sum),
    }];
    // Keep visible rows arithmetically consistent without changing payable.
    // The labelled presentation residual is NOT the stored round-off or the
    // stored precision adjustment; neither is rewritten to hide the difference.
    let mut visible = shown_sum;
    for (label, value) in [
        (
            "Bill discount",
            sub(Decimal::ZERO, decimal(&bill.bill_discount)?)?,
        ),
        ("Freight", decimal(&bill.freight)?),
        ("Round-off", decimal(&bill.roundoff)?),
        ("Precision adjustment", decimal(&bill.precision_adjustment)?),
    ] {
        if !value.is_zero() {
            let display = value.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
            visible = add(visible, display)?;
            rows.push(SummaryRow {
                label: label.into(),
                amount: money(value),
            });
        }
    }
    let total = decimal(&bill.payable)?;
    let residual = sub(total, visible)?;
    if !residual.is_zero() {
        rows.push(SummaryRow {
            label: "Display rounding reconciliation".into(),
            amount: money(residual),
        });
    }
    let exact_note = if subtotal.scale() > 2 || !residual.is_zero() {
        format!(
            " Stored item subtotal: {}. Display rounding does not change the {source_label} payable.",
            bill.items_total
        )
    } else {
        String::new()
    };
    Ok(Invoice {
        schema_version: 1,
        sample: true,
        template_version: TEMPLATE_VERSION.into(),
        title: "SALE INVOICE".into(),
        number: capture.sale_number.clone(),
        date: capture.bill_date.clone(),
        time: String::new(),
        copy_label: "SAMPLE — NOT FOR ISSUE".into(),
        currency: "₹".into(),
        show_mrp: true,
        customer: Customer {
            name: capture.customer.name.clone(),
            address: capture
                .customer
                .address
                .lines()
                .map(|l| l.trim_end_matches('\r').to_owned())
                .collect(),
            phone: capture.customer.contact.clone(),
            gstin: capture.customer.gstin.clone(),
        },
        items,
        quantity_total: quantity.normalize().to_string(),
        summary_rows: rows,
        total: money(total),
        paid: String::new(),
        balance: String::new(),
        amount_in_words: words(total)?,
        payments: vec![],
        tax_summary: vec![],
        tax_note: String::new(),
        note: exact_note,
    })
}

fn under_thousand(n: u64) -> String {
    const ONES: [&str; 20] = [
        "",
        "One",
        "Two",
        "Three",
        "Four",
        "Five",
        "Six",
        "Seven",
        "Eight",
        "Nine",
        "Ten",
        "Eleven",
        "Twelve",
        "Thirteen",
        "Fourteen",
        "Fifteen",
        "Sixteen",
        "Seventeen",
        "Eighteen",
        "Nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "Twenty", "Thirty", "Forty", "Fifty", "Sixty", "Seventy", "Eighty", "Ninety",
    ];
    if n < 20 {
        ONES[n as usize].into()
    } else if n < 100 {
        format!("{} {}", TENS[(n / 10) as usize], ONES[(n % 10) as usize])
            .trim()
            .into()
    } else {
        format!(
            "{} Hundred {}",
            ONES[(n / 100) as usize],
            under_thousand(n % 100)
        )
        .trim()
        .into()
    }
}

/// Bounded Indian-numbering INR words from a settled exact paise amount.
pub fn words(value: Decimal) -> Result<String> {
    require(
        value >= Decimal::ZERO && value <= Decimal::from(MAX_AMOUNT) && value.scale() <= 2,
        "amount in words outside supported INR range",
    )?;
    let fixed = format!("{value:.2}");
    let (whole, paise) = fixed.split_once('.').ok_or("invalid word amount")?;
    let mut n: u64 = whole.parse()?;
    let mut parts = Vec::new();
    for (divisor, name) in [
        (10_000_000, "Crore"),
        (100_000, "Lakh"),
        (1_000, "Thousand"),
    ] {
        if n >= divisor {
            parts.push(format!("{} {name}", under_thousand(n / divisor)));
            n %= divisor;
        }
    }
    if n > 0 {
        parts.push(under_thousand(n));
    }
    if parts.is_empty() {
        parts.push("Zero".into());
    }
    let paise: u64 = paise.parse()?;
    let fraction = if paise == 0 {
        String::new()
    } else {
        format!(" and {} Paise", under_thousand(paise))
    };
    Ok(format!("{} Rupees{fraction} Only", parts.join(" ")))
}
