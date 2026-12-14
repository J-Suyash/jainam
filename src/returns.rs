//! Pure, versioned valuation of returns against an immutable completed bill.
//!
//! Callers supply frozen, already-discounted source amounts, not current item
//! defaults. This module performs no persistence, stock, settlement, numbering,
//! authentication or sync. A successful valuation is not an issued return.
//!
//! Partial returns use original discounted goods and proportional bill discount,
//! rounded once at the RETURN boundary. Original bill rounding belongs only to
//! the final return of all eligible quantities. Freight is never refunded.
//!
//! Ratios use cross-cancelled integer arithmetic, never Decimal multiply/divide.
//! Non-monetary divisions
//! use a common maximum Decimal scale that can also represent the bill's largest
//! goods/refund amount; their last quantity receives each original component's
//! residual. Conservative internal error bounds must prove the rounded monetary
//! boundary; ambiguous rounding and unsupported coefficient/ratio ranges fail
//! instead of silently discarding precision. Additions/subtractions are exact.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const RETURN_VALUATION_POLICY_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillKind {
    Purchase,
    Sale,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBillRef {
    pub kind: BillKind,
    pub document_id: Uuid,
    pub completed_revision: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLineRef {
    pub source: SourceBillRef,
    pub line_id: Uuid,
}

/// Original purchase tax facts, not rates to recompute or inferred sale taxes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurchaseTaxAmounts {
    pub cgst: String,
    pub sgst: String,
    pub igst: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FrozenLineAmounts {
    /// The original selling amount AFTER its unit discount, including any tax
    /// already embedded in the price. There is deliberately no sale tax split.
    Sale { discounted_total: String },
    /// The original line net AFTER its unit discount, plus its separately
    /// recorded tax amounts. The bill discount has not yet been subtracted.
    Purchase {
        net_total: String,
        tax: PurchaseTaxAmounts,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenSourceLine {
    pub line_id: Uuid,
    pub item_id: Uuid,
    pub seq: u64,
    pub quantity: String,
    pub amounts: FrozenLineAmounts,
}

/// Supplied from ONE completed revision, never a mixture with a newer draft.
/// All decimals may retain source calculation precision except `payable`, which
/// is the original settled bill boundary (at most two decimal places).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenReturnSource {
    pub source: SourceBillRef,
    pub lines: Vec<FrozenSourceLine>,
    pub bill_discount: String,
    pub freight: String,
    pub roundoff: String,
    pub precision_adjustment: String,
    pub payable: String,
}

/// Immutable effective history in execution order. Issuances are revalidated
/// against their original prior context before reversals subtract their actual
/// saved components. A surviving return is NEVER revalued after a reversal.
/// This validates arithmetic provenance, not persistence or authentication: the
/// caller must provide the complete trusted recognized/provisional claim scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum PriorReturn {
    Issued {
        return_id: Uuid,
        valuation: Box<ReturnValuationSnapshot>,
    },
    Reversed {
        reversal_id: Uuid,
        return_id: Uuid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnState {
    pub source: SourceLineRef,
    pub returned_quantity: String,
    pub amounts: ReturnAmounts,
    pub effective_selection_ids: Vec<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnSelection {
    pub selection_id: Uuid,
    pub source: SourceLineRef,
    pub quantity: String,
}

/// Canonical exact decimal outputs. The invariant is
/// `value = discounted_goods - bill_discount + rounding`.
/// Purchase components describe the original proportional tax/net reversal;
/// bill discount and monetary rounding remain separate commercial adjustments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnAmounts {
    pub discounted_goods: String,
    pub bill_discount: String,
    pub rounding: String,
    pub value: String,
    pub purchase_net: Option<String>,
    pub purchase_tax: Option<PurchaseTaxAmounts>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnLineBasis {
    pub source: SourceLineRef,
    pub item_id: Uuid,
    pub original_quantity: String,
    pub amounts: ReturnAmounts,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnLineValuation {
    pub selection_id: Uuid,
    pub source: SourceLineRef,
    pub item_id: Uuid,
    pub quantity: String,
    pub amounts: ReturnAmounts,
    pub state_after: ReturnState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnValuationSnapshot {
    pub policy_version: u32,
    pub source: SourceBillRef,
    /// Original goods/component budgets, not individually rounded refund caps.
    pub line_bases: Vec<ReturnLineBasis>,
    pub goods_refund_budget: String,
    /// Selected rows, in request order. Repeated source lines are accumulated
    /// together; distinct selection IDs allow a later stock-disposition split.
    pub lines: Vec<ReturnLineValuation>,
    pub totals: ReturnAmounts,
    /// Cumulative state for ALL source lines, including unselected/prior rows.
    pub state_after: Vec<ReturnState>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReturnError {
    InvalidIdentity(&'static str),
    InvalidDecimal {
        field: &'static str,
        line_id: Option<Uuid>,
    },
    InvalidSource {
        line_id: Option<Uuid>,
        reason: &'static str,
    },
    DuplicateSourceLine(Uuid),
    DuplicateSourceSequence(u64),
    DuplicateSelection(Uuid),
    DuplicatePriorReturn(Uuid),
    InvalidHistory {
        event_id: Uuid,
        reason: &'static str,
    },
    SourceMismatch {
        expected: SourceBillRef,
        actual: SourceBillRef,
    },
    UnknownSourceLine(Uuid),
    InvalidPriorReturn {
        line_id: Uuid,
        reason: &'static str,
    },
    OverReturn {
        source: SourceLineRef,
        requested: String,
        remaining: String,
    },
    EmptySelection,
    /// A no-freight-refund policy is ambiguous when freight reduced payable.
    NegativeFreightUnsupported,
    /// Source rounding made the goods-only refundable budget negative.
    NegativeRefundBudgetUnsupported,
    /// No-freight-refund would leave a fraction of a paisa; do not guess a cap.
    FractionalPaiseRefundBudgetUnsupported,
    /// Zero/fully discounted goods are valid only with a zero goods budget.
    ZeroGoodsAdjustmentUnsupported,
    /// Original rounding/prior execution would need a negative partial/final
    /// amount or refund more than the remaining goods budget. Never reprice it.
    ResidualAllocationUnsupported,
    ArithmeticOverflow,
}

impl fmt::Display for ReturnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentity(field) => write!(f, "invalid return identity: {field}"),
            Self::InvalidDecimal { field, line_id } => {
                write!(
                    f,
                    "invalid exact return decimal: {field} (line {line_id:?})"
                )
            }
            Self::InvalidSource { line_id, reason } => {
                write!(
                    f,
                    "invalid frozen return source (line {line_id:?}): {reason}"
                )
            }
            Self::DuplicateSourceLine(id) => write!(f, "duplicate source line {id}"),
            Self::DuplicateSourceSequence(seq) => write!(f, "duplicate source sequence {seq}"),
            Self::DuplicateSelection(id) => write!(f, "duplicate return selection {id}"),
            Self::DuplicatePriorReturn(id) => write!(f, "duplicate prior-return state for {id}"),
            Self::InvalidHistory { event_id, reason } => write!(f, "invalid prior return event {event_id}: {reason}"),
            Self::SourceMismatch { expected, actual } => {
                write!(
                    f,
                    "return source mismatch: expected {expected:?}, got {actual:?}"
                )
            }
            Self::UnknownSourceLine(id) => write!(f, "unknown source line {id}"),
            Self::InvalidPriorReturn { line_id, reason } => {
                write!(f, "inconsistent prior return for {line_id}: {reason}")
            }
            Self::OverReturn {
                source,
                requested,
                remaining,
            } => write!(
                f,
                "return of {requested} exceeds remaining {remaining} for {source:?}"
            ),
            Self::EmptySelection => f.write_str("select at least one returned source line"),
            Self::NegativeFreightUnsupported => {
                f.write_str("return allocation for negative original freight is deferred")
            }
            Self::NegativeRefundBudgetUnsupported => f.write_str(
                "original rounding leaves a negative goods refund budget; review required",
            ),
            Self::FractionalPaiseRefundBudgetUnsupported => {
                f.write_str("goods refund budget contains a fraction of a paisa; review required")
            }
            Self::ZeroGoodsAdjustmentUnsupported => f.write_str(
                "a nonzero adjustment on zero-value goods needs a refund-allocation policy",
            ),
            Self::ResidualAllocationUnsupported => f.write_str("return rounding cannot fit the remaining original goods refund budget; review required"),
            Self::ArithmeticOverflow => {
                f.write_str("return arithmetic exceeds exact decimal range")
            }
        }
    }
}

impl std::error::Error for ReturnError {}

/// Validate the frozen source and allocate original per-line component bases.
/// No return is selected and no prior state is consumed by this read.
pub fn return_line_bases(source: &FrozenReturnSource) -> Result<Vec<ReturnLineBasis>, ReturnError> {
    Ok(prepare(source)?.iter().map(LineBasis::snapshot).collect())
}

/// Value linked returns, enforcing identity, aggregate quantity limits and
/// provenance of actual effective prior monetary/components. Derived output is never
/// accepted as a substitute for the frozen source on the next invocation.
/// The caller must obtain source and complete prior state from trusted frozen
/// facts; this pure function cannot establish their persistence/authenticity.
pub fn value_return(
    source: &FrozenReturnSource,
    prior: &[PriorReturn],
    selections: &[ReturnSelection],
) -> Result<ReturnValuationSnapshot, ReturnError> {
    let basis = prepare(source)?;
    let mut states = vec![State::zero(source.source.kind); basis.len()];
    let mut seen_events = BTreeSet::new();
    let mut issued = BTreeMap::<Uuid, (ReturnValuationSnapshot, Vec<Amounts>, bool)>::new();
    let mut historical_selections = BTreeSet::new();
    for event in prior {
        match event {
            PriorReturn::Issued {
                return_id,
                valuation,
            } => {
                if return_id.is_nil() || !seen_events.insert(*return_id) {
                    return Err(ReturnError::DuplicatePriorReturn(*return_id));
                }
                for line in &valuation.lines {
                    if !historical_selections.insert(line.selection_id) {
                        return Err(ReturnError::DuplicateSelection(line.selection_id));
                    }
                }
                let selections = valuation
                    .lines
                    .iter()
                    .map(|line| ReturnSelection {
                        selection_id: line.selection_id,
                        source: line.source.clone(),
                        quantity: line.quantity.clone(),
                    })
                    .collect::<Vec<_>>();
                let (expected, next_states, line_amounts) =
                    value_from_state(source, &basis, &states, &selections)?;
                if &expected != valuation.as_ref() {
                    return Err(ReturnError::InvalidHistory {
                        event_id: *return_id,
                        reason: "issued snapshot differs from its original exact valuation",
                    });
                }
                states = next_states;
                issued.insert(*return_id, (expected, line_amounts, false));
            }
            PriorReturn::Reversed {
                reversal_id,
                return_id,
            } => {
                if reversal_id.is_nil() || !seen_events.insert(*reversal_id) {
                    return Err(ReturnError::DuplicatePriorReturn(*reversal_id));
                }
                let (snapshot, line_amounts, reversed) =
                    issued
                        .get_mut(return_id)
                        .ok_or(ReturnError::InvalidHistory {
                            event_id: *reversal_id,
                            reason: "reversal has no earlier issuance",
                        })?;
                if *reversed {
                    return Err(ReturnError::InvalidHistory {
                        event_id: *reversal_id,
                        reason: "return already reversed",
                    });
                }
                *reversed = true;
                for (line, amounts) in snapshot.lines.iter().zip(line_amounts) {
                    let index = basis
                        .iter()
                        .position(|basis| basis.id() == line.source.line_id)
                        .ok_or(ReturnError::UnknownSourceLine(line.source.line_id))?;
                    states[index].quantity = exact_sub(
                        states[index].quantity,
                        decimal(
                            &line.quantity,
                            "history quantity",
                            Some(line.source.line_id),
                        )?,
                    )?;
                    states[index].amounts = states[index].amounts.difference(*amounts)?;
                    states[index]
                        .selection_ids
                        .retain(|id| id != &line.selection_id);
                }
                validate_states(&basis, &states, refund_budget(source)?)?;
            }
        }
    }
    for selection in selections {
        if historical_selections.contains(&selection.selection_id) {
            return Err(ReturnError::DuplicateSelection(selection.selection_id));
        }
    }
    value_from_state(source, &basis, &states, selections).map(|(snapshot, _, _)| snapshot)
}

fn value_from_state(
    source: &FrozenReturnSource,
    basis: &[LineBasis],
    prior: &[State],
    selections: &[ReturnSelection],
) -> Result<(ReturnValuationSnapshot, Vec<State>, Vec<Amounts>), ReturnError> {
    let indexes: BTreeMap<Uuid, usize> = basis
        .iter()
        .enumerate()
        .map(|(index, line)| (line.reference.line_id, index))
        .collect();
    let budget = refund_budget(source)?;
    validate_states(basis, prior, budget)?;
    let mut states = prior.to_vec();
    if selections.is_empty() {
        return Err(ReturnError::EmptySelection);
    }
    let mut seen_selections = prior
        .iter()
        .flat_map(|state| state.selection_ids.iter().copied())
        .collect::<BTreeSet<_>>();
    let mut requested = vec![Decimal::ZERO; basis.len()];
    let mut parsed = Vec::with_capacity(selections.len());
    for selection in selections {
        if selection.selection_id.is_nil() {
            return Err(ReturnError::InvalidIdentity("selection_id"));
        }
        if !seen_selections.insert(selection.selection_id) {
            return Err(ReturnError::DuplicateSelection(selection.selection_id));
        }
        let index = resolve(&source.source, &indexes, &selection.source)?;
        let quantity = positive(
            &selection.quantity,
            "return quantity",
            Some(selection.source.line_id),
        )?;
        requested[index] = exact_add(requested[index], quantity)?;
        parsed.push((index, quantity));
    }
    for (index, quantity) in requested.iter().enumerate() {
        let remaining = exact_sub(basis[index].quantity, states[index].quantity)?;
        if *quantity > remaining {
            return Err(ReturnError::OverReturn {
                source: basis[index].reference.clone(),
                requested: text(*quantity),
                remaining: text(remaining),
            });
        }
    }

    let previous_totals = prior
        .iter()
        .try_fold(Amounts::zero(source.source.kind), |total, state| {
            total.plus(state.amounts)
        })?;
    let final_return = requested.iter().enumerate().all(|(index, quantity)| {
        exact_add(prior[index].quantity, *quantity).ok() == Some(basis[index].quantity)
    });
    let mut selected_amounts = Vec::with_capacity(selections.len());
    for (selection, (index, quantity)) in selections.iter().zip(parsed) {
        let line = &basis[index];
        let before = &states[index];
        let after_quantity = exact_add(before.quantity, quantity)?;
        if after_quantity <= before.quantity {
            return Err(ReturnError::ArithmeticOverflow);
        }
        let components = if after_quantity == line.quantity {
            line.amounts
                .components_only()
                .difference(before.amounts.components_only())?
        } else {
            line.components(quantity)?
        };
        components.validate_nonnegative(line.id())?;
        states[index].quantity = after_quantity;
        states[index].amounts = states[index].amounts.plus(components)?;
        states[index].selection_ids.push(selection.selection_id);
        selected_amounts.push((index, quantity, components));
    }
    let selected_total = selected_amounts.iter().try_fold(
        Amounts::zero(source.source.kind),
        |total, (_, _, amount)| total.plus(*amount),
    )?;
    let effective_totals = previous_totals.plus(selected_total)?;
    let effective_goods = exact_sub(effective_totals.gross, effective_totals.discount)?;
    // Component snapshots have finite decimal precision. Carry a conservative
    // bound on every rational quantization, including prior history/residuals;
    // do not let individually harmless errors cross the aggregate money boundary.
    if !final_return && effective_totals.uncertainty > Decimal::ZERO {
        let lower = round_money(exact_sub(effective_goods, effective_totals.uncertainty)?);
        let upper = round_money(exact_add(effective_goods, effective_totals.uncertainty)?);
        if lower != upper {
            return Err(ReturnError::ArithmeticOverflow);
        }
    }
    let value = if final_return {
        exact_sub(budget, previous_totals.value)?
    } else {
        exact_sub(round_money(effective_goods), previous_totals.value)?
    };
    if value < Decimal::ZERO || exact_add(previous_totals.value, value)? > budget {
        return Err(ReturnError::ResidualAllocationUnsupported);
    }
    // Split only the already-valued return total across its rows. This is not
    // independent line rounding and never changes the return monetary boundary.
    let selected_goods = exact_sub(selected_total.gross, selected_total.discount)?;
    let mut cumulative_goods = Decimal::ZERO;
    let mut allocated = Decimal::ZERO;
    let mut totals = Amounts::zero(source.source.kind);
    let mut lines = Vec::with_capacity(selections.len());
    let mut line_amounts = Vec::with_capacity(selections.len());
    let mut running_states = prior.to_vec();
    for (position, (selection, (index, quantity, mut amounts))) in
        selections.iter().zip(selected_amounts).enumerate()
    {
        cumulative_goods = exact_add(
            cumulative_goods,
            exact_sub(amounts.gross, amounts.discount)?,
        )?;
        let next_value = if position + 1 == selections.len() {
            value
        } else if selected_goods == Decimal::ZERO {
            Decimal::ZERO
        } else {
            money_proportion(value, cumulative_goods, selected_goods)?
        };
        amounts.value = exact_sub(next_value, allocated)?;
        allocated = next_value;
        amounts.rounding = exact_sub(amounts.value, exact_sub(amounts.gross, amounts.discount)?)?;
        let line = &basis[index];
        running_states[index].quantity = exact_add(running_states[index].quantity, quantity)?;
        running_states[index].amounts = running_states[index].amounts.plus(amounts)?;
        running_states[index]
            .selection_ids
            .push(selection.selection_id);
        totals = totals.plus(amounts)?;
        line_amounts.push(amounts);
        lines.push(ReturnLineValuation {
            selection_id: selection.selection_id,
            source: line.reference.clone(),
            item_id: line.item_id,
            quantity: text(quantity),
            amounts: amounts.snapshot(),
            state_after: running_states[index].snapshot(line),
        });
    }
    validate_states(basis, &running_states, budget)?;
    let snapshot = ReturnValuationSnapshot {
        policy_version: RETURN_VALUATION_POLICY_VERSION,
        source: source.source.clone(),
        line_bases: basis.iter().map(LineBasis::snapshot).collect(),
        goods_refund_budget: text(budget),
        lines,
        totals: totals.snapshot(),
        state_after: running_states
            .iter()
            .zip(basis)
            .map(|(state, line)| state.snapshot(line))
            .collect(),
    };
    Ok((snapshot, running_states, line_amounts))
}

#[derive(Clone)]
struct State {
    quantity: Decimal,
    amounts: Amounts,
    selection_ids: Vec<Uuid>,
}

impl State {
    fn zero(kind: BillKind) -> Self {
        Self {
            quantity: Decimal::ZERO,
            amounts: Amounts::zero(kind),
            selection_ids: vec![],
        }
    }
    fn snapshot(&self, line: &LineBasis) -> ReturnState {
        ReturnState {
            source: line.reference.clone(),
            returned_quantity: text(self.quantity),
            amounts: self.amounts.snapshot(),
            effective_selection_ids: self.selection_ids.clone(),
        }
    }
}

fn refund_budget(source: &FrozenReturnSource) -> Result<Decimal, ReturnError> {
    exact_sub(
        decimal(&source.payable, "payable", None)?,
        decimal(&source.freight, "freight", None)?,
    )
}

fn validate_states(
    basis: &[LineBasis],
    states: &[State],
    budget: Decimal,
) -> Result<(), ReturnError> {
    let mut value = Decimal::ZERO;
    for (line, state) in basis.iter().zip(states) {
        if state.quantity < Decimal::ZERO || state.quantity > line.quantity {
            return Err(prior_error(
                line.id(),
                "effective quantity exceeds original bounds",
            ));
        }
        state.amounts.validate_nonnegative(line.id())?;
        line.amounts
            .components_only()
            .difference(state.amounts.components_only())?
            .validate_nonnegative(line.id())?;
        if state.quantity == Decimal::ZERO
            && (state.amounts.gross != Decimal::ZERO
                || state.amounts.discount != Decimal::ZERO
                || state.amounts.value != Decimal::ZERO)
        {
            return Err(prior_error(
                line.id(),
                "zero effective quantity has nonzero return components",
            ));
        }
        value = exact_add(value, state.amounts.value)?;
    }
    if value > budget {
        return Err(ReturnError::ResidualAllocationUnsupported);
    }
    Ok(())
}

struct LineBasis {
    reference: SourceLineRef,
    item_id: Uuid,
    quantity: Decimal,
    component_scale: u32,
    amounts: Amounts,
}

impl LineBasis {
    fn id(&self) -> Uuid {
        self.reference.line_id
    }

    fn snapshot(&self) -> ReturnLineBasis {
        ReturnLineBasis {
            source: self.reference.clone(),
            item_id: self.item_id,
            original_quantity: text(self.quantity),
            amounts: self.amounts.snapshot(),
        }
    }

    fn components(&self, quantity: Decimal) -> Result<Amounts, ReturnError> {
        let (discount, discount_error) = proportion(
            self.amounts.discount,
            quantity,
            self.quantity,
            self.component_scale,
        )?;
        // The original bill-discount allocation may itself be recurring. Keep
        // its full error bound rather than rounding that bound down by quantity.
        let mut uncertainty = exact_add(self.amounts.uncertainty, discount_error)?;
        let purchase = self
            .amounts
            .purchase
            .map(|components| -> Result<[Decimal; 4], ReturnError> {
                let mut values = [Decimal::ZERO; 4];
                for (index, original) in components.into_iter().enumerate() {
                    let (value, error) =
                        proportion(original, quantity, self.quantity, self.component_scale)?;
                    values[index] = value;
                    uncertainty = exact_add(uncertainty, error)?;
                }
                Ok(values)
            })
            .transpose()?;
        let gross = match purchase {
            Some(components) => sum(components)?,
            None => {
                let (value, error) = proportion(
                    self.amounts.gross,
                    quantity,
                    self.quantity,
                    self.component_scale,
                )?;
                uncertainty = exact_add(uncertainty, error)?;
                value
            }
        };
        Ok(Amounts {
            gross,
            discount,
            rounding: Decimal::ZERO,
            value: exact_sub(gross, discount)?,
            purchase,
            uncertainty,
        })
    }
}

#[derive(Clone, Copy)]
struct Amounts {
    gross: Decimal,
    discount: Decimal,
    rounding: Decimal,
    value: Decimal,
    // Net, CGST, SGST, IGST. None on sales; never infer GST from sale prices.
    purchase: Option<[Decimal; 4]>,
    // Internal conservative absolute error against unquantized rational
    // components. Not a monetary fact; rederived from complete history.
    uncertainty: Decimal,
}

impl Amounts {
    fn components_only(mut self) -> Self {
        self.value = Decimal::ZERO;
        self.rounding = Decimal::ZERO;
        self
    }

    fn validate_nonnegative(self, line_id: Uuid) -> Result<(), ReturnError> {
        if self.gross < Decimal::ZERO
            || self.discount < Decimal::ZERO
            || self.value < Decimal::ZERO
            || self.discount > self.gross
            || self
                .purchase
                .is_some_and(|components| components.iter().any(|value| *value < Decimal::ZERO))
        {
            return Err(prior_error(
                line_id,
                "effective component exceeds original budget",
            ));
        }
        Ok(())
    }

    fn zero(kind: BillKind) -> Self {
        Self {
            gross: Decimal::ZERO,
            discount: Decimal::ZERO,
            rounding: Decimal::ZERO,
            value: Decimal::ZERO,
            uncertainty: Decimal::ZERO,
            purchase: match kind {
                BillKind::Sale => None,
                BillKind::Purchase => Some([Decimal::ZERO; 4]),
            },
        }
    }

    fn plus(self, other: Self) -> Result<Self, ReturnError> {
        self.combine(other, exact_add)
    }

    fn difference(self, other: Self) -> Result<Self, ReturnError> {
        self.combine(other, exact_sub)
    }

    fn combine(
        self,
        other: Self,
        operation: fn(Decimal, Decimal) -> Result<Decimal, ReturnError>,
    ) -> Result<Self, ReturnError> {
        let purchase = match (self.purchase, other.purchase) {
            (Some(a), Some(b)) => Some([
                operation(a[0], b[0])?,
                operation(a[1], b[1])?,
                operation(a[2], b[2])?,
                operation(a[3], b[3])?,
            ]),
            (None, None) => None,
            _ => return Err(invalid_source(None, "mixed purchase and sale amounts")),
        };
        Ok(Self {
            gross: operation(self.gross, other.gross)?,
            discount: operation(self.discount, other.discount)?,
            rounding: operation(self.rounding, other.rounding)?,
            value: operation(self.value, other.value)?,
            purchase,
            // Bounds add even when components are subtracted/reversed. This
            // intentionally rejects ambiguous boundaries instead of claiming a
            // cancellation of approximation errors that we cannot prove.
            uncertainty: exact_add(self.uncertainty, other.uncertainty)?,
        })
    }

    fn snapshot(self) -> ReturnAmounts {
        ReturnAmounts {
            discounted_goods: text(self.gross),
            bill_discount: text(self.discount),
            rounding: text(self.rounding),
            value: text(self.value),
            purchase_net: self.purchase.map(|amounts| text(amounts[0])),
            purchase_tax: self.purchase.map(|amounts| PurchaseTaxAmounts {
                cgst: text(amounts[1]),
                sgst: text(amounts[2]),
                igst: text(amounts[3]),
            }),
        }
    }
}

fn prepare(source: &FrozenReturnSource) -> Result<Vec<LineBasis>, ReturnError> {
    if source.source.document_id.is_nil() || source.source.completed_revision < 1 {
        return Err(ReturnError::InvalidIdentity("completed source bill"));
    }
    if source.lines.is_empty() {
        return Err(invalid_source(None, "source must have at least one line"));
    }
    let freight = decimal(&source.freight, "freight", None)?;
    if freight < Decimal::ZERO {
        return Err(ReturnError::NegativeFreightUnsupported);
    }
    let discount = nonnegative(&source.bill_discount, "bill discount", None)?;
    let roundoff = decimal(&source.roundoff, "round-off", None)?;
    let precision = decimal(&source.precision_adjustment, "precision adjustment", None)?;
    let payable = nonnegative(&source.payable, "payable", None)?;
    if payable != round_money(payable) {
        return Err(invalid_source(
            None,
            "payable must be settled to at most two decimals",
        ));
    }
    let mut ids = BTreeSet::new();
    let mut sequences = BTreeSet::new();
    let mut ordered = source.lines.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|line| line.seq);
    let mut lines = Vec::with_capacity(ordered.len());
    let mut gross_total = Decimal::ZERO;
    for line in ordered {
        if line.line_id.is_nil() || line.item_id.is_nil() || line.seq == 0 {
            return Err(ReturnError::InvalidIdentity("source line/item/sequence"));
        }
        if !ids.insert(line.line_id) {
            return Err(ReturnError::DuplicateSourceLine(line.line_id));
        }
        if !sequences.insert(line.seq) {
            return Err(ReturnError::DuplicateSourceSequence(line.seq));
        }
        let quantity = positive(&line.quantity, "source quantity", Some(line.line_id))?;
        let mut amounts = Amounts::zero(source.source.kind);
        match (&line.amounts, source.source.kind) {
            (FrozenLineAmounts::Sale { discounted_total }, BillKind::Sale) => {
                amounts.gross =
                    nonnegative(discounted_total, "discounted total", Some(line.line_id))?;
            }
            (FrozenLineAmounts::Purchase { net_total, tax }, BillKind::Purchase) => {
                let components = [
                    nonnegative(net_total, "net total", Some(line.line_id))?,
                    nonnegative(&tax.cgst, "CGST", Some(line.line_id))?,
                    nonnegative(&tax.sgst, "SGST", Some(line.line_id))?,
                    nonnegative(&tax.igst, "IGST", Some(line.line_id))?,
                ];
                if components[3] > Decimal::ZERO
                    && (components[1] > Decimal::ZERO || components[2] > Decimal::ZERO)
                {
                    return Err(invalid_source(
                        Some(line.line_id),
                        "IGST and split GST cannot both be active",
                    ));
                }
                amounts.gross = sum(components)?;
                amounts.purchase = Some(components);
            }
            _ => {
                return Err(invalid_source(
                    Some(line.line_id),
                    "amount kind differs from source bill kind",
                ));
            }
        }
        gross_total = exact_add(gross_total, amounts.gross)?;
        lines.push(LineBasis {
            reference: SourceLineRef {
                source: source.source.clone(),
                line_id: line.line_id,
            },
            item_id: line.item_id,
            quantity,
            component_scale: 0,
            amounts,
        });
    }
    if discount > gross_total {
        return Err(invalid_source(None, "bill discount exceeds goods total"));
    }
    let goods_after_discount = exact_sub(gross_total, discount)?;
    let expected_payable = [goods_after_discount, freight, roundoff, precision]
        .into_iter()
        .try_fold(Decimal::ZERO, exact_add)?;
    if expected_payable != payable {
        return Err(invalid_source(
            None,
            "payable does not reconcile to frozen amounts",
        ));
    }
    let budget = exact_sub(payable, freight)?;
    if budget < Decimal::ZERO {
        return Err(ReturnError::NegativeRefundBudgetUnsupported);
    }
    if budget != round_money(budget) {
        return Err(ReturnError::FractionalPaiseRefundBudgetUnsupported);
    }
    if goods_after_discount == Decimal::ZERO && budget != Decimal::ZERO {
        return Err(ReturnError::ZeroGoodsAdjustmentUnsupported);
    }

    let mut allocated_discount = Decimal::ZERO;
    let mut discount_uncertainty = Decimal::ZERO;
    // One common representable precision for non-monetary component divisions.
    // Otherwise, e.g. a 28-place 1/3 discount subtracted from a 1000-rupee line
    // silently loses digits and the summed rounding components cease to agree.
    // This is division precision, not display rounding or a new unit price.
    let component_scale = component_scale(gross_total.max(budget));
    let final_discount_line = lines
        .iter()
        .rposition(|line| line.amounts.gross > Decimal::ZERO);
    for (index, line) in lines.iter_mut().enumerate() {
        line.component_scale = component_scale;
        let (allocated, uncertainty) = if final_discount_line == Some(index) {
            (
                exact_sub(discount, allocated_discount)?,
                discount_uncertainty,
            )
        } else {
            proportion(discount, line.amounts.gross, gross_total, component_scale)?
        };
        line.amounts.discount = allocated;
        line.amounts.uncertainty = uncertainty;
        allocated_discount = exact_add(allocated_discount, line.amounts.discount)?;
        discount_uncertainty = exact_add(discount_uncertainty, uncertainty)?;
        let line_goods = exact_sub(line.amounts.gross, line.amounts.discount)?;
        if line_goods < Decimal::ZERO {
            return Err(ReturnError::ArithmeticOverflow);
        }
        line.amounts.value = line_goods;
        line.amounts.rounding = Decimal::ZERO;
    }
    if allocated_discount != discount {
        return Err(ReturnError::ArithmeticOverflow);
    }
    Ok(lines)
}

fn resolve(
    source: &SourceBillRef,
    indexes: &BTreeMap<Uuid, usize>,
    reference: &SourceLineRef,
) -> Result<usize, ReturnError> {
    if &reference.source != source {
        return Err(ReturnError::SourceMismatch {
            expected: source.clone(),
            actual: reference.source.clone(),
        });
    }
    indexes
        .get(&reference.line_id)
        .copied()
        .ok_or(ReturnError::UnknownSourceLine(reference.line_id))
}

fn component_scale(bound: Decimal) -> u32 {
    let bound = bound.normalize();
    let mut scale = bound.scale();
    let mut mantissa = bound.mantissa();
    while scale < 28 {
        let Some(next) = mantissa
            .checked_mul(10)
            .filter(|next| *next <= Decimal::MAX.mantissa())
        else {
            break;
        };
        mantissa = next;
        scale += 1;
    }
    scale
}

fn proportion(
    value: Decimal,
    quantity: Decimal,
    total: Decimal,
    scale: u32,
) -> Result<(Decimal, Decimal), ReturnError> {
    if quantity == Decimal::ZERO || value == Decimal::ZERO {
        return Ok((Decimal::ZERO, Decimal::ZERO));
    }
    if quantity == total {
        return Ok((value, Decimal::ZERO));
    }
    let (result, precision_lost) = rational_proportion(value, quantity, total, scale)?;
    if result == Decimal::ZERO || result > value {
        return Err(ReturnError::ArithmeticOverflow);
    }
    // One complete scale quantum bounds a rounded ratio without needing an
    // unrepresentable half-quantum at scale 29. The aggregate boundary, not an
    // individual component's midpoint, decides whether precision is sufficient.
    let uncertainty = if precision_lost {
        from_scaled_integer(1, scale)?
    } else {
        Decimal::ZERO
    };
    Ok((result, uncertainty))
}

/// Round the exact rational to paise ONCE. A Decimal product/division followed
/// by money rounding can incorrectly promote a value just below half a paisa.
/// Cross-cancellation reduces integer intermediates; unsupported ranges fail
/// explicitly rather than silently losing quantity or changing a refund.
fn money_proportion(
    value: Decimal,
    quantity: Decimal,
    total: Decimal,
) -> Result<Decimal, ReturnError> {
    rational_proportion(value, quantity, total, 2).map(|(value, _)| value)
}

fn rational_proportion(
    value: Decimal,
    quantity: Decimal,
    total: Decimal,
    scale: u32,
) -> Result<(Decimal, bool), ReturnError> {
    if quantity == Decimal::ZERO || value == Decimal::ZERO {
        return Ok((Decimal::ZERO, false));
    }
    if quantity == total && value.scale() <= scale {
        return Ok((value, false));
    }
    if quantity < Decimal::ZERO || quantity > total || value < Decimal::ZERO {
        return Err(ReturnError::ArithmeticOverflow);
    }
    let mut numerators = [
        value.mantissa() as u128,
        quantity.mantissa() as u128,
        10_u128.pow(total.scale()),
        10_u128.pow(scale),
    ];
    let mut denominators = [
        total.mantissa() as u128,
        10_u128.pow(value.scale()),
        10_u128.pow(quantity.scale()),
    ];
    for numerator in &mut numerators {
        for denominator in &mut denominators {
            let common = gcd(*numerator, *denominator);
            *numerator /= common;
            *denominator /= common;
        }
    }
    let multiply = |values: &[u128]| {
        values
            .iter()
            .try_fold(1_u128, |a, b| a.checked_mul(*b))
            .ok_or(ReturnError::ArithmeticOverflow)
    };
    let numerator = multiply(&numerators)?;
    let denominator = multiply(&denominators)?;
    let whole = numerator / denominator;
    let remainder = numerator % denominator;
    let rounded = whole
        .checked_add(u128::from(remainder >= denominator - remainder))
        .ok_or(ReturnError::ArithmeticOverflow)?;
    let mantissa = i128::try_from(rounded).map_err(|_| ReturnError::ArithmeticOverflow)?;
    Ok((from_scaled_integer(mantissa, scale)?, remainder != 0))
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn exact_add(a: Decimal, b: Decimal) -> Result<Decimal, ReturnError> {
    exact_combine(a, b, i128::checked_add)
}

fn exact_sub(a: Decimal, b: Decimal) -> Result<Decimal, ReturnError> {
    exact_combine(a, b, i128::checked_sub)
}

fn exact_combine(
    a: Decimal,
    b: Decimal,
    operation: fn(i128, i128) -> Option<i128>,
) -> Result<Decimal, ReturnError> {
    let (a, b) = (a.normalize(), b.normalize());
    let scale = a.scale().max(b.scale());
    let a = a
        .mantissa()
        .checked_mul(10_i128.pow(scale - a.scale()))
        .ok_or(ReturnError::ArithmeticOverflow)?;
    let b = b
        .mantissa()
        .checked_mul(10_i128.pow(scale - b.scale()))
        .ok_or(ReturnError::ArithmeticOverflow)?;
    from_scaled_integer(
        operation(a, b).ok_or(ReturnError::ArithmeticOverflow)?,
        scale,
    )
}

fn from_scaled_integer(mut mantissa: i128, mut scale: u32) -> Result<Decimal, ReturnError> {
    while scale > 0 && mantissa % 10 == 0 {
        mantissa /= 10;
        scale -= 1;
    }
    Decimal::try_from_i128_with_scale(mantissa, scale).map_err(|_| ReturnError::ArithmeticOverflow)
}

fn decimal(raw: &str, field: &'static str, line_id: Option<Uuid>) -> Result<Decimal, ReturnError> {
    let raw = raw.trim();
    let unsigned = raw
        .strip_prefix('-')
        .or_else(|| raw.strip_prefix('+'))
        .unwrap_or(raw);
    if !unsigned.bytes().any(|ch| ch.is_ascii_digit())
        || unsigned
            .bytes()
            .any(|ch| !ch.is_ascii_digit() && ch != b'.')
        || unsigned.bytes().filter(|ch| *ch == b'.').count() > 1
    {
        return Err(ReturnError::InvalidDecimal { field, line_id });
    }
    Decimal::from_str_exact(raw).map_err(|_| ReturnError::InvalidDecimal { field, line_id })
}

fn nonnegative(
    raw: &str,
    field: &'static str,
    line_id: Option<Uuid>,
) -> Result<Decimal, ReturnError> {
    let value = decimal(raw, field, line_id)?;
    if value < Decimal::ZERO {
        return Err(ReturnError::InvalidDecimal { field, line_id });
    }
    Ok(value)
}

fn positive(raw: &str, field: &'static str, line_id: Option<Uuid>) -> Result<Decimal, ReturnError> {
    let value = nonnegative(raw, field, line_id)?;
    if value == Decimal::ZERO {
        return Err(ReturnError::InvalidDecimal { field, line_id });
    }
    Ok(value)
}

fn sum<const N: usize>(values: [Decimal; N]) -> Result<Decimal, ReturnError> {
    values.into_iter().try_fold(Decimal::ZERO, exact_add)
}

fn round_money(value: Decimal) -> Decimal {
    value.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
}

fn text(value: Decimal) -> String {
    value.normalize().to_string()
}

fn invalid_source(line_id: Option<Uuid>, reason: &'static str) -> ReturnError {
    ReturnError::InvalidSource { line_id, reason }
}

fn prior_error(line_id: Uuid, reason: &'static str) -> ReturnError {
    ReturnError::InvalidPriorReturn { line_id, reason }
}
