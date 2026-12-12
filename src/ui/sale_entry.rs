//! Native GPUI sale-entry page for Jainam Book House.
//!
//! Mirrors the purchase-entry page's layout and interaction language for a bill
//! whose line rate is the final **GST-inclusive selling price**. There is no GST
//! math, no GST register and no GST input anywhere on this page. Item discount,
//! bill discount, signed freight and auto/manual round-off reuse the shared
//! pricing engine with a literal zero GST rate.
//!
//! Every raw field is editable and durable in a **separate** sale UI draft
//! database (`sale-ui-drafts.sqlite3`); purchase draft state is never touched.
//! Completion deducts stock locally and records customer payments. Selling
//! below zero stock is allowed: a pre-completion projection lists the affected
//! items by name and asks for "Sell anyway". A duplicate sale number is advisory
//! like a duplicate supplier invoice; a system-allocated duplicate is confirmed
//! automatically, while a user-typed duplicate asks first. Full accounting,
//! customer ledgers, printing and remote synchronization remain deferred.
//!
//! The kind-neutral helpers (`date`, `catalog`) are reused from the purchase page
//! rather than duplicated. Everything sale-specific lives here.

use gpui::{
    div, prelude::*, px, App, ClickEvent, Context, Div, Entity, FocusHandle, FontWeight,
    MouseButton, MouseDownEvent, Render, Rgba, ScrollHandle, ScrollWheelEvent, SharedString,
    Window,
};
use jainam_inventory::pricing::{
    self, BillAdjustmentInput, BillAmounts, GstInput, LineAmounts, LineInput, PriceError,
};
use jainam_inventory::party_save::{PartyIdentity, PartySavePlan, party_save_plan};
use jainam_inventory::purchase_date as date;
use jainam_inventory::purchase_document::{IdentityResolution, PartyDisplay, PurchaseAttribution};
use jainam_inventory::sale_completion::{CompleteSaleBill, SalePaymentInput};
use jainam_inventory::sale_document::{
    capture_from_ui_snapshot, DiscountMode, PaymentMode, SaleCalculationSnapshot, SaleCapture,
};
use jainam_inventory::storage::{
    AuditActor, LocalStore, SaleSearchResult, SaveSaleCapture, StorageError,
};
use jainam_inventory::ui_drafts::{DraftError, DraftStore};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

// The bill-entry action set and key bindings are shared with the purchase page
// and registered exactly once through `purchase_entry::bind_keys`; the sale page
// only dispatches the same actions.
use super::bill_actions::{
    AddItem, Dismiss, FocusNext, FocusPrev, FocusSearch, NextField, SaveDraft, SuggestionNext,
    SuggestionPrev,
};
use super::text_input::TextInput;
use super::theme;

mod catalog;
mod completion;
mod layout;

const DRAFT_KEY: &str = "active-sale";
const SUGGESTION_LIMIT: usize = 8;
/// Saved-sale search shows this many rows per page.
const BILL_SEARCH_PAGE_SIZE: usize = 50;
/// Fetch another page when the user is this close to the end of the loaded list.
const BILL_SEARCH_PREFETCH_ROWS: usize = 10;
/// `search_sale_documents` caps its result set (storage `MAX_SEARCH_LIMIT`). The
/// page fetches one bounded pool and pages through it locally, because the sale
/// search seam has no date-range/offset parameters.
const BILL_SEARCH_POOL_LIMIT: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusKind {
    Info,
    Warning,
    Error,
}

/// A transient, self-dismissing confirmation shown over the workspace.
struct Toast {
    message: SharedString,
    kind: StatusKind,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonStyle {
    Primary,
    Secondary,
    Active,
    /// Fully green confirmation state for a manual save that just succeeded.
    Success,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonAction {
    NewBill,
    // Kept wired even though the toolbar button follows the purchase page's
    // decision to omit it; Ctrl+S is unbound so typing never triggers it.
    #[allow(dead_code)]
    SaveDraft,
    FinalSave,
    AddItem,
    CancelEdit,
    ClearEntry,
    SetPayment(PaymentMode),
    CycleItemDiscount,
    CycleBillDiscount,
    AddPayment,
    CyclePaymentMethod(Uuid),
    RemovePayment(Uuid),
    RemoveLine(u64),
    ToggleHelp,
    ToggleCustomerDetails,
    CreateCustomer,
    ConfirmNewBill,
    CancelNewBill,
    ConfirmReopen,
    CancelReopen,
    ConfirmNegativeStock,
    CancelNegativeStock,
    ConfirmDuplicateNumber,
    CancelDuplicateNumber,
    ConfirmDuplicateCustomer,
    CancelDuplicateCustomer,
    RetryDatabase,
    SearchApplyRange,
    SearchToday,
    SearchAllDates,
    SearchLoadMore,
}

/// Which editor field a table cell routes a click to. Derived columns route to
/// the rate input; the read-only MRP reference does the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditField {
    Barcode,
    Name,
    Qty,
    Rate,
    Discount,
}

/// Field to focus when a validation error is reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusField {
    Barcode,
    Name,
    Qty,
    Rate,
    Discount,
    Date,
    SaleNumber,
}

struct CustomerForm {
    sale_number: Entity<TextInput>,
    bill_date: Entity<TextInput>,
    customer_name: Entity<TextInput>,
    contact: Entity<TextInput>,
    gstin: Entity<TextInput>,
    email: Entity<TextInput>,
    address: Entity<TextInput>,
}

struct LineForm {
    barcode: Entity<TextInput>,
    item_name: Entity<TextInput>,
    qty: Entity<TextInput>,
    rate: Entity<TextInput>,
    discount_value: Entity<TextInput>,
    /// Nullable catalog link for the pending line and how it was established.
    item_id: Option<Uuid>,
    identity: IdentityResolution,
    /// The name text the current link was chosen for; free typing clears it.
    linked_name: Option<String>,
    /// The barcode the current link was chosen for; editing it clears the link.
    linked_barcode: Option<String>,
    /// Read-only reference values carried from the chosen catalog item. They are
    /// stored on the line but never editable here.
    group: String,
    mrp: String,
    /// The catalog selling price this editor's rate was prefilled from, while
    /// the user has not edited the rate. Used to keep prefill provenance honest.
    rate_prefilled_from: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaymentMethod {
    Cash,
    Bank,
    Upi,
    Card,
    Other,
}

impl PaymentMethod {
    fn label(self) -> &'static str {
        match self {
            Self::Cash => "Cash",
            Self::Bank => "Bank",
            Self::Upi => "UPI",
            Self::Card => "Card",
            Self::Other => "Other",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Cash => "cash",
            Self::Bank => "bank",
            Self::Upi => "upi",
            Self::Card => "card",
            Self::Other => "other",
        }
    }

    fn from_key(value: &str) -> Self {
        match value {
            "bank" => Self::Bank,
            "upi" => Self::Upi,
            "card" => Self::Card,
            "other" => Self::Other,
            _ => Self::Cash,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Cash => Self::Bank,
            Self::Bank => Self::Upi,
            Self::Upi => Self::Card,
            Self::Card => Self::Other,
            Self::Other => Self::Cash,
        }
    }
}

struct PaymentRow {
    payment_id: Uuid,
    method: PaymentMethod,
    amount: Entity<TextInput>,
    reference: Entity<TextInput>,
    /// True only while the amount follows the current payable.
    auto_amount: bool,
    last_auto_value: Option<String>,
    method_focus: FocusHandle,
    remove_focus: FocusHandle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PaymentValue {
    payment_id: Uuid,
    method: PaymentMethod,
    amount: String,
    reference: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PaymentSetValidation {
    Empty,
    Valid { total: rust_decimal::Decimal },
    Invalid { message: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FrozenCompletionSummary {
    revision: i64,
    completed_revision: i64,
    total: String,
    paid: String,
    balance: String,
    accounting_status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingComplete {
    command_id: Uuid,
    fingerprint: String,
    request: Option<CompleteSaleBill>,
}

/// Pre-completion negative-stock projection. Keyed to the exact request
/// fingerprint so a bill change invalidates an earlier confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NegativeStockPrompt {
    fingerprint: String,
    items: Vec<(String, String)>,
}

/// A user-typed duplicate sale number awaiting explicit confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DuplicateNumberPrompt {
    fingerprint: String,
    warnings: Vec<String>,
    /// `true` when the number was blank (system-allocated). A system duplicate
    /// is auto-confirmed; this flag only matters for the fallback modal.
    auto_allocated: bool,
}

#[derive(Clone)]
struct DraftLine {
    seq: u64,
    barcode: String,
    group: String,
    item_name: String,
    qty: String,
    rate: String,
    discount_mode: DiscountMode,
    discount_value: String,
    mrp: String,
    item_id: Option<Uuid>,
    identity: IdentityResolution,
    /// The catalog selling price this row's rate was prefilled from when it was
    /// added, if the user never edited it. Pure display/provenance.
    prefilled_rate: Option<String>,
    remove_focus: FocusHandle,
}

/// Live mapping result for the item editor.
enum PreviewAmounts {
    Incomplete,
    Invalid(String),
    Ready(LineAmounts),
}

/// Bill-level mapping result.
enum BillPreview {
    Ready(BillAmounts),
    Invalid(String),
}

#[derive(Clone)]
struct PendingSave {
    command_id: Uuid,
    fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SaveConflict {
    document_id: Uuid,
    expected_revision: i64,
    current_revision: i64,
}

/// Current editor values, read once so validation and construction agree.
struct EditorValues {
    barcode: String,
    name: String,
    qty: String,
    rate: String,
    discount_value: String,
}

struct EditorError {
    field: FocusField,
    message: String,
}

/// The item discount mode captured before an edit began.
struct EditorBackup {
    discount_mode: DiscountMode,
}

/// Map one durably saved line's raw strings onto the pricing API with a literal
/// zero GST rate, so a restored draft recomputes exactly what the user entered.
fn draft_line_amounts(line: &DraftLine) -> Result<LineAmounts, PriceError> {
    pricing::line_amounts(&LineInput {
        vendor_rate: &line.rate,
        quantity: &line.qty,
        discount_kind: line.discount_mode.pricing_kind(),
        discount: &line.discount_value,
        gst: GstInput::Integrated("0"),
    })
}

/// An Add/Update may only be persisted when autosave is enabled and a draft
/// store exists.
fn add_can_persist(autosave_enabled: bool, has_draft_store: bool) -> bool {
    autosave_enabled && has_draft_store
}

/// Add/Update may only touch durable data when the raw session draft is writable
/// and no unresolved save conflict exists.
fn add_is_durable(autosave_enabled: bool, has_draft_store: bool, has_save_conflict: bool) -> bool {
    !has_save_conflict && add_can_persist(autosave_enabled, has_draft_store)
}

/// Observer-driven autosave is suppressed while a document is being replaced.
fn should_autosave(loading_document: bool, autosave_enabled: bool) -> bool {
    !loading_document && autosave_enabled
}

/// Payment amounts are entered as money text: positive, at most two decimals.
fn parse_payment_amount(raw: &str) -> Option<rust_decimal::Decimal> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with('+') {
        return None;
    }
    let mut parts = trimmed.split('.');
    let whole = parts.next()?;
    let fraction = parts.next();
    if parts.next().is_some()
        || whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    if let Some(fraction) = fraction {
        if fraction.is_empty()
            || fraction.len() > 2
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
    }
    let value = rust_decimal::Decimal::from_str_exact(trimmed).ok()?;
    (value > rust_decimal::Decimal::ZERO).then_some(value)
}

/// Validate the complete current payment set, not an increment.
fn validate_payment_set(
    values: &[PaymentValue],
    payable: Option<rust_decimal::Decimal>,
) -> PaymentSetValidation {
    if values.is_empty() {
        return PaymentSetValidation::Empty;
    }
    let Some(payable) = payable else {
        return PaymentSetValidation::Invalid {
            message: "Payments need a valid bill total, but the bill is not valid yet. Fix the item or bill errors first.".to_string(),
        };
    };
    let mut total = rust_decimal::Decimal::ZERO;
    for (index, payment) in values.iter().enumerate() {
        if payment.payment_id.is_nil()
            || values[..index]
                .iter()
                .any(|earlier| earlier.payment_id == payment.payment_id)
        {
            return PaymentSetValidation::Invalid {
                message: "Payment ids must be stable, non-nil and unique.".to_string(),
            };
        }
        let Some(amount) = parse_payment_amount(&payment.amount) else {
            return PaymentSetValidation::Invalid {
                message: format!(
                    "{} payment amount must be greater than 0 with at most 2 decimals.",
                    payment.method.label()
                ),
            };
        };
        let Some(next) = total.checked_add(amount) else {
            return PaymentSetValidation::Invalid {
                message: "Payment total is too large.".to_string(),
            };
        };
        total = next;
    }
    if total > payable {
        return PaymentSetValidation::Invalid {
            message: "Payments total must not exceed the bill total.".to_string(),
        };
    }
    PaymentSetValidation::Valid { total }
}

/// The real reason completion cannot proceed, checked before the payment set.
///
/// [`current_total`] collapses both "no lines" and "the bill preview is
/// invalid" into `None`. Validating payments first therefore reported the
/// generic "add a priced item" message whenever any payment row existed, hiding
/// an unrelated bill error (for example a bill discount larger than the items
/// total). Returning the bill error first keeps the message actionable.
fn bill_completion_blocker(has_lines: bool, preview: &BillPreview) -> Option<String> {
    if !has_lines {
        return Some(
            "Add at least one item line before completing this bill. No stock or ledger was posted."
                .to_string(),
        );
    }
    match preview {
        BillPreview::Ready(_) => None,
        BillPreview::Invalid(reason) => Some(format!(
            "Fix the bill before completing: {reason}. Payments were kept; no stock or ledger was posted."
        )),
    }
}

fn new_payment_row(
    method: PaymentMethod,
    amount: &str,
    reference: &str,
    auto_amount: bool,
    cx: &mut Context<SaleEntryView>,
) -> PaymentRow {
    make_payment_row(Uuid::new_v4(), method, amount, reference, auto_amount, cx)
}

fn make_payment_row(
    payment_id: Uuid,
    method: PaymentMethod,
    amount: &str,
    reference: &str,
    auto_amount: bool,
    cx: &mut Context<SaleEntryView>,
) -> PaymentRow {
    let amount_value = amount.to_string();
    let amount_input = text_input(cx, "0.00");
    amount_input.update(cx, move |input, cx| {
        input.set_content(amount_value.clone(), cx);
        input.set_numeric(true, cx);
    });
    let reference_value = reference.to_string();
    let reference_input = text_input(cx, "Reference / note");
    reference_input.update(cx, move |input, cx| {
        input.set_content(reference_value.clone(), cx)
    });
    PaymentRow {
        payment_id,
        method,
        amount: amount_input,
        reference: reference_input,
        auto_amount,
        last_auto_value: auto_amount.then(|| amount.to_string()),
        method_focus: focus_handle(cx),
        remove_focus: focus_handle(cx),
    }
}

/// Oracle F6 — stale-prefill guard. The sale completion updates an item's
/// `default_selling_price` only when a line's rate differs **numerically** from
/// the item's current default. This helper mirrors that exact comparison so the
/// UI reports the same decision: a re-entered equivalent (`"140.00"` vs `"140"`)
/// is *not* a change, while a genuinely different rate is. A blank stored default
/// with a non-blank entered rate is a first-time default, so it is a change.
fn rate_is_explicit_change(entered: &str, current_default: Option<&str>) -> bool {
    let Ok(entered_value) = rust_decimal::Decimal::from_str_exact(entered.trim()) else {
        return false;
    };
    match current_default
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        Some(stored) => match rust_decimal::Decimal::from_str_exact(stored) {
            Ok(stored_value) => stored_value != entered_value,
            // An unparseable stored default cannot be trusted as a match.
            Err(_) => true,
        },
        None => true,
    }
}

/// `true` when a sale row's bill date falls inside an applied range. Bounds are
/// day-first text; a row with an unparseable date is excluded only when a bound
/// is actually set (mirroring the purchase SQL's NULL comparison).
fn sale_matches_date_range(bill_date: &str, from: Option<&str>, to: Option<&str>) -> bool {
    let from_key = from.and_then(date_key);
    let to_key = to.and_then(date_key);
    if from_key.is_none() && to_key.is_none() {
        return true;
    }
    let Some(key) = date_key(bill_date) else {
        return false;
    };
    from_key.map_or(true, |bound| key >= bound) && to_key.map_or(true, |bound| key <= bound)
}

fn date_key(text: &str) -> Option<(i32, u32, u32)> {
    date::parse_day_first(text)
        .ok()
        .map(|date| (date.year, date.month, date.day))
}

/// Replace each line item's raw UUID in a completion warning with its captured
/// item name, so the user sees names, never identifiers. Pure and testable.
fn name_line_uuids(text: &str, lines: &[(Uuid, String)]) -> String {
    let mut named = text.to_string();
    for (item_id, name) in lines {
        if name.trim().is_empty() {
            continue;
        }
        named = named.replace(&item_id.to_string(), name.trim());
    }
    named
}

/// Apply the identity fields for a brand-new raw session bill.
fn new_bill_snapshot(mut snapshot: Value, document_id: Uuid) -> Value {
    snapshot["document_id"] = json!(document_id.to_string());
    snapshot["typed"]["revision"] = json!(0);
    snapshot["typed"]["pending_command"] = Value::Null;
    snapshot["lines"] = json!([]);
    snapshot["edit"] = Value::Null;
    snapshot["completion"] = json!({
        "completed_revision": Value::Null,
        "frozen_summary": Value::Null,
        "pending_complete": Value::Null,
        "snapshot": Value::Null,
        "pricing_fingerprint": Value::Null,
    });
    snapshot
}

fn focus_field_for_price_error(field: &str) -> FocusField {
    match field {
        "Purchase Rate" | "Selling Price" => FocusField::Rate,
        "Quantity" => FocusField::Qty,
        "Item discount" => FocusField::Discount,
        _ => FocusField::Rate,
    }
}

// ---------------------------------------------------------------------------
// Snapshot helpers for the shared editor (sale-local, no GST fields)
// ---------------------------------------------------------------------------

const CLEARED_EDITOR_FIELDS: [&str; 4] = ["barcode", "item_name", "rate", "mrp"];

fn clear_line_form(snapshot: &mut Value) {
    let Some(line_form) = snapshot.get_mut("line_form").and_then(Value::as_object_mut) else {
        return;
    };
    for field in CLEARED_EDITOR_FIELDS {
        line_form.insert(field.to_string(), Value::String(String::new()));
    }
    line_form.insert("group".to_string(), Value::String(String::new()));
    line_form.insert("qty".to_string(), Value::String(String::new()));
    line_form.insert("discount_value".to_string(), Value::String("0".to_string()));
    line_form.insert("item_id".to_string(), Value::Null);
    line_form.insert(
        "identity_resolution".to_string(),
        Value::String("unresolved".to_string()),
    );
}

fn editor_has_content(snapshot: &Value) -> bool {
    let Some(line_form) = snapshot.get("line_form") else {
        return false;
    };
    if line_form
        .get("item_id")
        .is_some_and(|value| !value.is_null())
    {
        return true;
    }
    for field in CLEARED_EDITOR_FIELDS {
        if line_form
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
        {
            return true;
        }
    }
    let non_default = |key: &str, defaults: &[&str]| {
        line_form
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|text| !defaults.contains(&text))
    };
    non_default("qty", &["", "1"]) || non_default("discount_value", &["", "0", "0.00"])
}

fn edit_seq(snapshot: &Value) -> Option<u64> {
    snapshot
        .get("edit")
        .and_then(|edit| edit.get("seq"))
        .and_then(Value::as_u64)
}

fn set_edit_seq(snapshot: &mut Value, seq: Option<u64>) {
    snapshot["edit"] = match seq {
        Some(seq) => json!({ "seq": seq }),
        None => Value::Null,
    };
}

fn has_line(snapshot: &Value, seq: u64) -> bool {
    snapshot
        .get("lines")
        .and_then(Value::as_array)
        .is_some_and(|lines| {
            lines
                .iter()
                .any(|line| line.get("seq").and_then(Value::as_u64) == Some(seq))
        })
}

fn has_dangling_edit(snapshot: &Value) -> bool {
    edit_seq(snapshot).is_some_and(|seq| !has_line(snapshot, seq))
}

/// Keep a line's nullable catalog link consistent with how it was established.
fn normalize_identity(item_id: Option<Uuid>, identity: IdentityResolution) -> IdentityResolution {
    match (item_id, identity) {
        (Some(_), IdentityResolution::Unresolved | IdentityResolution::NewCatalogCandidate) => {
            IdentityResolution::ExplicitManual
        }
        (
            None,
            IdentityResolution::ExplicitManual
            | IdentityResolution::ExactBarcode
            | IdentityResolution::CreatedOnAdd,
        ) => IdentityResolution::Unresolved,
        (_, other) => other,
    }
}

pub struct SaleEntryView {
    customer: CustomerForm,
    customer_party_id: Option<Uuid>,
    customer_linked_name: Option<String>,
    /// Exact identity this form last saved or linked manually. While it equals
    /// the current fields the save button stays green and repeated clicks are
    /// idempotent. Editing an identity field clears it.
    customer_saved: Option<PartyIdentity>,
    /// The bill-date text this form auto-filled from the live clock, if the user
    /// has not edited it. `refresh_today_defaults` rolls the field forward only
    /// while the current text still equals this value.
    auto_bill_date: Option<String>,
    /// Read-only next-sale-number hint shown while the sale-number field is
    /// blank. Never written into the input; completion allocates separately.
    sale_number_preview: Option<String>,
    line_form: LineForm,
    lines: Vec<DraftLine>,
    next_seq: u64,
    edit_seq: Option<u64>,
    editor_backup: Option<EditorBackup>,
    payment_mode: PaymentMode,
    item_discount_mode: DiscountMode,
    bill_discount_mode: DiscountMode,
    bill_discount_value: Entity<TextInput>,
    freight: Entity<TextInput>,
    roundoff: Entity<TextInput>,
    search: Entity<TextInput>,
    search_from: Entity<TextInput>,
    search_to: Entity<TextInput>,
    search_range_from: Option<String>,
    search_range_to: Option<String>,
    search_today: String,
    search_scroll: ScrollHandle,
    /// Bounded pool of rows matching the current fragment and applied range.
    search_pool: Vec<SaleSearchResult>,
    /// Number of 50-row pages of `search_pool` currently shown.
    search_page: usize,
    search_results: Vec<SaleSearchResult>,
    search_has_more: bool,
    search_load_scheduled: bool,
    search_popup_clicked: bool,
    barcode_autofill_query: Option<String>,
    payments: Vec<PaymentRow>,
    payments_touched: bool,
    syncing_payment_defaults: bool,
    completed_revision: Option<i64>,
    frozen_completion: Option<FrozenCompletionSummary>,
    frozen_calculation: Option<SaleCalculationSnapshot>,
    frozen_pricing_fingerprint: Option<String>,
    pending_complete: Option<PendingComplete>,
    pending_negative_stock: Option<NegativeStockPrompt>,
    /// Fingerprint for which the user chose "Sell anyway".
    negative_stock_confirmed: Option<String>,
    pending_duplicate_number: Option<DuplicateNumberPrompt>,
    /// Fingerprint already retried once after a system-allocated duplicate.
    auto_duplicate_retried: Option<String>,
    database_path: PathBuf,
    retry_database_focus: FocusHandle,
    search_apply_focus: FocusHandle,
    search_today_focus: FocusHandle,
    search_all_dates_focus: FocusHandle,
    search_load_more_focus: FocusHandle,
    document_id: Uuid,
    typed_revision: i64,
    device_id: Uuid,
    device_display_name: String,
    device_registered: bool,
    pending_save: Option<PendingSave>,
    save_conflict: Option<SaveConflict>,
    pending_reopen: Option<SaleSearchResult>,
    pending_new_bill: bool,
    pending_duplicate_customer: Option<String>,
    /// Retained for the explicit duplicate-confirmation path. Exact catalog
    /// matches now link instead of prompting, so this is currently write-only.
    #[allow(dead_code)]
    customer_duplicate_confirmed: bool,
    loading_document: bool,
    payment_cash_focus: FocusHandle,
    payment_credit_focus: FocusHandle,
    item_discount_mode_focus: FocusHandle,
    bill_discount_mode_focus: FocusHandle,
    add_item_focus: FocusHandle,
    cancel_edit_focus: FocusHandle,
    clear_entry_focus: FocusHandle,
    final_save_focus: FocusHandle,
    negative_confirm_focus: FocusHandle,
    negative_cancel_focus: FocusHandle,
    duplicate_number_confirm_focus: FocusHandle,
    duplicate_number_cancel_focus: FocusHandle,
    customer_duplicate_confirm_focus: FocusHandle,
    customer_duplicate_cancel_focus: FocusHandle,
    add_payment_focus: FocusHandle,
    help_focus: FocusHandle,
    customer_details_focus: FocusHandle,
    customer_create_focus: FocusHandle,
    new_bill_focus: FocusHandle,
    new_bill_confirm_focus: FocusHandle,
    new_bill_cancel_focus: FocusHandle,
    reopen_focus: FocusHandle,
    reopen_cancel_focus: FocusHandle,
    customer_matches: Vec<catalog::PartySuggestion>,
    customer_highlight: usize,
    customer_error: Option<String>,
    item_matches: Vec<catalog::ItemSuggestion>,
    item_highlight: usize,
    item_error: Option<String>,
    status: String,
    status_kind: StatusKind,
    toast: Option<Toast>,
    toast_generation: u64,
    form_error: Option<String>,
    show_help: bool,
    show_customer_details: bool,
    build_note: String,
    local_store: Option<LocalStore>,
    search_error: Option<String>,
    search_checked: bool,
    result_focuses: Vec<FocusHandle>,
    draft_store: Option<DraftStore>,
    draft_revision: u64,
    autosave_enabled: bool,
    autosave_note: String,
    autosave_error: Option<String>,
    last_snapshot: Option<Value>,
    baseline_snapshot: Option<Value>,
}

impl SaleEntryView {
    pub fn new(
        build_note: String,
        database_path: PathBuf,
        local_store: Option<LocalStore>,
        draft_store: Option<DraftStore>,
        cx: &mut Context<Self>,
    ) -> Self {
        let has_store = draft_store.is_some();
        let line_form = LineForm {
            barcode: text_input(cx, "Scan barcode or type ISBN"),
            item_name: text_input(cx, "Item name"),
            qty: text_input(cx, "1"),
            rate: text_input(cx, "0.00"),
            discount_value: text_input(cx, "0"),
            item_id: None,
            identity: IdentityResolution::Unresolved,
            linked_name: None,
            linked_barcode: None,
            group: String::new(),
            mrp: String::new(),
            rate_prefilled_from: None,
        };
        line_form
            .discount_value
            .update(cx, |input, cx| input.set_content("0", cx));
        for numeric in [&line_form.qty, &line_form.rate, &line_form.discount_value] {
            enable_numeric(numeric, cx);
        }
        // Quantity starts as a real pristine default of 1.
        line_form.qty.update(cx, |input, cx| {
            input.set_content("1", cx);
            input.set_numeric_pristine_default(cx);
        });

        let customer = CustomerForm {
            sale_number: text_input(cx, "Auto if blank"),
            bill_date: text_input(cx, "dd/mm/yyyy"),
            customer_name: text_input(cx, "Walk-in / customer name"),
            contact: text_input(cx, "Phone"),
            gstin: {
                let gstin = text_input(cx, "GSTIN · 15 characters");
                gstin.update(cx, |input, cx| input.set_uppercase(true, cx));
                gstin
            },
            email: text_input(cx, "Optional email"),
            address: text_input(cx, "Customer address"),
        };
        let initial_today = local_store
            .as_ref()
            .and_then(|store| store.today_local_date().ok());
        if let Some(today) = &initial_today {
            customer.bill_date.update(cx, |input, cx| {
                input.set_content(today.clone(), cx);
            });
        }
        let initial_preview = local_store.as_ref().and_then(|store| {
            store
                .next_sale_number_preview(initial_today.as_deref().unwrap_or(""))
                .ok()
        });

        let bill_discount_value = text_input(cx, "0");
        bill_discount_value.update(cx, |input, cx| input.set_content("0", cx));
        let freight = text_input(cx, "0.00");
        freight.update(cx, |input, cx| input.set_content("0.00", cx));
        let roundoff = text_input(cx, "Auto (blank)");
        let search = text_input(cx, "Search bills by sale number or customer…");
        let search_from = text_input(cx, "dd/mm/yyyy");
        let search_to = text_input(cx, "dd/mm/yyyy");
        for numeric in [&bill_discount_value, &freight, &roundoff] {
            enable_numeric(numeric, cx);
        }

        let device_id = Uuid::new_v4();
        let device_display_name = format!("Device-{}", &device_id.to_string()[..8]);
        Self {
            customer,
            customer_party_id: None,
            customer_linked_name: None,
            customer_saved: None,
            auto_bill_date: initial_today,
            sale_number_preview: initial_preview,
            line_form,
            lines: Vec::new(),
            next_seq: 1,
            edit_seq: None,
            editor_backup: None,
            payment_mode: PaymentMode::Cash,
            item_discount_mode: DiscountMode::Percent,
            bill_discount_mode: DiscountMode::Percent,
            bill_discount_value,
            freight,
            roundoff,
            search,
            search_from,
            search_to,
            search_range_from: None,
            search_range_to: None,
            search_today: String::new(),
            search_scroll: ScrollHandle::new(),
            search_pool: Vec::new(),
            search_page: 1,
            search_results: Vec::new(),
            search_has_more: false,
            search_load_scheduled: false,
            search_popup_clicked: false,
            barcode_autofill_query: None,
            payments: Vec::new(),
            payments_touched: false,
            syncing_payment_defaults: false,
            completed_revision: None,
            frozen_completion: None,
            frozen_calculation: None,
            frozen_pricing_fingerprint: None,
            pending_complete: None,
            pending_negative_stock: None,
            negative_stock_confirmed: None,
            pending_duplicate_number: None,
            auto_duplicate_retried: None,
            database_path,
            retry_database_focus: focus_handle(cx),
            search_apply_focus: focus_handle(cx),
            search_today_focus: focus_handle(cx),
            search_all_dates_focus: focus_handle(cx),
            search_load_more_focus: focus_handle(cx),
            document_id: Uuid::new_v4(),
            typed_revision: 0,
            device_id,
            device_display_name,
            device_registered: false,
            pending_save: None,
            save_conflict: None,
            pending_reopen: None,
            pending_new_bill: false,
            pending_duplicate_customer: None,
            customer_duplicate_confirmed: false,
            loading_document: false,
            payment_cash_focus: focus_handle(cx),
            payment_credit_focus: focus_handle(cx),
            item_discount_mode_focus: focus_handle(cx),
            bill_discount_mode_focus: focus_handle(cx),
            add_item_focus: focus_handle(cx),
            cancel_edit_focus: focus_handle(cx),
            clear_entry_focus: focus_handle(cx),
            final_save_focus: focus_handle(cx),
            negative_confirm_focus: focus_handle(cx),
            negative_cancel_focus: focus_handle(cx),
            duplicate_number_confirm_focus: focus_handle(cx),
            duplicate_number_cancel_focus: focus_handle(cx),
            customer_duplicate_confirm_focus: focus_handle(cx),
            customer_duplicate_cancel_focus: focus_handle(cx),
            add_payment_focus: focus_handle(cx),
            help_focus: focus_handle(cx),
            customer_details_focus: focus_handle(cx),
            customer_create_focus: focus_handle(cx),
            new_bill_focus: focus_handle(cx),
            new_bill_confirm_focus: focus_handle(cx),
            new_bill_cancel_focus: focus_handle(cx),
            reopen_focus: focus_handle(cx),
            reopen_cancel_focus: focus_handle(cx),
            customer_matches: Vec::new(),
            customer_highlight: 0,
            customer_error: None,
            item_matches: Vec::new(),
            item_highlight: 0,
            item_error: None,
            status: "Session draft ready. Line amounts preview from the entered selling prices. Raw fields autosave locally; completion deducts stock and records customer payments. Full accounting, customer ledgers and remote sync are deferred.".to_string(),
            status_kind: StatusKind::Info,
            toast: None,
            toast_generation: 0,
            form_error: None,
            show_help: false,
            show_customer_details: true,
            build_note,
            local_store,
            search_error: None,
            search_checked: false,
            result_focuses: Vec::new(),
            draft_store,
            draft_revision: 0,
            autosave_enabled: has_store,
            autosave_note: if has_store {
                "Local sale draft store ready".to_string()
            } else {
                "Memory only — local sale draft store unavailable".to_string()
            },
            autosave_error: None,
            last_snapshot: None,
            baseline_snapshot: None,
        }
    }

    /// Load the previous local sale session snapshot, then start observing every
    /// raw field. Called after the entity exists.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        let loaded = self.draft_store.as_ref().map(|store| store.load(DRAFT_KEY));
        let mut save_defaults = false;
        match loaded {
            Some(Ok(Some((revision, value)))) => {
                self.restore_from_value(&value, cx);
                self.draft_revision = revision;
                let snapshot = self.build_snapshot(cx);
                self.last_snapshot = Some(snapshot.clone());
                self.baseline_snapshot = Some(snapshot);
                self.autosave_note = format!("Restored local sale draft revision {revision}");
                self.status = format!(
                    "Restored local sale session draft (revision {revision}). Nothing was posted."
                );
                self.status_kind = StatusKind::Info;
            }
            Some(Ok(None)) => {
                self.autosave_note = "New local sale session draft".to_string();
                save_defaults = true;
            }
            Some(Err(error)) => {
                self.autosave_enabled = false;
                self.autosave_error = Some(error.to_string());
                self.autosave_note = "Autosave paused after load error".to_string();
                self.status = format!(
                    "Could not load the local sale session draft: {error}. Inputs are still editable; autosave is paused."
                );
                self.status_kind = StatusKind::Warning;
            }
            None => {
                self.autosave_enabled = false;
                self.autosave_note = "Memory only — local sale draft store unavailable".to_string();
                self.status = "Local sale draft store unavailable; this session is memory-only. Inputs stay editable but will not survive a restart. Nothing was posted.".to_string();
                self.status_kind = StatusKind::Warning;
            }
        }

        self.install_observers(cx);
        self.refresh_sale_number_preview(cx);
        if save_defaults && self.autosave_enabled {
            self.autosave(cx);
        }
        if self.baseline_snapshot.is_none() {
            self.baseline_snapshot = Some(self.build_snapshot(cx));
        }
        self.initialize_search_range(cx);
        self.refresh_search(cx);
        cx.notify();
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.line_form.barcode.read(cx).handle());
    }

    fn initialize_search_range(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.local_store.as_ref() else {
            return;
        };
        let Ok(today) = store.today_local_date() else {
            return;
        };
        self.search_today = today.clone();
        self.search_range_from = Some(today.clone());
        self.search_range_to = Some(today.clone());
        self.search_from
            .update(cx, |input, cx| input.set_content(today.clone(), cx));
        self.search_to
            .update(cx, |input, cx| input.set_content(today, cx));
    }

    fn install_observers(&mut self, cx: &mut Context<Self>) {
        let mut entities = vec![
            self.customer.sale_number.clone(),
            self.customer.bill_date.clone(),
            self.customer.contact.clone(),
            self.customer.gstin.clone(),
            self.customer.email.clone(),
            self.customer.address.clone(),
            self.line_form.barcode.clone(),
            self.line_form.qty.clone(),
            self.line_form.discount_value.clone(),
            self.bill_discount_value.clone(),
            self.freight.clone(),
            self.roundoff.clone(),
        ];
        for entity in entities.drain(..) {
            cx.observe(&entity, |this, _, cx| {
                this.autosave(cx);
                cx.notify();
            })
            .detach();
        }

        // The bill date and sale number both drive the read-only next-invoice
        // hint. A bill-date change also decides whether midnight rollover may
        // still move the field: any value that differs from the auto-filled
        // text marks the date as user/stored and stops the roll.
        let bill_date = self.customer.bill_date.clone();
        cx.observe(&bill_date, |this, _, cx| {
            this.note_bill_date_changed(cx);
            this.refresh_sale_number_preview(cx);
            cx.notify();
        })
        .detach();
        let sale_number = self.customer.sale_number.clone();
        cx.observe(&sale_number, |this, _, cx| {
            this.refresh_sale_number_preview(cx);
            cx.notify();
        })
        .detach();

        // Customer name drives the party autocomplete and clears a stale link
        // the moment the text no longer matches the chosen party.
        let customer_name = self.customer.customer_name.clone();
        cx.observe(&customer_name, |this, _, cx| {
            this.refresh_customer_matches(cx);
            this.autosave(cx);
            cx.notify();
        })
        .detach();

        // Every identity-bearing customer field invalidates the green "saved"
        // state when it changes away from the saved snapshot. A second observer
        // is used (the generic autosave loop above cannot tell which field
        // fired) and unrelated edits never reach this path.
        for entity in [
            self.customer.customer_name.clone(),
            self.customer.contact.clone(),
            self.customer.gstin.clone(),
            self.customer.email.clone(),
            self.customer.address.clone(),
        ] {
            cx.observe(&entity, |this, _, cx| {
                this.clear_customer_saved_if_changed(cx);
            })
            .detach();
        }

        // Item name drives the item autocomplete and clears a stale catalog link
        // on free typing so two same-named items stay distinct.
        let item_name = self.line_form.item_name.clone();
        cx.observe(&item_name, |this, _, cx| {
            this.refresh_item_matches(cx);
            this.autosave(cx);
            cx.notify();
        })
        .detach();

        // Barcode is identity-bearing: editing it clears a stale link, exact
        // matches autofill, and anything else offers substring suggestions.
        let barcode = self.line_form.barcode.clone();
        cx.observe(&barcode, |this, _, cx| {
            this.clear_stale_item_link_if_barcode_changed(cx);
            this.autofill_line_from_barcode(cx);
            this.refresh_item_matches_from_barcode(cx);
            this.autosave(cx);
            cx.notify();
        })
        .detach();

        // Keep prefill provenance honest: editing the rate away from the value
        // the catalog supplied means the user chose this rate explicitly.
        let rate = self.line_form.rate.clone();
        cx.observe(&rate, |this, _, cx| {
            if !this.loading_document {
                if let Some(prefilled) = this.line_form.rate_prefilled_from.clone() {
                    let current = this.line_form.rate.read(cx).content().trim().to_string();
                    if current != prefilled.trim() {
                        this.line_form.rate_prefilled_from = None;
                    }
                }
            }
            this.autosave(cx);
            cx.notify();
        })
        .detach();

        let search = self.search.clone();
        cx.observe(&search, |this, _, cx| {
            this.refresh_search(cx);
            cx.notify();
        })
        .detach();

        let payment_ids: Vec<Uuid> = self.payments.iter().map(|row| row.payment_id).collect();
        for payment_id in payment_ids {
            self.observe_payment_row(payment_id, cx);
        }
    }

    fn observe_payment_row(&mut self, payment_id: Uuid, cx: &mut Context<Self>) {
        let Some(row) = self
            .payments
            .iter()
            .find(|row| row.payment_id == payment_id)
        else {
            return;
        };
        let amount = row.amount.clone();
        let reference = row.reference.clone();
        cx.observe(&amount, move |this, _, cx| {
            this.payment_amount_edited(payment_id, cx);
            this.autosave(cx);
            cx.notify();
        })
        .detach();
        cx.observe(&reference, move |this, _, cx| {
            this.payment_reference_edited(payment_id);
            this.autosave(cx);
            cx.notify();
        })
        .detach();
    }

    fn payment_amount_edited(&mut self, payment_id: Uuid, cx: &Context<Self>) {
        if self.loading_document || self.syncing_payment_defaults {
            return;
        }
        let changed = {
            let Some(row) = self
                .payments
                .iter_mut()
                .find(|row| row.payment_id == payment_id)
            else {
                return;
            };
            let content = row.amount.read(cx).content().to_string();
            if row.auto_amount && row.last_auto_value.as_deref() == Some(content.as_str()) {
                return;
            }
            row.auto_amount = false;
            row.last_auto_value = None;
            true
        };
        if changed {
            self.payments_touched = true;
            self.invalidate_pending_completion();
        }
    }

    fn payment_reference_edited(&mut self, _payment_id: Uuid) {
        if self.loading_document || self.syncing_payment_defaults {
            return;
        }
        self.payments_touched = true;
        self.invalidate_pending_completion();
    }

    fn invalidate_pending_completion(&mut self) {
        // Preserve a possibly committed command for crash recovery. Its payload
        // fingerprint decides reuse on the next explicit Complete click.
        self.pending_duplicate_number = None;
        self.pending_negative_stock = None;
        self.negative_stock_confirmed = None;
        self.auto_duplicate_retried = None;
    }

    /// Map the item editor's raw text onto the pricing API with a zero GST rate.
    fn form_line_amounts(&self, cx: &App) -> Result<LineAmounts, PriceError> {
        let rate = self.line_form.rate.read(cx).content().to_string();
        let qty_raw = self.line_form.qty.read(cx).content();
        let qty = effective_quantity(&qty_raw).to_string();
        let discount = self.line_form.discount_value.read(cx).content().to_string();
        pricing::line_amounts(&LineInput {
            vendor_rate: &rate,
            quantity: &qty,
            discount_kind: self.item_discount_mode.pricing_kind(),
            discount: &discount,
            gst: GstInput::Integrated("0"),
        })
    }

    fn form_preview(&self, cx: &App) -> PreviewAmounts {
        let rate = self.line_form.rate.read(cx).content().to_string();
        if rate.trim().is_empty() {
            return PreviewAmounts::Incomplete;
        }
        match self.form_line_amounts(cx) {
            Ok(amounts) => PreviewAmounts::Ready(amounts),
            Err(error) => PreviewAmounts::Invalid(error.to_string()),
        }
    }

    /// Bill totals from every saved line plus the current adjustments. A single
    /// invalid restored line blocks the total rather than silently dropping it.
    fn bill_preview(&self, cx: &App) -> BillPreview {
        if let Some(snapshot) = self.frozen_for_current(cx) {
            return self.frozen_bill_preview(snapshot);
        }
        let mut line_amounts = Vec::with_capacity(self.lines.len());
        for line in &self.lines {
            match draft_line_amounts(line) {
                Ok(amounts) => line_amounts.push(amounts),
                Err(error) => {
                    let display_number = self
                        .display_line_number(line.seq)
                        .unwrap_or(line.seq as usize);
                    return BillPreview::Invalid(format!("Line #{display_number} — {error}"));
                }
            }
        }
        let discount = self.bill_discount_value.read(cx).content().to_string();
        let freight = self.freight.read(cx).content().to_string();
        let roundoff = self.roundoff.read(cx).content().to_string();
        let adjustments = BillAdjustmentInput {
            discount_kind: self.bill_discount_mode.pricing_kind(),
            discount: &discount,
            freight: &freight,
            roundoff: &roundoff,
        };
        match pricing::bill_amounts(&line_amounts, &adjustments) {
            Ok(bill) => BillPreview::Ready(bill),
            Err(error) => BillPreview::Invalid(error.to_string()),
        }
    }

    /// A blank round-off field means automatic nearest-rupee rounding; any typed
    /// value, including zero, is a manual signed adjustment.
    fn roundoff_is_auto(&self, cx: &App) -> bool {
        self.roundoff.read(cx).content().trim().is_empty()
    }

    fn read_editor(&self, cx: &App) -> EditorValues {
        EditorValues {
            barcode: self.line_form.barcode.read(cx).content().to_string(),
            name: self
                .line_form
                .item_name
                .read(cx)
                .content()
                .trim()
                .to_string(),
            qty: effective_quantity(&self.line_form.qty.read(cx).content()).to_string(),
            rate: self.line_form.rate.read(cx).content().to_string(),
            discount_value: self.line_form.discount_value.read(cx).content().to_string(),
        }
    }

    fn validate_editor(&self, values: &EditorValues) -> Result<LineAmounts, EditorError> {
        if values.name.is_empty() {
            return Err(EditorError {
                field: FocusField::Name,
                message: "Item name is required.".to_string(),
            });
        }
        if !is_positive_decimal(&values.qty) {
            return Err(EditorError {
                field: FocusField::Qty,
                message: "Quantity must be a positive decimal number (for example 2 or 2.5)."
                    .to_string(),
            });
        }
        pricing::line_amounts(&LineInput {
            vendor_rate: &values.rate,
            quantity: &values.qty,
            discount_kind: self.item_discount_mode.pricing_kind(),
            discount: &values.discount_value,
            gst: GstInput::Integrated("0"),
        })
        .map_err(|error| EditorError {
            field: focus_field_for_price_error(error.field),
            message: error.to_string(),
        })
    }

    fn line_from_values(
        &self,
        seq: u64,
        values: &EditorValues,
        cx: &mut Context<Self>,
    ) -> DraftLine {
        DraftLine {
            seq,
            barcode: values.barcode.clone(),
            group: self.line_form.group.clone(),
            item_name: values.name.clone(),
            qty: values.qty.clone(),
            rate: values.rate.clone(),
            discount_mode: self.item_discount_mode,
            discount_value: values.discount_value.clone(),
            mrp: self.line_form.mrp.clone(),
            item_id: self.line_form.item_id,
            identity: normalize_identity(self.line_form.item_id, self.line_form.identity),
            prefilled_rate: self.line_form.rate_prefilled_from.clone(),
            remove_focus: focus_handle(cx),
        }
    }

    fn focus_field(&self, field: FocusField, window: &mut Window, cx: &App) {
        let handle = match field {
            FocusField::Barcode => self.line_form.barcode.read(cx).handle(),
            FocusField::Name => self.line_form.item_name.read(cx).handle(),
            FocusField::Qty => self.line_form.qty.read(cx).handle(),
            FocusField::Rate => self.line_form.rate.read(cx).handle(),
            FocusField::Discount => self.line_form.discount_value.read(cx).handle(),
            FocusField::Date => self.customer.bill_date.read(cx).handle(),
            FocusField::SaleNumber => self.customer.sale_number.read(cx).handle(),
        };
        window.focus(&handle);
    }

    fn ensure_result_focuses(&mut self, cx: &mut Context<Self>) {
        const MAX_KEYBOARD_ROWS: usize = 200;
        let target = self.search_results.len().min(MAX_KEYBOARD_ROWS);
        while self.result_focuses.len() < target {
            self.result_focuses.push(focus_handle(cx));
        }
        self.result_focuses.truncate(target);
    }

    // -----------------------------------------------------------------------
    // Saved-bill search (bounded pool + local paging; sale seam has no range)
    // -----------------------------------------------------------------------

    fn refresh_search(&mut self, cx: &mut Context<Self>) {
        self.search_page = 1;
        self.search_pool.clear();
        self.search_results.clear();
        self.result_focuses.clear();
        self.search_scroll.scroll_to_item(0);
        self.load_search_page(cx);
    }

    fn apply_search_range(&mut self, cx: &mut Context<Self>) {
        let from_raw = self.search_from.read(cx).content().trim().to_string();
        let to_raw = self.search_to.read(cx).content().trim().to_string();
        let from = match date::normalize(&from_raw) {
            Ok(value) => value,
            Err(error) => {
                self.search_error = Some(format!("From date: {error}"));
                self.search_checked = true;
                self.search_has_more = false;
                cx.notify();
                return;
            }
        };
        let to = match date::normalize(&to_raw) {
            Ok(value) => value,
            Err(error) => {
                self.search_error = Some(format!("To date: {error}"));
                self.search_checked = true;
                self.search_has_more = false;
                cx.notify();
                return;
            }
        };
        if let (Some(from_key), Some(to_key)) = (
            from.as_deref().and_then(date_key),
            to.as_deref().and_then(date_key),
        ) {
            if from_key > to_key {
                self.search_error =
                    Some("From date is after To date. Swap them or clear both.".to_string());
                self.search_checked = true;
                self.search_has_more = false;
                cx.notify();
                return;
            }
        }
        self.search_range_from = from;
        self.search_range_to = to;
        self.refresh_search(cx);
        cx.notify();
    }

    fn apply_search_today(&mut self, cx: &mut Context<Self>) {
        let today = self
            .local_store
            .as_ref()
            .and_then(|store| store.today_local_date().ok())
            .or_else(|| (!self.search_today.is_empty()).then(|| self.search_today.clone()));
        let Some(today) = today else {
            self.status = "Today's date is unavailable because the local inventory database could not be read.".to_string();
            self.status_kind = StatusKind::Warning;
            cx.notify();
            return;
        };
        self.search_today = today.clone();
        self.search_range_from = Some(today.clone());
        self.search_range_to = Some(today.clone());
        self.search_from
            .update(cx, |input, cx| input.set_content(today.clone(), cx));
        self.search_to
            .update(cx, |input, cx| input.set_content(today, cx));
        self.refresh_search(cx);
        cx.notify();
    }

    fn apply_search_all_dates(&mut self, cx: &mut Context<Self>) {
        self.search_range_from = None;
        self.search_range_to = None;
        self.search_from.update(cx, |input, cx| input.clear(cx));
        self.search_to.update(cx, |input, cx| input.clear(cx));
        self.refresh_search(cx);
        cx.notify();
    }

    /// Fetch one bounded pool of rows for the fragment, apply the date range
    /// locally, then show the first page. The sale search seam returns at most
    /// `MAX_SEARCH_LIMIT` rows and has no offset, so paging is client-side.
    fn load_search_page(&mut self, cx: &mut Context<Self>) {
        self.search_checked = true;
        let fragment = self.search.read(cx).content().trim().to_string();
        let result = self
            .local_store
            .as_ref()
            .map(|store| store.search_sale_documents(&fragment, BILL_SEARCH_POOL_LIMIT));
        match result {
            Some(Ok(rows)) => {
                self.search_pool = rows
                    .into_iter()
                    .filter(|row| {
                        sale_matches_date_range(
                            &row.bill_date,
                            self.search_range_from.as_deref(),
                            self.search_range_to.as_deref(),
                        )
                    })
                    .collect();
                self.search_error = None;
                self.apply_search_page(cx);
            }
            Some(Err(error)) => {
                self.search_pool.clear();
                self.search_results.clear();
                self.result_focuses.clear();
                self.search_error = Some(error.to_string());
                self.search_has_more = false;
            }
            None => {
                self.search_pool.clear();
                self.search_results.clear();
                self.result_focuses.clear();
                self.search_error =
                    Some("local inventory database unavailable in this session".to_string());
                self.search_has_more = false;
            }
        }
    }

    fn apply_search_page(&mut self, cx: &mut Context<Self>) {
        let wanted = self.search_page.saturating_mul(BILL_SEARCH_PAGE_SIZE);
        let take = wanted.min(self.search_pool.len());
        self.search_results = self.search_pool[..take].to_vec();
        self.search_has_more = self.search_pool.len() > take;
        self.ensure_result_focuses(cx);
    }

    fn load_more_search_results(&mut self, cx: &mut Context<Self>) {
        if !self.search_has_more {
            return;
        }
        self.search_page += 1;
        self.apply_search_page(cx);
        cx.notify();
    }

    fn search_scrolled(&mut self, cx: &mut Context<Self>) {
        if !self.search_has_more || self.search_load_scheduled {
            return;
        }
        self.search_load_scheduled = true;
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(40))
                .await;
            weak.update(cx, |this, cx| {
                this.search_load_scheduled = false;
                if !this.search_has_more || this.search_results.is_empty() {
                    return;
                }
                let bottom = this.search_scroll.bottom_item();
                if bottom + BILL_SEARCH_PREFETCH_ROWS >= this.search_results.len() {
                    this.load_more_search_results(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Customer (party) autocomplete + explicit Add-customer
    // -----------------------------------------------------------------------

    fn refresh_customer_matches(&mut self, cx: &mut Context<Self>) {
        if self.loading_document {
            return;
        }
        let query = self
            .customer
            .customer_name
            .read(cx)
            .content()
            .trim()
            .to_string();
        if let Some(linked) = self.customer_linked_name.clone() {
            if query != linked {
                self.customer_linked_name = None;
                self.customer_party_id = None;
                self.customer_saved = None;
            }
        }
        if query.is_empty() || self.customer_linked_name.is_some() {
            self.customer_matches.clear();
            self.customer_highlight = 0;
            self.customer_error = None;
            return;
        }
        let result = self
            .local_store
            .as_ref()
            .map(|store| store.search_purchase_parties(&query, SUGGESTION_LIMIT));
        match result {
            Some(Ok(matches)) => {
                let suggestions: Vec<catalog::PartySuggestion> = matches
                    .into_iter()
                    .map(|matched| catalog::PartySuggestion {
                        party_id: matched.party_id,
                        name: matched.name,
                        phone: matched.phone,
                        address: matched.address,
                        gstin: matched.gstin,
                        email: matched.email,
                    })
                    .collect();
                self.customer_matches = catalog::filter_parties(&query, &suggestions);
                self.customer_error = None;
            }
            Some(Err(error)) => {
                self.customer_matches.clear();
                self.customer_error = Some(error.to_string());
            }
            None => {
                self.customer_matches.clear();
                self.customer_error = None;
            }
        }
        self.customer_highlight = 0;
    }

    /// The current identity-bearing customer fields, trimmed. Used to decide
    /// whether a repeat save is a no-op and whether the green saved state is
    /// still valid.
    fn customer_identity(&self, cx: &App) -> PartyIdentity {
        let name = self.customer.customer_name.read(cx).content().to_string();
        let phone = self.customer.contact.read(cx).content().to_string();
        let gstin = self.customer.gstin.read(cx).content().to_string();
        let email = self.customer.email.read(cx).content().to_string();
        let address = self.customer.address.read(cx).content().to_string();
        PartyIdentity::from_parts(&name, &phone, &gstin, &email, &address)
    }

    /// Drop the green "saved" state the moment any identity-bearing field
    /// differs from the saved snapshot. Unrelated edits (sale number, bill
    /// date, line items) never reach this path.
    fn clear_customer_saved_if_changed(&mut self, cx: &mut Context<Self>) {
        let Some(saved) = self.customer_saved.clone() else {
            return;
        };
        if self.customer_identity(cx) != saved {
            self.customer_saved = None;
            cx.notify();
        }
    }

    fn select_customer(&mut self, index: usize, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(party) = self.customer_matches.get(index).cloned() else {
            return;
        };
        // Selecting a linked party is an explicit identity change; the green
        // saved state belongs to the previous form identity.
        self.customer_saved = None;
        self.customer_party_id = Some(party.party_id);
        self.customer_linked_name = Some(party.name.clone());
        self.customer
            .customer_name
            .update(cx, |input, cx| input.set_content(party.name.clone(), cx));
        self.customer
            .contact
            .update(cx, |input, cx| input.set_content(party.phone.clone(), cx));
        self.customer
            .gstin
            .update(cx, |input, cx| input.set_content(party.gstin.clone(), cx));
        self.customer
            .email
            .update(cx, |input, cx| input.set_content(party.email.clone(), cx));
        self.customer
            .address
            .update(cx, |input, cx| input.set_content(party.address.clone(), cx));
        self.customer_matches.clear();
        self.customer_highlight = 0;
        self.autosave(cx);
        cx.notify();
    }

    fn validate_customer_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use jainam_inventory::supplier_validation::{validate_contacts, ContactField};
        let result = validate_contacts(
            &self.customer.contact.read(cx).content(),
            &self.customer.gstin.read(cx).content(),
            &self.customer.email.read(cx).content(),
        );
        match result {
            Ok(contacts) => {
                let name = self
                    .customer
                    .customer_name
                    .read(cx)
                    .content()
                    .trim()
                    .to_owned();
                set_text(&self.customer.customer_name, name, cx);
                set_text(
                    &self.customer.contact,
                    contacts.phone.unwrap_or_default(),
                    cx,
                );
                set_text(&self.customer.gstin, contacts.gstin.unwrap_or_default(), cx);
                set_text(&self.customer.email, contacts.email.unwrap_or_default(), cx);
                true
            }
            Err(error) => {
                self.show_customer_details = true;
                self.form_error = Some(error.to_string());
                self.status = error.to_string();
                self.status_kind = StatusKind::Error;
                let input = match error.field {
                    ContactField::Phone => &self.customer.contact,
                    ContactField::Gstin => &self.customer.gstin,
                    ContactField::Email => &self.customer.email,
                };
                window.focus(&input.read(cx).handle());
                cx.notify();
                false
            }
        }
    }

    /// Explicit customer catalog create. Never called by autosave, typing or a
    /// draft save. It writes a party master row and links the exact new party.
    /// Walk-in sales never reach here; completion does not create customers.
    fn create_customer_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.validate_customer_fields(window, cx) {
            return;
        }
        let name = match catalog_party_name(&self.customer.customer_name.read(cx).content()) {
            Some(name) => name,
            None => {
                self.status = "Enter a customer name before saving a customer to the catalog. No customer was created.".to_string();
                self.status_kind = StatusKind::Warning;
                self.form_error = Some(self.status.clone());
                cx.notify();
                return;
            }
        };
        if self.local_store.is_none() {
            self.status = "Customer catalog unavailable: the local inventory database is not open in this session. No customer was created.".to_string();
            self.status_kind = StatusKind::Warning;
            self.form_error = Some(self.status.clone());
            cx.notify();
            return;
        }

        let address = optional_catalog_text(&self.customer.address.read(cx).content());
        let phone = optional_catalog_text(&self.customer.contact.read(cx).content());
        let gstin = optional_catalog_text(&self.customer.gstin.read(cx).content());
        let email = optional_catalog_text(&self.customer.email.read(cx).content());

        // An exact catalog match (same name AND whole contact set) is linked
        // rather than duplicated, and an unchanged repeat click on the green
        // button is a no-op. Same-name customers with different contact
        // details remain separate records and are still created.
        let existing = {
            let store = self
                .local_store
                .as_ref()
                .expect("local store checked above");
            store.search_purchase_parties(&name, 20)
        };
        let matches = match existing {
            Ok(matches) => matches,
            Err(error) => {
                self.status = format!(
                    "Could not check existing customer names: {error}. No customer was created; entered values were kept."
                );
                self.status_kind = StatusKind::Error;
                self.form_error = Some(self.status.clone());
                cx.notify();
                return;
            }
        };
        let same_name_count = matches
            .iter()
            .filter(|matched| same_party_name(&matched.name, &name))
            .count();
        let current_identity = PartyIdentity::from_parts(
            &name,
            phone.as_deref().unwrap_or(""),
            gstin.as_deref().unwrap_or(""),
            email.as_deref().unwrap_or(""),
            address.as_deref().unwrap_or(""),
        );
        match party_save_plan(
            self.customer_saved.as_ref(),
            &current_identity,
            &matches,
        ) {
            PartySavePlan::AlreadySaved => {
                self.customer_duplicate_confirmed = false;
                self.pending_duplicate_customer = None;
                self.form_error = None;
                self.status = format!(
                    "Customer \"{name}\" is already saved to the catalog and linked to this bill. No duplicate was created."
                );
                self.status_kind = StatusKind::Info;
                self.show_toast(
                    format!("Customer \"{name}\" is already saved · no duplicate created."),
                    StatusKind::Info,
                    cx,
                );
                self.autosave(cx);
                cx.notify();
                return;
            }
            PartySavePlan::LinkExisting { party_id } => {
                // Reuse the existing party instead of inserting a second row.
                self.customer_party_id = Some(party_id);
                self.customer_linked_name = Some(name.clone());
                self.customer_saved = Some(current_identity.clone());
                self.customer_duplicate_confirmed = false;
                self.pending_duplicate_customer = None;
                self.form_error = None;
                self.status = format!(
                    "Customer \"{name}\" already exists in the catalog (id {}); linked it to this bill instead of creating a duplicate.",
                    &party_id.to_string()[..8]
                );
                self.status_kind = StatusKind::Info;
                self.show_toast(
                    format!("Customer \"{name}\" already existed · linked to this bill."),
                    StatusKind::Info,
                    cx,
                );
                self.refresh_customer_matches(cx);
                self.autosave(cx);
                cx.notify();
                return;
            }
            PartySavePlan::Create => {}
        }

        let actor = AuditActor {
            user_id: None,
            device_id: self.device_registered.then_some(self.device_id),
        };
        let created = {
            let store = self
                .local_store
                .as_mut()
                .expect("local store checked above");
            store.create_party(
                &name,
                address.as_deref(),
                phone.as_deref(),
                gstin.as_deref(),
                email.as_deref(),
                actor,
            )
        };
        let created_id = match created {
            Ok(id) => id,
            Err(error) => {
                self.status = format!(
                    "Customer was not saved to the catalog: {error}. Entered contact fields were kept; the bill link was not changed."
                );
                self.status_kind = StatusKind::Error;
                self.form_error = Some(self.status.clone());
                cx.notify();
                return;
            }
        };
        self.customer_party_id = Some(created_id);
        self.customer_linked_name = Some(name.clone());
        self.customer_saved = Some(current_identity);
        self.customer_duplicate_confirmed = false;

        let searchable = {
            let store = self
                .local_store
                .as_ref()
                .expect("local store still available");
            store
                .search_purchase_parties(&name, 20)
                .map(|matches| matches.iter().any(|matched| matched.party_id == created_id))
        };
        let searchable_ok = matches!(&searchable, Ok(true));
        let search_note = match &searchable {
            Ok(true) => " It is now searchable and linked to this bill.".to_string(),
            Ok(false) => " The record was created but was not confirmed in customer search; reopen the search to check it.".to_string(),
            Err(error) => format!(
                " The record was created but searchability could not be confirmed: {error}."
            ),
        };
        let duplicate_note = if same_name_count > 0 {
            format!(
                " Warning: {same_name_count} existing customer(s) already use this name; a separate record was created and nothing was merged."
            )
        } else {
            String::new()
        };
        self.status = format!(
            "Saved customer \"{name}\" to the catalog (id {}).{duplicate_note}{search_note}",
            &created_id.to_string()[..8]
        );
        self.status_kind = if same_name_count > 0 || !searchable_ok {
            StatusKind::Warning
        } else {
            StatusKind::Info
        };
        let toast_kind = self.status_kind;
        self.show_toast(
            format!("Customer \"{name}\" saved to the catalog."),
            toast_kind,
            cx,
        );
        self.form_error = None;
        self.refresh_customer_matches(cx);
        self.autosave(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Item autocomplete + barcode autofill
    // -----------------------------------------------------------------------

    fn refresh_item_matches(&mut self, cx: &mut Context<Self>) {
        if self.loading_document {
            return;
        }
        let query = self
            .line_form
            .item_name
            .read(cx)
            .content()
            .trim()
            .to_string();
        if let Some(linked) = self.line_form.linked_name.clone() {
            if query != linked {
                self.line_form.linked_name = None;
                self.line_form.item_id = None;
                self.line_form.identity = IdentityResolution::Unresolved;
                self.line_form.linked_barcode = None;
                self.line_form.rate_prefilled_from = None;
            }
        }
        if query.is_empty() || self.line_form.linked_name.is_some() {
            self.item_matches.clear();
            self.item_highlight = 0;
            self.item_error = None;
            return;
        }
        self.refresh_item_matches_for_query(&query);
    }

    fn refresh_item_matches_for_query(&mut self, query: &str) {
        let mut catalog_suggestions: Vec<catalog::ItemSuggestion> = Vec::new();
        self.item_error = None;
        let catalog_result = self
            .local_store
            .as_ref()
            .map(|store| store.search_purchase_items(query, SUGGESTION_LIMIT));
        match catalog_result {
            Some(Ok(matches)) => {
                catalog_suggestions.extend(matches.into_iter().map(|matched| {
                    catalog::ItemSuggestion {
                        item_id: Some(matched.item_id),
                        name: matched.name,
                        barcode: matched.barcode,
                        hsn: matched.hsn_code,
                        group: matched.group_name,
                        custom_group: String::new(),
                        mrp: matched.default_mrp,
                        selling_price: matched.default_selling_price,
                        identity: IdentityResolution::ExplicitManual,
                        from_session: false,
                    }
                }));
            }
            Some(Err(error)) => {
                self.item_error = Some(error.to_string());
            }
            None => {}
        }

        let session = catalog::session_items(self.lines.iter().map(|line| catalog::SessionItem {
            item_id: line.item_id,
            name: line.item_name.clone(),
            barcode: line.barcode.clone(),
            hsn: String::new(),
            group: line.group.clone(),
            custom_group: String::new(),
            identity: line.identity,
        }));
        let session = catalog::dedupe_session_against_catalog(&catalog_suggestions, session);
        let mut suggestions = catalog_suggestions;
        suggestions.extend(session);
        self.item_matches = catalog::filter_items(query, &suggestions);
        self.item_highlight = 0;
    }

    fn refresh_item_matches_from_barcode(&mut self, cx: &mut Context<Self>) {
        if self.loading_document {
            return;
        }
        let clear = self.line_form.linked_barcode.is_some()
            || self.line_form.barcode.read(cx).content().trim().is_empty();
        if clear {
            self.item_matches.clear();
            self.item_highlight = 0;
            self.item_error = None;
            return;
        }
        let query = self.line_form.barcode.read(cx).content().trim().to_string();
        self.refresh_item_matches_for_query(&query);
    }

    fn clear_stale_item_link_if_barcode_changed(&mut self, cx: &Context<Self>) {
        if self.loading_document || self.line_form.item_id.is_none() {
            return;
        }
        let barcode = self.line_form.barcode.read(cx).content().to_string();
        if self.line_form.linked_barcode.as_deref().unwrap_or("") == barcode {
            return;
        }
        self.line_form.item_id = None;
        self.line_form.identity = IdentityResolution::Unresolved;
        self.line_form.linked_name = None;
        self.line_form.linked_barcode = None;
        self.line_form.rate_prefilled_from = None;
        self.status = "Barcode changed after selecting an item; the old catalog link was cleared. Select the intended item again.".to_string();
        self.status_kind = StatusKind::Info;
    }

    fn select_item(&mut self, index: usize, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.item_matches.get(index).cloned() else {
            return;
        };
        self.apply_item_suggestion(item, cx);
    }

    fn apply_item_suggestion(&mut self, item: catalog::ItemSuggestion, cx: &mut Context<Self>) {
        self.line_form.item_id = item.item_id;
        self.line_form.identity = normalize_identity(item.item_id, item.identity);
        self.line_form.linked_name = Some(item.name.clone());
        self.line_form.linked_barcode = Some(item.barcode.clone());
        self.line_form
            .item_name
            .update(cx, |input, cx| input.set_content(item.name.clone(), cx));
        self.line_form
            .barcode
            .update(cx, |input, cx| input.set_content(item.barcode.clone(), cx));
        self.line_form.group = item.group.clone();
        self.line_form.mrp = item.mrp.clone();

        // The selling price prefills from the item's stored default. A blank
        // default never clears a typed value, and provenance records exactly
        // which value was supplied so a later edit is detected.
        if !item.selling_price.trim().is_empty() {
            self.line_form.rate.update(cx, |input, cx| {
                input.set_content(item.selling_price.clone(), cx)
            });
            self.line_form.rate_prefilled_from = Some(item.selling_price.clone());
        } else {
            self.line_form.rate_prefilled_from = None;
        }

        self.item_matches.clear();
        self.item_highlight = 0;
        self.autosave(cx);
        cx.notify();
    }

    /// Exact barcode/ISBN lookup in the item catalog (bounded read narrowed to
    /// the single item whose stored barcode equals the text).
    fn catalog_item_by_barcode(&self, raw: &str) -> Option<catalog::ItemSuggestion> {
        let code = raw.trim();
        if code.is_empty() {
            return None;
        }
        let store = self.local_store.as_ref()?;
        let matches = store.search_purchase_items(code, SUGGESTION_LIMIT).ok()?;
        let suggestions: Vec<catalog::ItemSuggestion> = matches
            .into_iter()
            .map(|matched| catalog::ItemSuggestion {
                item_id: Some(matched.item_id),
                name: matched.name,
                barcode: matched.barcode,
                hsn: matched.hsn_code,
                group: matched.group_name,
                custom_group: String::new(),
                mrp: matched.default_mrp,
                selling_price: matched.default_selling_price,
                identity: IdentityResolution::ExplicitManual,
                from_session: false,
            })
            .collect();
        catalog::exact_barcode_match(code, &suggestions)
    }

    fn autofill_line_from_barcode(&mut self, cx: &mut Context<Self>) {
        if self.loading_document {
            return;
        }
        let query = self.line_form.barcode.read(cx).content().trim().to_string();
        if query.len() < 3
            || self.line_form.linked_barcode.as_deref() == Some(query.as_str())
            || self.barcode_autofill_query.as_deref() == Some(query.as_str())
        {
            return;
        }
        self.barcode_autofill_query = Some(query.clone());
        let Some(suggestion) = self.catalog_item_by_barcode(&query) else {
            return;
        };
        let prefilled_rate = !suggestion.selling_price.trim().is_empty();
        self.apply_item_suggestion(suggestion, cx);
        self.status = if prefilled_rate {
            "Barcode matched a stored item; name, group and MRP were filled and the selling price was prefilled from the item default. Quantity defaults to 1.".to_string()
        } else {
            "Barcode matched a stored item; name, group and MRP were filled. Enter the selling price; quantity defaults to 1.".to_string()
        };
        self.status_kind = StatusKind::Info;
        self.autosave(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Raw snapshot: restore / build / autosave
    // -----------------------------------------------------------------------

    fn restore_from_value(&mut self, value: &Value, cx: &mut Context<Self>) {
        let customer = value.get("customer").cloned().unwrap_or(Value::Null);
        let line_form = value.get("line_form").cloned().unwrap_or(Value::Null);
        let bill = value.get("bill").cloned().unwrap_or(Value::Null);
        let ui = value.get("ui").cloned().unwrap_or(Value::Null);

        if let Some(document_id) = value
            .get("document_id")
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok())
        {
            self.document_id = document_id;
        }
        if let Some(device_id) = value
            .get("device")
            .and_then(|device| device.get("id"))
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok())
        {
            self.device_id = device_id;
        }
        if let Some(name) = value
            .get("device")
            .and_then(|device| device.get("display_name"))
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
        {
            self.device_display_name = name.to_string();
        }
        self.device_registered = false;
        let typed = value.get("typed");
        self.typed_revision = typed
            .and_then(|typed| typed.get("revision"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        self.pending_save = typed
            .and_then(|typed| typed.get("pending_command"))
            .and_then(|command| {
                let command_id = command
                    .get("command_id")
                    .and_then(Value::as_str)
                    .and_then(|text| Uuid::parse_str(text).ok())?;
                let fingerprint = command
                    .get("fingerprint")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                Some(PendingSave {
                    command_id,
                    fingerprint,
                })
            });
        self.pending_new_bill = false;
        self.loading_document = false;
        self.save_conflict = None;
        self.pending_negative_stock = None;
        self.negative_stock_confirmed = None;
        self.pending_duplicate_number = None;
        self.auto_duplicate_retried = None;
        self.pending_duplicate_customer = None;
        self.customer_duplicate_confirmed = false;

        let completion = value.get("completion").cloned().unwrap_or(Value::Null);
        self.completed_revision = completion.get("completed_revision").and_then(Value::as_i64);
        self.frozen_completion = completion
            .get("frozen_summary")
            .filter(|summary| !summary.is_null())
            .map(|summary| FrozenCompletionSummary {
                revision: summary.get("revision").and_then(Value::as_i64).unwrap_or(0),
                completed_revision: summary
                    .get("completed_revision")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                total: str_at(summary, "total"),
                paid: str_at(summary, "paid"),
                balance: str_at(summary, "balance"),
                accounting_status: str_at(summary, "accounting_status"),
            });
        self.frozen_calculation = completion
            .get("snapshot")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok());
        self.frozen_pricing_fingerprint = completion
            .get("pricing_fingerprint")
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.pending_complete = completion
            .get("pending_complete")
            .filter(|pending| !pending.is_null())
            .and_then(|pending| {
                let command_id = pending
                    .get("command_id")
                    .and_then(Value::as_str)
                    .and_then(|text| Uuid::parse_str(text).ok())?;
                let fingerprint = str_at(pending, "fingerprint");
                Some(PendingComplete {
                    command_id,
                    fingerprint,
                    request: pending
                        .get("request")
                        .cloned()
                        .and_then(|value| serde_json::from_value(value).ok()),
                })
            });

        self.payments.clear();
        if let Some(payments) = value.get("payments").and_then(Value::as_array) {
            for payment in payments {
                let payment_id = payment
                    .get("payment_id")
                    .and_then(Value::as_str)
                    .and_then(|text| Uuid::parse_str(text).ok())
                    .unwrap_or_else(Uuid::new_v4);
                let method = PaymentMethod::from_key(&str_at(payment, "method"));
                let mut auto_amount = payment
                    .get("auto_amount")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if self.completed_revision.is_some() {
                    auto_amount = false;
                }
                self.payments.push(make_payment_row(
                    payment_id,
                    method,
                    &str_at(payment, "amount"),
                    &str_at(payment, "reference"),
                    auto_amount,
                    cx,
                ));
            }
        }
        self.payments_touched = value
            .get("payments_touched")
            .and_then(Value::as_bool)
            .unwrap_or(self.payments.is_empty());
        if self.completed_revision.is_some() {
            self.payments_touched = true;
        }

        self.payment_mode =
            PaymentMode::from_key(&str_at(&customer, "payment_mode")).unwrap_or(PaymentMode::Cash);
        self.item_discount_mode = DiscountMode::from_key(&str_at(&line_form, "discount_mode"))
            .unwrap_or(DiscountMode::Percent);
        self.bill_discount_mode = DiscountMode::from_key(&str_at(&bill, "discount_mode"))
            .unwrap_or(DiscountMode::Percent);
        self.show_help = ui
            .get("show_help")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.show_customer_details = ui
            .get("show_customer_details")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        self.customer_party_id = customer
            .get("party_id")
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok());
        self.customer_saved = None;
        set_text(
            &self.customer.sale_number,
            str_at(&customer, "sale_number"),
            cx,
        );
        let stored_bill_date = str_at(&customer, "bill_date");
        if !stored_bill_date.trim().is_empty() {
            // A restored draft keeps its stored date; never let midnight roll it.
            self.auto_bill_date = None;
            set_text(
                &self.customer.bill_date,
                date::display_for_raw(&stored_bill_date),
                cx,
            );
        }
        let customer_name = str_at(&customer, "customer_name");
        self.customer_linked_name = self
            .customer_party_id
            .map(|_| customer_name.clone())
            .filter(|name| !name.trim().is_empty());
        set_text(&self.customer.customer_name, customer_name, cx);
        set_text(&self.customer.contact, str_at(&customer, "contact"), cx);
        set_text(&self.customer.gstin, str_at(&customer, "gstin"), cx);
        set_text(&self.customer.email, str_at(&customer, "email"), cx);
        set_text(&self.customer.address, str_at(&customer, "address"), cx);

        set_text(&self.line_form.barcode, str_at(&line_form, "barcode"), cx);
        let editor_name = str_at(&line_form, "item_name");
        set_text(&self.line_form.item_name, editor_name.clone(), cx);
        set_text(&self.line_form.qty, str_at(&line_form, "qty"), cx);
        set_text(&self.line_form.rate, str_at(&line_form, "rate"), cx);
        set_text(
            &self.line_form.discount_value,
            str_at(&line_form, "discount_value"),
            cx,
        );
        self.line_form.group = str_at(&line_form, "group");
        self.line_form.mrp = str_at(&line_form, "mrp");
        self.line_form.item_id = line_form
            .get("item_id")
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok());
        self.line_form.identity = line_form
            .get("identity_resolution")
            .and_then(Value::as_str)
            .and_then(IdentityResolution::from_key)
            .unwrap_or(IdentityResolution::Unresolved);
        self.line_form.linked_name = self
            .line_form
            .item_id
            .map(|_| editor_name)
            .filter(|name| !name.trim().is_empty());
        self.line_form.linked_barcode = self
            .line_form
            .item_id
            .map(|_| str_at(&line_form, "barcode"));
        // A restored prefill is treated as unedited only when the stored rate
        // still matches the stored provenance note.
        self.line_form.rate_prefilled_from = line_form
            .get("rate_prefilled_from")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned);

        set_text(
            &self.bill_discount_value,
            str_at(&bill, "discount_value"),
            cx,
        );
        set_text(&self.freight, str_at(&bill, "freight"), cx);
        set_text(&self.roundoff, str_at(&bill, "roundoff"), cx);

        let mut restored_lines = Vec::new();
        if let Some(lines) = value.get("lines").and_then(Value::as_array) {
            for line_value in lines {
                let seq = line_value
                    .get("seq")
                    .and_then(Value::as_u64)
                    .unwrap_or(restored_lines.len() as u64 + 1);
                restored_lines.push(DraftLine {
                    seq,
                    barcode: str_at(line_value, "barcode"),
                    group: str_at(line_value, "group"),
                    item_name: str_at(line_value, "item_name"),
                    qty: str_at(line_value, "qty"),
                    rate: str_at(line_value, "rate"),
                    discount_mode: DiscountMode::from_key(&str_at(line_value, "discount_mode"))
                        .unwrap_or(DiscountMode::Percent),
                    discount_value: str_at(line_value, "discount_value"),
                    mrp: str_at(line_value, "mrp"),
                    item_id: line_value
                        .get("item_id")
                        .and_then(Value::as_str)
                        .and_then(|text| Uuid::parse_str(text).ok()),
                    identity: line_value
                        .get("identity_resolution")
                        .and_then(Value::as_str)
                        .and_then(IdentityResolution::from_key)
                        .unwrap_or(IdentityResolution::Unresolved),
                    prefilled_rate: line_value
                        .get("rate_prefilled_from")
                        .and_then(Value::as_str)
                        .filter(|text| !text.trim().is_empty())
                        .map(str::to_owned),
                    remove_focus: focus_handle(cx),
                });
            }
        }
        self.lines = restored_lines;
        let max_seq = self.lines.iter().map(|line| line.seq).max().unwrap_or(0);
        self.next_seq = value
            .get("next_seq")
            .and_then(Value::as_u64)
            .unwrap_or(max_seq + 1)
            .max(max_seq + 1);

        self.edit_seq = if has_dangling_edit(value) {
            None
        } else {
            edit_seq(value)
        };
        self.editor_backup = None;
        self.line_form.identity =
            normalize_identity(self.line_form.item_id, self.line_form.identity);
        self.lines = self
            .lines
            .drain(..)
            .map(|mut line| {
                line.identity = normalize_identity(line.item_id, line.identity);
                line
            })
            .collect();
    }

    fn build_snapshot(&self, cx: &App) -> Value {
        let customer = &self.customer;
        let line_form = &self.line_form;
        json!({
            "schema": 2,
            "draft_key": DRAFT_KEY,
            "note": "Raw sale UI inputs only. Amounts are previewed live from these values; stock and payments post only on completion.",
            "document_id": self.document_id.to_string(),
            "device": {
                "id": self.device_id.to_string(),
                "display_name": self.device_display_name,
            },
            "typed": {
                "revision": self.typed_revision,
                "pending_command": self.pending_save.as_ref().map(|pending| json!({
                    "command_id": pending.command_id.to_string(),
                    "fingerprint": pending.fingerprint,
                })),
            },
            "payments_touched": self.payments_touched,
            "payments": self.payments.iter().map(|payment| json!({
                "payment_id": payment.payment_id.to_string(),
                "method": payment.method.key(),
                "amount": payment.amount.read(cx).content().to_string(),
                "reference": payment.reference.read(cx).content().to_string(),
                "auto_amount": payment.auto_amount,
            })).collect::<Vec<_>>(),
            "completion": {
                "completed_revision": self.completed_revision,
                "snapshot": self.frozen_calculation,
                "pricing_fingerprint": self.frozen_pricing_fingerprint,
                "frozen_summary": self.frozen_completion.as_ref().map(|summary| json!({
                    "revision": summary.revision,
                    "completed_revision": summary.completed_revision,
                    "total": summary.total,
                    "paid": summary.paid,
                    "balance": summary.balance,
                    "accounting_status": summary.accounting_status,
                })),
                "pending_complete": self.pending_complete.as_ref().map(|pending| json!({
                    "command_id": pending.command_id.to_string(),
                    "fingerprint": pending.fingerprint,
                    "request": pending.request,
                })),
            },
            "customer": {
                "party_id": self.customer_party_id.map(|id| id.to_string()),
                "sale_number": customer.sale_number.read(cx).content().to_string(),
                "bill_date": customer.bill_date.read(cx).content().to_string(),
                "payment_mode": self.payment_mode.as_key(),
                "customer_name": customer.customer_name.read(cx).content().to_string(),
                "contact": customer.contact.read(cx).content().to_string(),
                "gstin": customer.gstin.read(cx).content().to_string(),
                "email": customer.email.read(cx).content().to_string(),
                "address": customer.address.read(cx).content().to_string(),
            },
            "line_form": {
                "barcode": line_form.barcode.read(cx).content().to_string(),
                "item_name": line_form.item_name.read(cx).content().to_string(),
                "qty": line_form.qty.read(cx).content().to_string(),
                "rate": line_form.rate.read(cx).content().to_string(),
                "discount_mode": self.item_discount_mode.as_key(),
                "discount_value": line_form.discount_value.read(cx).content().to_string(),
                "group": line_form.group,
                "mrp": line_form.mrp,
                "rate_prefilled_from": line_form.rate_prefilled_from,
                "item_id": line_form.item_id.map(|id| id.to_string()),
                "identity_resolution": line_form.identity.as_key(),
            },
            "lines": self.lines.iter().map(|line| json!({
                "seq": line.seq,
                "barcode": line.barcode,
                "group": line.group,
                "item_name": line.item_name,
                "qty": line.qty,
                "rate": line.rate,
                "discount_mode": line.discount_mode.as_key(),
                "discount_value": line.discount_value,
                "mrp": line.mrp,
                "rate_prefilled_from": line.prefilled_rate,
                "item_id": line.item_id.map(|id| id.to_string()),
                "identity_resolution": line.identity.as_key(),
            })).collect::<Vec<_>>(),
            "edit": self.edit_seq.map(|seq| json!({ "seq": seq })),
            "next_seq": self.next_seq,
            "bill": {
                "discount_mode": self.bill_discount_mode.as_key(),
                "discount_value": self.bill_discount_value.read(cx).content().to_string(),
                "freight": self.freight.read(cx).content().to_string(),
                "roundoff": self.roundoff.read(cx).content().to_string(),
            },
            "ui": {
                "show_help": self.show_help,
                "show_customer_details": self.show_customer_details,
            }
        })
    }

    fn autosave(&mut self, cx: &mut Context<Self>) {
        if !should_autosave(self.loading_document, self.autosave_enabled) {
            return;
        }
        let snapshot = self.build_snapshot(cx);
        if self.last_snapshot.as_ref() == Some(&snapshot) {
            return;
        }
        if self.draft_store.is_none() {
            self.autosave_note = "Memory only — local sale draft store unavailable".to_string();
            return;
        }
        self.persist_snapshot(snapshot);
    }

    fn persist_snapshot(&mut self, snapshot: Value) -> bool {
        if self.draft_store.is_none() {
            self.autosave_note = "Memory only — local sale draft store unavailable".to_string();
            return false;
        }
        let store = self
            .draft_store
            .as_mut()
            .expect("draft store checked above");
        match store.save(DRAFT_KEY, self.draft_revision, &snapshot) {
            Ok(revision) => {
                self.draft_revision = revision;
                self.last_snapshot = Some(snapshot);
                self.autosave_error = None;
                self.autosave_note = format!("Autosaved locally · revision {revision}");
                true
            }
            Err(error) => {
                let message = error.to_string();
                self.autosave_note = "Autosave failed".to_string();
                self.autosave_error = Some(message.clone());
                if matches!(error, DraftError::Conflict { .. }) {
                    self.autosave_enabled = false;
                    self.status = format!(
                        "Autosave paused: {message}. Your entered values remain; no newer draft was overwritten."
                    );
                } else {
                    self.status = format!(
                        "Local autosave failed: {message}. Your entered values remain in this window."
                    );
                }
                self.status_kind = StatusKind::Warning;
                false
            }
        }
    }

    fn staged_commit_snapshot(&self, cx: &App) -> Value {
        let mut snapshot = self.build_snapshot(cx);
        clear_line_form(&mut snapshot);
        set_edit_seq(&mut snapshot, None);
        snapshot
    }

    fn reset_editor_inputs(&mut self, cx: &mut Context<Self>) {
        self.line_form.item_id = None;
        self.line_form.identity = IdentityResolution::Unresolved;
        self.line_form.linked_name = None;
        self.line_form.linked_barcode = None;
        self.line_form.group.clear();
        self.line_form.mrp.clear();
        self.line_form.rate_prefilled_from = None;
        self.line_form
            .barcode
            .update(cx, |input, cx| input.clear(cx));
        self.line_form
            .item_name
            .update(cx, |input, cx| input.clear(cx));
        self.line_form.rate.update(cx, |input, cx| input.clear(cx));
        self.line_form.qty.update(cx, |input, cx| {
            input.set_content("1", cx);
            input.set_numeric_pristine_default(cx);
        });
        self.line_form
            .discount_value
            .update(cx, |input, cx| input.set_content("0", cx));
    }

    fn reset_payment_state_for_new_bill(&mut self, _cx: &mut Context<Self>) {
        self.payments.clear();
        self.payments_touched = false;
        self.syncing_payment_defaults = false;
        self.completed_revision = None;
        self.frozen_completion = None;
        self.pending_complete = None;
        self.pending_negative_stock = None;
        self.negative_stock_confirmed = None;
        self.pending_duplicate_number = None;
        self.auto_duplicate_retried = None;
        self.frozen_calculation = None;
        self.frozen_pricing_fingerprint = None;
    }

    // -----------------------------------------------------------------------
    // Payments
    // -----------------------------------------------------------------------

    fn set_payment_mode(&mut self, mode: PaymentMode, cx: &mut Context<Self>) {
        if mode == self.payment_mode {
            return;
        }
        // The payment set is entirely user-managed: switching modes never adds
        // or removes rows.
        self.payment_mode = mode;
        self.invalidate_pending_completion();
        self.autosave(cx);
        cx.notify();
    }

    fn add_payment_row(&mut self, cx: &mut Context<Self>) {
        let row = new_payment_row(PaymentMethod::Bank, "", "", false, cx);
        let payment_id = row.payment_id;
        self.payments.push(row);
        self.observe_payment_row(payment_id, cx);
        self.payments_touched = true;
        self.invalidate_pending_completion();
        self.autosave(cx);
        cx.notify();
    }

    fn cycle_payment_method(&mut self, payment_id: Uuid, cx: &mut Context<Self>) {
        let Some(row) = self
            .payments
            .iter_mut()
            .find(|row| row.payment_id == payment_id)
        else {
            return;
        };
        row.method = row.method.next();
        row.auto_amount = false;
        row.last_auto_value = None;
        self.payments_touched = true;
        self.invalidate_pending_completion();
        self.autosave(cx);
        cx.notify();
    }

    fn remove_payment_row(&mut self, payment_id: Uuid, cx: &mut Context<Self>) {
        let before = self.payments.len();
        self.payments.retain(|row| row.payment_id != payment_id);
        if self.payments.len() == before {
            return;
        }
        self.payments_touched = true;
        self.invalidate_pending_completion();
        self.autosave(cx);
        cx.notify();
    }

    fn read_payment_values(&self, cx: &App) -> Vec<PaymentValue> {
        self.payments
            .iter()
            .filter(|row| {
                !(row.auto_amount
                    && self.current_total(cx) == Some(rust_decimal::Decimal::ZERO)
                    && row
                        .amount
                        .read(cx)
                        .content()
                        .parse::<rust_decimal::Decimal>()
                        .ok()
                        == Some(rust_decimal::Decimal::ZERO))
            })
            .map(|row| PaymentValue {
                payment_id: row.payment_id,
                method: row.method,
                amount: row.amount.read(cx).content().to_string(),
                reference: row.reference.read(cx).content().to_string(),
            })
            .collect()
    }

    fn current_total(&self, cx: &App) -> Option<rust_decimal::Decimal> {
        if self.lines.is_empty() {
            return None;
        }
        match self.bill_preview(cx) {
            BillPreview::Ready(bill) => Some(bill.payable),
            BillPreview::Invalid(_) => None,
        }
    }

    fn validate_current_payments(&self, cx: &App) -> PaymentSetValidation {
        validate_payment_set(&self.read_payment_values(cx), self.current_total(cx))
    }

    fn sync_default_payment_amounts(&mut self, cx: &mut Context<Self>) {
        if self.loading_document {
            return;
        }
        let desired = if self.lines.is_empty() {
            Some(String::new())
        } else {
            match self.bill_preview(cx) {
                BillPreview::Ready(bill) => Some(format!("{:.2}", bill.payable)),
                BillPreview::Invalid(_) => None,
            }
        };
        let Some(desired) = desired else {
            return;
        };
        let mut changed = false;
        self.syncing_payment_defaults = true;
        for row in &mut self.payments {
            if !row.auto_amount {
                continue;
            }
            let current = row.amount.read(cx).content().to_string();
            if current != desired {
                row.amount.update(cx, |input, cx| {
                    input.set_content(desired.clone(), cx);
                });
                row.last_auto_value = Some(desired.clone());
                changed = true;
            } else if row.last_auto_value.as_deref() != Some(desired.as_str()) {
                row.last_auto_value = Some(desired.clone());
            }
        }
        self.syncing_payment_defaults = false;
        if changed {
            self.autosave(cx);
        }
    }

    fn restore_backup(&mut self, cx: &mut Context<Self>) {
        if let Some(backup) = self.editor_backup.take() {
            self.item_discount_mode = backup.discount_mode;
        } else {
            self.item_discount_mode = DiscountMode::Percent;
        }
        // Nothing else carries mode state on the sale editor.
        let _ = cx;
    }

    fn show_toast(
        &mut self,
        message: impl Into<SharedString>,
        kind: StatusKind,
        cx: &mut Context<Self>,
    ) {
        self.toast_generation = self.toast_generation.wrapping_add(1);
        let generation = self.toast_generation;
        self.toast = Some(Toast {
            message: message.into(),
            kind,
            generation,
        });
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            weak.update(cx, |this, cx| {
                if this
                    .toast
                    .as_ref()
                    .is_some_and(|toast| toast.generation == generation)
                {
                    this.toast = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn working_draft_dirty(&self, cx: &App) -> bool {
        match &self.baseline_snapshot {
            Some(baseline) => baseline != &self.build_snapshot(cx),
            None => false,
        }
    }

    fn today_text(&self) -> String {
        self.local_store
            .as_ref()
            .and_then(|store| store.today_local_date().ok())
            .unwrap_or_default()
    }

    /// Refresh the read-only next-sale-number hint from the live database.
    ///
    /// The hint is shown only while the sale-number field is blank; a typed
    /// number hides it. A preview failure hides the hint quietly because the
    /// field stays usable and completion performs its own allocation. The value
    /// is never written into the input, so showing it never consumes the
    /// sequence.
    fn refresh_sale_number_preview(&mut self, cx: &Context<Self>) {
        let typed = self.customer.sale_number.read(cx).content();
        if !typed.trim().is_empty() {
            self.sale_number_preview = None;
            return;
        }
        let Some(store) = self.local_store.as_ref() else {
            self.sale_number_preview = None;
            return;
        };
        let bill_date = self
            .customer
            .bill_date
            .read(cx)
            .content()
            .trim()
            .to_string();
        // `next_sale_number_preview` treats a blank/unparseable bill date as
        // the current UTC fiscal year, matching completion's fallback.
        self.sale_number_preview = store.next_sale_number_preview(&bill_date).ok();
    }

    /// A user edit (or a stored document date) that no longer matches the
    /// auto-filled value clears the rollover marker so midnight never overwrites
    /// a deliberate date.
    fn note_bill_date_changed(&mut self, cx: &Context<Self>) {
        let current = self
            .customer
            .bill_date
            .read(cx)
            .content()
            .trim()
            .to_string();
        if self.auto_bill_date.as_deref() != Some(current.as_str()) {
            self.auto_bill_date = None;
        }
    }

    /// Roll the auto-filled bill date and the untouched saved-sale search range
    /// forward to the live business day. Loaded/restored documents keep their
    /// stored date because their marker is cleared on load. Called by the shell
    /// whenever the Sale page is activated, and safe to call at any time.
    pub fn refresh_today_defaults(&mut self, cx: &mut Context<Self>) {
        let today = self
            .local_store
            .as_ref()
            .and_then(|store| store.today_local_date().ok());
        self.roll_auto_bill_date(today.as_deref(), cx);
        self.refresh_sale_number_preview(cx);
        self.roll_auto_search_range(today.as_deref(), cx);
        cx.notify();
    }

    fn roll_auto_bill_date(&mut self, today: Option<&str>, cx: &mut Context<Self>) {
        let Some(auto) = self.auto_bill_date.clone() else {
            return;
        };
        let current = self
            .customer
            .bill_date
            .read(cx)
            .content()
            .trim()
            .to_string();
        if current != auto {
            self.auto_bill_date = None;
            return;
        }
        let Some(today) = today else {
            return;
        };
        if today != auto {
            self.auto_bill_date = Some(today.to_string());
            self.customer
                .bill_date
                .update(cx, |input, cx| input.set_content(today.to_string(), cx));
        }
    }

    /// Saved-sale search defaults to today at install. If the user has not
    /// touched that range (both bounds still equal the cached `search_today`),
    /// move it to the current day so an overnight session does not keep showing
    /// yesterday. A user-set range is never changed.
    fn roll_auto_search_range(&mut self, today: Option<&str>, cx: &mut Context<Self>) {
        let Some(today) = today else {
            return;
        };
        if self.search_today.is_empty() || self.search_today == today {
            return;
        }
        let range_is_auto = self.search_range_from.as_deref() == Some(self.search_today.as_str())
            && self.search_range_to.as_deref() == Some(self.search_today.as_str());
        let fields_are_auto = self.search_from.read(cx).content().trim() == self.search_today
            && self.search_to.read(cx).content().trim() == self.search_today;
        if !range_is_auto || !fields_are_auto {
            return;
        }
        self.search_today = today.to_string();
        self.search_range_from = Some(today.to_string());
        self.search_range_to = Some(today.to_string());
        self.search_from
            .update(cx, |input, cx| input.set_content(today.to_string(), cx));
        self.search_to
            .update(cx, |input, cx| input.set_content(today.to_string(), cx));
        self.refresh_search(cx);
    }

    fn normalize_bill_date(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let raw = self.customer.bill_date.read(cx).content().to_string();
        match date::normalize(&raw) {
            Ok(None) => Ok(()),
            Ok(Some(text)) => {
                if text != raw {
                    self.customer
                        .bill_date
                        .update(cx, |input, cx| input.set_content(text, cx));
                }
                Ok(())
            }
            Err(error) => Err(format!("Bill date: {error}")),
        }
    }

    fn commit_block_reason(&self) -> Option<String> {
        if let Some(conflict) = &self.save_conflict {
            return Some(format!(
                "Add/Update is paused: saved bill {} changed to revision {} while this window expected revision {}. Nothing was created or overwritten. Reopen the latest revision to review it; entered values remain here.",
                conflict.document_id, conflict.current_revision, conflict.expected_revision
            ));
        }
        if !add_is_durable(
            self.autosave_enabled,
            self.draft_store.is_some(),
            self.save_conflict.is_some(),
        ) {
            let detail = self.autosave_error.clone().unwrap_or_else(|| {
                if self.draft_store.is_none() {
                    "the local sale session draft store is unavailable".to_string()
                } else {
                    "local autosave is paused".to_string()
                }
            });
            return Some(format!(
                "Add/Update is paused because the local sale session draft is not durable: {detail}. Entered values remain in this window. No stock was posted."
            ));
        }
        None
    }

    // -----------------------------------------------------------------------
    // Line editor actions
    // -----------------------------------------------------------------------

    /// Positional number shown in the line table (top row = 1).
    ///
    /// `seq` is the stable persistence identity used by drafts and sync, so it
    /// keeps climbing as rows are added and removed. The operator should instead
    /// see a compact 1..n list that matches the rows currently on screen.
    fn display_line_number(&self, seq: u64) -> Option<usize> {
        self.lines
            .iter()
            .rev()
            .position(|line| line.seq == seq)
            .map(|index| index + 1)
    }

    fn remove_line(&mut self, seq: u64, cx: &mut Context<Self>) {
        let display_number = self.display_line_number(seq).unwrap_or(seq as usize);
        if self.edit_seq == Some(seq) {
            self.edit_seq = None;
            self.editor_backup = None;
            self.reset_editor_inputs(cx);
        }
        self.lines.retain(|line| line.seq != seq);
        self.autosave(cx);
        self.status = format!(
            "Removed line #{display_number} from the session draft. No stock was posted."
        );
        self.status_kind = StatusKind::Info;
        cx.notify();
    }

    fn begin_edit(
        &mut self,
        seq: u64,
        field: EditField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(current) = self.edit_seq {
            if current == seq {
                self.focus_edit_field(field, window, cx);
                return;
            }
            self.form_error =
                Some("Finish Update row or Cancel edit before editing another line.".to_string());
            self.status = "Another line is already being edited. Use Update row to save it or Cancel edit to discard those changes before editing a different line.".to_string();
            self.status_kind = StatusKind::Warning;
            window.focus(&self.add_item_focus.clone());
            cx.notify();
            return;
        }
        if editor_has_content(&self.build_snapshot(cx)) {
            self.form_error =
                Some("Add or clear the pending item before editing a saved line.".to_string());
            self.status = "The item editor still holds an unadded item. Press Add item to keep it, or Clear entry to discard it, then click the saved row again.".to_string();
            self.status_kind = StatusKind::Warning;
            window.focus(&self.add_item_focus.clone());
            cx.notify();
            return;
        }

        let Some(line) = self.lines.iter().find(|line| line.seq == seq).cloned() else {
            return;
        };
        self.editor_backup = Some(EditorBackup {
            discount_mode: self.item_discount_mode,
        });
        self.edit_seq = Some(seq);
        self.item_discount_mode = line.discount_mode;
        self.line_form.item_id = line.item_id;
        self.line_form.identity = line.identity;
        self.line_form.linked_name = line
            .item_id
            .map(|_| line.item_name.clone())
            .filter(|name| !name.trim().is_empty());
        self.line_form.linked_barcode = line.item_id.map(|_| line.barcode.clone());
        self.line_form.group = line.group.clone();
        self.line_form.mrp = line.mrp.clone();
        self.line_form.rate_prefilled_from = line.prefilled_rate.clone();

        for (entity, value) in [
            (&self.line_form.barcode, line.barcode.clone()),
            (&self.line_form.item_name, line.item_name.clone()),
            (&self.line_form.qty, line.qty.clone()),
            (&self.line_form.rate, line.rate.clone()),
            (&self.line_form.discount_value, line.discount_value.clone()),
        ] {
            entity.update(cx, |input, cx| input.set_content(value, cx));
        }

        self.form_error = None;
        let display_number = self.display_line_number(seq).unwrap_or(seq as usize);
        self.status = format!(
            "Editing line #{display_number}. Use Update row to replace it, or Cancel edit to keep the original."
        );
        self.status_kind = StatusKind::Info;
        self.focus_edit_field(field, window, cx);
        self.autosave(cx);
        cx.notify();
    }

    fn focus_edit_field(&self, field: EditField, window: &mut Window, cx: &App) {
        let focus = match field {
            EditField::Barcode => FocusField::Barcode,
            EditField::Name => FocusField::Name,
            EditField::Qty => FocusField::Qty,
            EditField::Rate => FocusField::Rate,
            EditField::Discount => FocusField::Discount,
        };
        self.focus_field(focus, window, cx);
    }

    fn cancel_edit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_seq.is_none() {
            return;
        }
        self.edit_seq = None;
        self.reset_editor_inputs(cx);
        self.restore_backup(cx);
        self.form_error = None;
        self.autosave(cx);
        self.status = "Cancelled the row edit. The original saved line is unchanged.".to_string();
        self.status_kind = StatusKind::Info;
        cx.notify();
    }

    fn clear_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_seq.is_some() {
            self.cancel_edit(window, cx);
            return;
        }
        self.reset_editor_inputs(cx);
        self.autosave(cx);
        self.status = "Cleared the pending item entry. Saved lines are unchanged.".to_string();
        self.status_kind = StatusKind::Info;
        cx.notify();
    }

    fn commit_row_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(seq) = self.edit_seq else {
            return;
        };
        if let Some(reason) = self.commit_block_reason() {
            self.status = reason.clone();
            self.status_kind = StatusKind::Warning;
            self.form_error = Some(reason);
            cx.notify();
            return;
        }
        self.clear_stale_item_link_if_barcode_changed(cx);
        let mut values = self.read_editor(cx);
        let amounts = match self.validate_editor(&values) {
            Ok(amounts) => amounts,
            Err(error) => {
                let (field, message) = (error.field, error.message);
                self.form_error = Some(message.clone());
                let display_number = self.display_line_number(seq).unwrap_or(seq as usize);
                self.status = format!("Cannot update line #{display_number}: {message}");
                self.status_kind = StatusKind::Error;
                self.focus_field(field, window, cx);
                cx.notify();
                return;
            }
        };

        // A renamed row keeps its link; only a barcode change clears it. When
        // the row is unlinked but its barcode exactly matches a stored item,
        // re-link to that master (the same outcome a suggestion pick produces).
        let mut relinked_note = String::new();
        if self.line_form.item_id.is_none() {
            if let Some(item) = self.catalog_item_by_barcode(&values.barcode) {
                if let Some(item_id) = item.item_id {
                    self.line_form.item_id = item.item_id;
                    self.line_form.identity = IdentityResolution::ExactBarcode;
                    self.line_form.linked_name = Some(item.name.clone());
                    self.line_form.linked_barcode = Some(item.barcode.clone());
                    set_text(&self.line_form.item_name, item.name.clone(), cx);
                    set_text(&self.line_form.barcode, item.barcode.clone(), cx);
                    values.name = item.name.clone();
                    values.barcode = item.barcode.clone();
                    relinked_note = format!(
                        " Relinked to catalog item {} by barcode; the item name follows the master.",
                        &item_id.to_string()[..8]
                    );
                }
            }
        }

        let updated = self.line_from_values(seq, &values, cx);
        let warnings = self.line_warnings(&updated);
        let index = self.lines.iter().position(|line| line.seq == seq);
        let Some(index) = index else {
            return;
        };
        let original = self.lines[index].clone();
        self.lines[index] = updated;

        let candidate = self.staged_commit_snapshot(cx);
        let saved = add_can_persist(self.autosave_enabled, self.draft_store.is_some())
            && self.persist_snapshot(candidate);

        if saved {
            self.edit_seq = None;
            self.editor_backup = None;
            self.reset_editor_inputs(cx);
            self.form_error = None;
            let display_number = self.display_line_number(seq).unwrap_or(seq as usize);
            self.status = format!(
                "Updated line #{display_number}: {}, saved in one draft write.{warnings}{relinked_note} No stock was posted.",
                pricing::currency(amounts.total)
            );
            self.status_kind = if warnings.is_empty() {
                StatusKind::Info
            } else {
                StatusKind::Warning
            };
            window.focus(&self.line_form.barcode.read(cx).handle());
        } else {
            self.lines[index] = original;
            let detail = self
                .autosave_error
                .clone()
                .unwrap_or_else(|| "local sale draft store unavailable".to_string());
            let display_number = self.display_line_number(seq).unwrap_or(seq as usize);
            self.form_error =
                Some(format!("Line #{display_number} was not updated: {detail}"));
            self.status = format!(
                "Line #{display_number} was not updated: the local save failed ({detail}). The original line and your edits are both retained; nothing was posted."
            );
            self.status_kind = StatusKind::Warning;
        }
        cx.notify();
    }

    fn add_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_seq.is_some() {
            self.commit_row_update(window, cx);
            return;
        }
        if let Some(reason) = self.commit_block_reason() {
            self.status = reason.clone();
            self.status_kind = StatusKind::Warning;
            self.form_error = Some(reason);
            cx.notify();
            return;
        }
        self.clear_stale_item_link_if_barcode_changed(cx);
        let values = self.read_editor(cx);
        let amounts = match self.validate_editor(&values) {
            Ok(amounts) => amounts,
            Err(error) => {
                let (field, message) = (error.field, error.message);
                self.form_error = Some(message.clone());
                self.status = format!("Cannot add item: {message} Entered values were kept.");
                self.status_kind = StatusKind::Error;
                self.focus_field(field, window, cx);
                cx.notify();
                return;
            }
        };

        let seq = self.next_seq;
        let line = self.line_from_values(seq, &values, cx);
        let warnings = self.line_warnings(&line);
        self.lines.push(line);
        self.next_seq += 1;
        self.form_error = None;

        let candidate = self.staged_commit_snapshot(cx);
        let saved = add_can_persist(self.autosave_enabled, self.draft_store.is_some())
            && self.persist_snapshot(candidate);

        if saved {
            self.reset_editor_inputs(cx);
            self.item_matches.clear();
            let display_number = self.display_line_number(seq).unwrap_or(seq as usize);
            self.status = format!(
                "Added line #{display_number}: {}, saved locally in one draft write.{warnings} No stock was posted.",
                pricing::currency(amounts.total)
            );
            self.status_kind = if warnings.is_empty() {
                StatusKind::Info
            } else {
                StatusKind::Warning
            };
            window.focus(&self.line_form.barcode.read(cx).handle());
        } else {
            self.lines.retain(|line| line.seq != seq);
            self.next_seq = seq;
            let detail = self
                .autosave_error
                .clone()
                .unwrap_or_else(|| "local sale draft store unavailable".to_string());
            self.form_error = Some(format!("The line was not added: {detail}"));
            self.status = format!(
                "The line was not added: the local save is unavailable or failed ({detail}). Entered values were kept. No stock was posted and the row is not recorded."
            );
            self.status_kind = StatusKind::Warning;
        }
        cx.notify();
    }

    fn line_warnings(&self, new_line: &DraftLine) -> String {
        let mut notes: Vec<String> = Vec::new();
        let name_key = new_line.item_name.to_lowercase();
        for existing in &self.lines {
            if existing.seq == new_line.seq {
                continue;
            }
            if existing.item_name.to_lowercase() == name_key {
                if existing.barcode == new_line.barcode {
                    notes.push(format!(
                        "Same name and barcode as line #{}; kept as a separate line.",
                        existing.seq
                    ));
                } else {
                    notes.push(format!(
                        "Same name as line #{} but a different barcode; kept distinct.",
                        existing.seq
                    ));
                }
            } else if !new_line.barcode.is_empty() && existing.barcode == new_line.barcode {
                notes.push(format!(
                    "Barcode already used by line #{}; still saved as a separate line.",
                    existing.seq
                ));
            }
        }
        if notes.is_empty() {
            String::new()
        } else {
            format!(" Warning: {}.", notes.join(" "))
        }
    }

    // -----------------------------------------------------------------------
    // New bill / open / save draft
    // -----------------------------------------------------------------------

    fn request_new_bill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_new_bill {
            self.status =
                "A new bill is waiting for confirmation. Choose Start new bill or Keep current."
                    .to_string();
            self.status_kind = StatusKind::Warning;
            window.focus(&self.new_bill_confirm_focus.clone());
            cx.notify();
            return;
        }
        if self.working_draft_dirty(cx) {
            self.pending_new_bill = true;
            self.pending_reopen = None;
            self.status = "Start a new sale? The current working values will be replaced. Nothing is discarded until you choose Start new sale.".to_string();
            self.status_kind = StatusKind::Warning;
            window.focus(&self.new_bill_confirm_focus.clone());
            cx.notify();
            return;
        }
        self.start_new_bill(cx);
    }

    fn start_new_bill(&mut self, cx: &mut Context<Self>) {
        self.loading_document = true;
        self.pending_new_bill = false;
        self.pending_reopen = None;
        self.pending_save = None;
        self.save_conflict = None;
        self.document_id = Uuid::new_v4();
        self.typed_revision = 0;

        self.customer_party_id = None;
        self.customer_linked_name = None;
        self.customer_saved = None;
        let today = self.today_text();
        self.auto_bill_date = (!today.trim().is_empty()).then_some(today.clone());
        set_text(&self.customer.sale_number, "", cx);
        set_text(&self.customer.bill_date, today, cx);
        set_text(&self.customer.customer_name, "", cx);
        set_text(&self.customer.contact, "", cx);
        set_text(&self.customer.gstin, "", cx);
        set_text(&self.customer.email, "", cx);
        set_text(&self.customer.address, "", cx);

        self.lines.clear();
        self.next_seq = 1;
        self.edit_seq = None;
        self.editor_backup = None;
        self.payment_mode = PaymentMode::Cash;
        self.item_discount_mode = DiscountMode::Percent;
        self.bill_discount_mode = DiscountMode::Percent;
        self.reset_payment_state_for_new_bill(cx);
        set_text(&self.bill_discount_value, "0", cx);
        set_text(&self.freight, "0.00", cx);
        set_text(&self.roundoff, "", cx);
        self.reset_editor_inputs(cx);
        self.customer_matches.clear();
        self.item_matches.clear();
        self.customer_error = None;
        self.item_error = None;
        self.loading_document = false;
        self.refresh_sale_number_preview(cx);

        let snapshot = new_bill_snapshot(self.build_snapshot(cx), self.document_id);
        let persisted = self.persist_snapshot(snapshot.clone());
        self.baseline_snapshot = Some(snapshot);
        self.refresh_search(cx);
        if persisted {
            self.status = "Started a new sale. The previous typed saved draft was not overwritten. Complete the sale to deduct stock and record payments.".to_string();
            self.status_kind = StatusKind::Info;
        } else {
            let detail = self
                .autosave_error
                .clone()
                .unwrap_or_else(|| "local sale session draft store unavailable".to_string());
            self.status = format!(
                "Started a new sale in this window, but the raw session snapshot could not be saved: {detail}. Nothing was posted; entered values remain editable."
            );
            self.status_kind = StatusKind::Warning;
        }
        cx.notify();
    }

    fn save_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_seq.is_some() || editor_has_content(&self.build_snapshot(cx)) {
            self.status = "Finish the item editor with Add/Update or Clear/Cancel before saving the sale draft. Raw inputs remain autosaved.".to_string();
            self.status_kind = StatusKind::Warning;
            self.form_error = Some(self.status.clone());
            window.focus(&self.add_item_focus.clone());
            cx.notify();
            return;
        }
        if let Some(conflict) = self.save_conflict.clone() {
            self.status = format!(
                "Save is paused: saved sale {} changed to revision {} while this window expected revision {}. Nothing was overwritten. Reopen the latest revision to review it.",
                conflict.document_id, conflict.current_revision, conflict.expected_revision
            );
            self.status_kind = StatusKind::Warning;
            self.form_error = Some(
                "Review the newer saved revision before saving again. A blind retry would overwrite it."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        if let Err(message) = self.normalize_bill_date(cx) {
            self.status = format!("Cannot save: {message}. Entered values were kept.");
            self.status_kind = StatusKind::Error;
            self.form_error = Some(message);
            self.focus_field(FocusField::Date, window, cx);
            cx.notify();
            return;
        }

        self.autosave(cx);
        let snapshot = self.build_snapshot(cx);
        let capture = match capture_from_ui_snapshot(self.document_id, &snapshot) {
            Ok(capture) => capture,
            Err(error) => {
                self.status = format!("Cannot save the typed draft: {error}");
                self.status_kind = StatusKind::Error;
                self.form_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };

        if self.local_store.is_none() {
            self.status = "The local inventory database is unavailable, so only the raw session draft was saved. No typed draft was written.".to_string();
            self.status_kind = StatusKind::Warning;
            cx.notify();
            return;
        }

        let mut device_id = None;
        let mut device_note = None;
        if self.device_registered {
            device_id = Some(self.device_id);
        } else {
            let registration = {
                let store = self
                    .local_store
                    .as_mut()
                    .expect("local store checked above");
                store.register_purchase_device(self.device_id, &self.device_display_name)
            };
            match registration {
                Ok(_) => {
                    self.device_registered = true;
                    device_id = Some(self.device_id);
                }
                Err(error) => {
                    device_note = Some(format!(
                        "Device attribution was not registered ({error}); the draft is saved without it. No sign-in is required."
                    ));
                }
            }
        }

        let fingerprint =
            serde_json::to_string(&(self.typed_revision, &capture, device_id)).unwrap_or_default();
        let command_id = match &self.pending_save {
            Some(pending) if pending.fingerprint == fingerprint => pending.command_id,
            _ => Uuid::new_v4(),
        };
        self.pending_save = Some(PendingSave {
            command_id,
            fingerprint,
        });
        self.autosave(cx);

        let request = SaveSaleCapture {
            command_id,
            expected_revision: self.typed_revision,
            capture,
            attribution: PurchaseAttribution {
                user_id: None,
                device_id,
                client_ip: None,
            },
        };
        let result = {
            let store = self
                .local_store
                .as_mut()
                .expect("local store checked above");
            store.save_sale_capture(request)
        };

        match result {
            Ok(receipt) => {
                self.typed_revision = receipt.revision;
                self.pending_save = None;
                self.form_error = None;
                let checkpoint = self.persist_snapshot(self.build_snapshot(cx));
                self.baseline_snapshot = Some(self.build_snapshot(cx));
                let issues = if receipt.issues.is_empty() {
                    String::new()
                } else {
                    format!(
                        " {} field(s) still incomplete for a priced preview.",
                        receipt.issues.len()
                    )
                };
                let mut base = format!(
                    "Saved sale draft to inventory (revision {}). No stock or customer ledger was changed.{issues}",
                    receipt.revision
                );
                let mut status_kind = StatusKind::Info;
                if let Some(note) = device_note {
                    base.push(' ');
                    base.push_str(&note);
                    status_kind = StatusKind::Warning;
                }
                if checkpoint {
                    self.status = base;
                    self.status_kind = status_kind;
                } else {
                    let detail = self
                        .autosave_error
                        .clone()
                        .unwrap_or_else(|| "unknown local error".to_string());
                    self.status = format!(
                        "{base} The local session checkpoint failed ({detail}); the saved draft is safe and a retry reuses the same request."
                    );
                    self.status_kind = StatusKind::Warning;
                }
                self.save_conflict = None;
                self.refresh_search(cx);
            }
            Err(error) => {
                if let StorageError::StaleRevision {
                    current_revision, ..
                } = &error
                {
                    self.pending_save = None;
                    self.save_conflict = Some(SaveConflict {
                        document_id: self.document_id,
                        expected_revision: self.typed_revision,
                        current_revision: *current_revision,
                    });
                    let message = format!(
                        "saved revision {} is newer than this window's revision {}",
                        current_revision, self.typed_revision
                    );
                    self.form_error = Some(format!(
                        "Review the newer saved revision before saving again: {message}."
                    ));
                    self.status = format!(
                        "Sale draft was not saved: {message}. Nothing was overwritten. Your values are kept; reopen the latest revision, then review it."
                    );
                    self.status_kind = StatusKind::Error;
                    self.autosave(cx);
                    self.refresh_search(cx);
                } else {
                    let message = error.to_string();
                    self.form_error = Some(message.clone());
                    self.status = format!(
                        "Sale draft was not saved: {message}. The entered values are kept, and the same command id is retained so retrying Save cannot double-save."
                    );
                    self.status_kind = StatusKind::Error;
                }
            }
        }
        cx.notify();
    }

    fn request_reopen(
        &mut self,
        document: SaleSearchResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_new_bill = false;
        if self.working_draft_dirty(cx) {
            self.pending_reopen = Some(document);
            self.status = "The current working draft has changes that are not stored in the inventory database. Open draft replaces it; Keep current keeps it. Nothing is discarded until you choose.".to_string();
            self.status_kind = StatusKind::Warning;
            window.focus(&self.reopen_focus.clone());
        } else {
            self.open_document(document.document_id, cx);
        }
        cx.notify();
    }

    fn confirm_reopen(&mut self, cx: &mut Context<Self>) {
        if let Some(document) = self.pending_reopen.take() {
            self.open_document(document.document_id, cx);
        }
    }

    /// Open a saved sale document by id from outside the page (the History row
    /// click). It reuses the same dirty-draft guard as the in-page reopen flow,
    /// so an unposted working draft is never discarded silently.
    pub fn open_document_from_history(&mut self, document_id: Uuid, cx: &mut Context<Self>) {
        if self.working_draft_dirty(cx) {
            self.status = "The current working draft has changes that are not stored in the inventory database. Save or clear it before opening a document from History. Nothing was replaced.".to_string();
            self.status_kind = StatusKind::Warning;
            cx.notify();
            return;
        }
        self.open_document(document_id, cx);
    }

    fn open_document(&mut self, document_id: Uuid, cx: &mut Context<Self>) {
        let loaded = self
            .local_store
            .as_ref()
            .map(|store| store.load_sale_document(document_id));
        match loaded {
            Some(Ok(Some(loaded))) => self.apply_loaded_document(loaded, cx),
            Some(Ok(None)) => {
                self.status = format!("Saved sale {document_id} was not found.");
                self.status_kind = StatusKind::Error;
            }
            Some(Err(error)) => {
                self.status = format!("Could not open the saved sale: {error}");
                self.status_kind = StatusKind::Error;
            }
            None => {
                self.status = "The local inventory database is unavailable, so saved sales cannot be opened in this session.".to_string();
                self.status_kind = StatusKind::Warning;
            }
        }
        cx.notify();
    }

    fn apply_loaded_document(
        &mut self,
        loaded: jainam_inventory::storage::LoadedSaleDocument,
        cx: &mut Context<Self>,
    ) {
        self.loading_document = true;
        let capture = loaded.document.capture.clone();
        self.document_id = capture.document_id;
        self.typed_revision = loaded.document.revision;
        self.pending_save = None;
        self.save_conflict = None;
        self.pending_new_bill = false;
        self.pending_reopen = None;
        self.pending_negative_stock = None;
        self.negative_stock_confirmed = None;
        self.pending_duplicate_number = None;
        self.auto_duplicate_retried = None;
        self.payments.clear();
        self.payments_touched = true;
        self.completed_revision = None;
        self.frozen_completion = None;
        self.pending_complete = None;
        self.frozen_calculation = None;
        self.frozen_pricing_fingerprint = None;
        self.customer_matches.clear();
        self.customer_highlight = 0;
        self.customer_error = None;
        self.item_matches.clear();
        self.item_highlight = 0;
        self.item_error = None;
        self.edit_seq = None;
        self.editor_backup = None;
        self.payment_mode = capture.payment_mode;
        self.bill_discount_mode = capture.adjustment.discount_mode;

        self.customer_party_id = capture.customer.party_id;
        self.customer_saved = None;
        // An opened document keeps its stored bill date. Clearing the marker
        // means a later page activation or midnight rollover never moves it.
        self.auto_bill_date = None;
        let (display_name, display_contact, display_address, display_gstin, display_email) =
            match &loaded.party_display {
                PartyDisplay::Linked {
                    name,
                    address,
                    phone,
                    gstin,
                    email,
                    ..
                } => (
                    name.clone(),
                    phone.clone().unwrap_or_default(),
                    address.clone().unwrap_or_default(),
                    gstin.clone().unwrap_or_default(),
                    email.clone().unwrap_or_default(),
                ),
                PartyDisplay::Unresolved { entered_name } => (
                    entered_name.clone(),
                    capture.customer.contact.clone(),
                    capture.customer.address.clone(),
                    capture.customer.gstin.clone(),
                    capture.customer.email.clone(),
                ),
            };
        self.customer_linked_name = capture
            .customer
            .party_id
            .map(|_| display_name.clone())
            .filter(|name| !name.trim().is_empty());
        set_text(&self.customer.customer_name, display_name, cx);
        set_text(&self.customer.contact, display_contact, cx);
        set_text(&self.customer.address, display_address, cx);
        set_text(&self.customer.gstin, display_gstin, cx);
        set_text(&self.customer.email, display_email, cx);
        set_text(&self.customer.sale_number, capture.sale_number.clone(), cx);
        set_text(
            &self.customer.bill_date,
            date::display_for_raw(&capture.bill_date),
            cx,
        );
        set_text(
            &self.bill_discount_value,
            capture.adjustment.discount_value.clone(),
            cx,
        );
        set_text(&self.freight, capture.adjustment.freight.clone(), cx);
        set_text(&self.roundoff, capture.adjustment.roundoff.clone(), cx);

        let mut lines = Vec::with_capacity(capture.lines.len());
        for line in &capture.lines {
            lines.push(DraftLine {
                seq: line.seq,
                barcode: line.barcode.clone(),
                group: line.group.clone(),
                item_name: line.item_name.clone(),
                qty: line.quantity.clone(),
                rate: line.selling_price.clone(),
                discount_mode: line.item_discount_mode,
                discount_value: line.item_discount_value.clone(),
                mrp: line.mrp.clone(),
                item_id: line.item_id,
                identity: line.identity_resolution,
                prefilled_rate: None,
                remove_focus: focus_handle(cx),
            });
        }
        self.lines = lines;
        let max_seq = self.lines.iter().map(|line| line.seq).max().unwrap_or(0);
        self.next_seq = max_seq + 1;
        self.reset_editor_inputs(cx);

        self.load_completion_for_document(cx);
        self.loading_document = false;
        self.refresh_sale_number_preview(cx);
        self.autosave(cx);
        self.baseline_snapshot = Some(self.build_snapshot(cx));
        self.status = if self.completed_revision.is_some() {
            format!(
                "Opened sale {}. The last completed totals are frozen; edits apply only when you complete again. Full accounting remains pending.",
                capture.sale_number
            )
        } else {
            reopen_status_text(&capture.sale_number)
        };
        self.status_kind = StatusKind::Info;
    }

    // -----------------------------------------------------------------------
    // Keyboard actions
    // -----------------------------------------------------------------------

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, _: &mut Context<Self>) {
        window.focus_next();
    }

    fn on_global_mouse_down(
        &mut self,
        _: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clicked_in_popup = self.search_popup_clicked;
        self.search_popup_clicked = false;
        if !clicked_in_popup && self.search_checked {
            self.search_checked = false;
            cx.notify();
        }
    }

    fn on_focus_prev(&mut self, _: &FocusPrev, window: &mut Window, _: &mut Context<Self>) {
        window.focus_prev();
    }

    fn on_dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_checked {
            self.search_checked = false;
            self.status =
                "Closed the saved-sale search popup. The typed search text and applied range were kept."
                    .to_string();
            self.status_kind = StatusKind::Info;
            window.focus(&self.line_form.barcode.read(cx).handle());
            cx.notify();
            return;
        }
        if self.pending_negative_stock.is_some() {
            self.pending_negative_stock = None;
            self.status = "Cancelled the negative-stock confirmation; nothing was posted.".into();
            self.status_kind = StatusKind::Info;
        } else if self.pending_duplicate_number.is_some() {
            self.pending_duplicate_number = None;
            self.status =
                "Cancelled the duplicate sale number confirmation; nothing was posted.".into();
            self.status_kind = StatusKind::Info;
        } else if self.pending_duplicate_customer.is_some() {
            self.pending_duplicate_customer = None;
            self.customer_duplicate_confirmed = false;
            self.status = "Cancelled the duplicate customer save. Nothing was created.".to_string();
            self.status_kind = StatusKind::Info;
        } else if self.pending_new_bill {
            self.pending_new_bill = false;
            self.status = "Kept the current working draft; no new sale was started.".to_string();
            self.status_kind = StatusKind::Info;
        } else if !self.customer_matches.is_empty() || !self.item_matches.is_empty() {
            self.customer_matches.clear();
            self.item_matches.clear();
            self.status = "Closed the autocomplete suggestions. No data was changed.".to_string();
            self.status_kind = StatusKind::Info;
        } else if self.pending_reopen.is_some() {
            self.pending_reopen = None;
            self.status = "Kept the current working draft.".to_string();
            self.status_kind = StatusKind::Info;
        } else if self.show_help {
            self.show_help = false;
            self.status = "Closed keyboard help. No data was changed.".to_string();
            self.status_kind = StatusKind::Info;
        } else if self.form_error.is_some() {
            self.form_error = None;
            self.status = "Cleared the validation message. No data was changed.".to_string();
            self.status_kind = StatusKind::Info;
        } else {
            self.status = "Escape: no panel is open. Nothing was deleted.".to_string();
            self.status_kind = StatusKind::Info;
        }
        cx.notify();
    }

    fn on_next_field(&mut self, _: &NextField, window: &mut Window, cx: &mut Context<Self>) {
        let focused = window.focused(cx);
        if let Some(focused) = focused {
            if focused == self.search_from.read(cx).handle()
                || focused == self.search_to.read(cx).handle()
            {
                self.apply_search_range(cx);
                return;
            }
            if focused == self.customer.bill_date.read(cx).handle() {
                if let Err(message) = self.normalize_bill_date(cx) {
                    self.form_error = Some(message);
                    self.status =
                        "Bill date is not valid. The typed text was kept; use dd/mm/yyyy."
                            .to_string();
                    self.status_kind = StatusKind::Error;
                }
            }
            if focused == self.line_form.item_name.read(cx).handle()
                && !self.item_matches.is_empty()
            {
                let index = self
                    .item_highlight
                    .min(self.item_matches.len().saturating_sub(1));
                self.select_item(index, window, cx);
                return;
            }
            if focused == self.customer.customer_name.read(cx).handle()
                && !self.customer_matches.is_empty()
            {
                let index = self
                    .customer_highlight
                    .min(self.customer_matches.len().saturating_sub(1));
                self.select_customer(index, window, cx);
                return;
            }
            if focused == self.line_form.barcode.read(cx).handle() {
                if !self.item_matches.is_empty() {
                    let index = self
                        .item_highlight
                        .min(self.item_matches.len().saturating_sub(1));
                    self.select_item(index, window, cx);
                    return;
                }
                window.focus(&self.line_form.item_name.read(cx).handle());
                return;
            }
        }
        window.focus_next();
    }

    fn on_suggestion_prev(
        &mut self,
        _: &SuggestionPrev,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = window.focused(cx);
        if let Some(focused) = focused {
            let on_item_field = focused == self.line_form.item_name.read(cx).handle()
                || focused == self.line_form.barcode.read(cx).handle();
            if on_item_field && !self.item_matches.is_empty() {
                let len = self.item_matches.len();
                self.item_highlight = (self.item_highlight + len - 1) % len;
                cx.notify();
                return;
            }
            if focused == self.customer.customer_name.read(cx).handle()
                && !self.customer_matches.is_empty()
            {
                let len = self.customer_matches.len();
                self.customer_highlight = (self.customer_highlight + len - 1) % len;
                cx.notify();
            }
        }
    }

    fn on_suggestion_next(
        &mut self,
        _: &SuggestionNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = window.focused(cx);
        if let Some(focused) = focused {
            let on_item_field = focused == self.line_form.item_name.read(cx).handle()
                || focused == self.line_form.barcode.read(cx).handle();
            if on_item_field && !self.item_matches.is_empty() {
                self.item_highlight = (self.item_highlight + 1) % self.item_matches.len();
                cx.notify();
                return;
            }
            if focused == self.customer.customer_name.read(cx).handle()
                && !self.customer_matches.is_empty()
            {
                self.customer_highlight =
                    (self.customer_highlight + 1) % self.customer_matches.len();
                cx.notify();
            }
        }
    }

    fn on_add_item(&mut self, _: &AddItem, window: &mut Window, cx: &mut Context<Self>) {
        self.handle_button(ButtonAction::AddItem, window, cx);
    }

    fn on_focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.reopen_search_popup(cx);
        window.focus(&self.search.read(cx).handle());
    }

    fn reopen_search_popup(&mut self, cx: &mut Context<Self>) {
        if !self.search_checked && (!self.search_results.is_empty() || self.search_error.is_some())
        {
            self.search_checked = true;
            cx.notify();
        }
    }

    fn on_save_draft(&mut self, _: &SaveDraft, window: &mut Window, cx: &mut Context<Self>) {
        self.save_draft(window, cx);
    }

    fn handle_button(&mut self, action: ButtonAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            ButtonAction::NewBill => self.request_new_bill(window, cx),
            ButtonAction::SaveDraft => self.save_draft(window, cx),
            ButtonAction::FinalSave => self.complete_bill(false, window, cx),
            ButtonAction::ConfirmNegativeStock => self.confirm_negative_stock(window, cx),
            ButtonAction::CancelNegativeStock => {
                self.pending_negative_stock = None;
                self.status =
                    "Went back from the negative-stock warning; nothing was posted.".into();
                self.status_kind = StatusKind::Info;
                window.focus(&self.line_form.barcode.read(cx).handle());
                cx.notify();
            }
            ButtonAction::ConfirmDuplicateNumber => self.confirm_duplicate_number(window, cx),
            ButtonAction::CancelDuplicateNumber => {
                self.pending_duplicate_number = None;
                self.status =
                    "Change the sale number, then complete again; nothing was posted.".to_string();
                self.status_kind = StatusKind::Info;
                self.focus_field(FocusField::SaleNumber, window, cx);
                cx.notify();
            }
            ButtonAction::ConfirmDuplicateCustomer => {
                self.customer_duplicate_confirmed = true;
                self.pending_duplicate_customer = None;
                self.create_customer_catalog(window, cx);
            }
            ButtonAction::CancelDuplicateCustomer => {
                self.pending_duplicate_customer = None;
                self.customer_duplicate_confirmed = false;
                self.status =
                    "Cancelled the duplicate customer save. Nothing was created.".to_string();
                self.status_kind = StatusKind::Info;
                cx.notify();
            }
            ButtonAction::RetryDatabase => self.retry_database(cx),
            ButtonAction::SearchApplyRange => self.apply_search_range(cx),
            ButtonAction::SearchToday => self.apply_search_today(cx),
            ButtonAction::SearchAllDates => self.apply_search_all_dates(cx),
            ButtonAction::SearchLoadMore => self.load_more_search_results(cx),
            ButtonAction::AddItem => {
                if self.edit_seq.is_some() {
                    self.commit_row_update(window, cx);
                } else {
                    self.add_line(window, cx);
                }
            }
            ButtonAction::CancelEdit => self.cancel_edit(window, cx),
            ButtonAction::ClearEntry => self.clear_entry(window, cx),
            ButtonAction::SetPayment(mode) => self.set_payment_mode(mode, cx),
            ButtonAction::CycleItemDiscount => {
                self.item_discount_mode = next_discount(self.item_discount_mode);
                self.autosave(cx);
                cx.notify();
            }
            ButtonAction::CycleBillDiscount => {
                self.bill_discount_mode = next_discount(self.bill_discount_mode);
                self.invalidate_pending_completion();
                self.autosave(cx);
                cx.notify();
            }
            ButtonAction::AddPayment => self.add_payment_row(cx),
            ButtonAction::CyclePaymentMethod(payment_id) => {
                self.cycle_payment_method(payment_id, cx)
            }
            ButtonAction::RemovePayment(payment_id) => self.remove_payment_row(payment_id, cx),
            ButtonAction::RemoveLine(seq) => self.remove_line(seq, cx),
            ButtonAction::ToggleHelp => {
                self.show_help = !self.show_help;
                cx.notify();
            }
            ButtonAction::ToggleCustomerDetails => {
                self.show_customer_details = !self.show_customer_details;
                cx.notify();
            }
            ButtonAction::CreateCustomer => self.create_customer_catalog(window, cx),
            ButtonAction::ConfirmNewBill => self.start_new_bill(cx),
            ButtonAction::CancelNewBill => {
                self.pending_new_bill = false;
                self.status =
                    "Kept the current working draft; no new sale was started.".to_string();
                self.status_kind = StatusKind::Info;
                window.focus(&self.line_form.barcode.read(cx).handle());
                cx.notify();
            }
            ButtonAction::ConfirmReopen => self.confirm_reopen(cx),
            ButtonAction::CancelReopen => {
                self.pending_reopen = None;
                self.status = "Kept the current working draft.".to_string();
                self.status_kind = StatusKind::Info;
                cx.notify();
            }
        }
    }
}

impl Render for SaleEntryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_default_payment_amounts(cx);
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme::app_bg())
            .text_color(theme::ink())
            .text_size(px(12.))
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_focus_prev))
            .on_action(cx.listener(Self::on_dismiss))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_global_mouse_down))
            .on_action(cx.listener(Self::on_next_field))
            .on_action(cx.listener(Self::on_add_item))
            .on_action(cx.listener(Self::on_focus_search))
            .on_action(cx.listener(Self::on_save_draft))
            .on_action(cx.listener(Self::on_suggestion_prev))
            .on_action(cx.listener(Self::on_suggestion_next))
            .child(self.render_workspace(window, cx))
            .children(self.render_toast())
    }
}

// ---------------------------------------------------------------------------
// Small shared UI helpers (sale-local; the purchase counterparts are private)
// ---------------------------------------------------------------------------

/// Honest reopen wording: visible amounts are recomputed from saved raw inputs.
fn reopen_status_text(sale_number: &str) -> String {
    let label = if sale_number.trim().is_empty() {
        "(unsaved number)".to_string()
    } else {
        sale_number.to_string()
    };
    format!(
        "Opened sale {label}. Amounts are recomputed from saved inputs by current pricing policy; the frozen snapshot is preserved in storage. Customer details are shown live. No stock was posted."
    )
}

fn next_discount(mode: DiscountMode) -> DiscountMode {
    match mode {
        DiscountMode::Percent => DiscountMode::Rupees,
        DiscountMode::Rupees => DiscountMode::Percent,
    }
}

fn item_discount_label(mode: DiscountMode) -> &'static str {
    match mode {
        DiscountMode::Percent => "Percent (%)",
        DiscountMode::Rupees => "Rupees / unit",
    }
}

fn bill_discount_label(mode: DiscountMode) -> &'static str {
    match mode {
        DiscountMode::Percent => "Percent of items",
        DiscountMode::Rupees => "Flat ₹ off bill",
    }
}

fn discount_suffix(mode: DiscountMode) -> &'static str {
    match mode {
        DiscountMode::Percent => "%",
        DiscountMode::Rupees => "₹",
    }
}

fn payment_mode_label(mode: PaymentMode) -> &'static str {
    match mode {
        PaymentMode::Cash => "Cash",
        PaymentMode::Credit => "Credit",
    }
}

fn text_input(cx: &mut Context<SaleEntryView>, placeholder: &str) -> Entity<TextInput> {
    let placeholder = placeholder.to_string();
    cx.new(move |cx| TextInput::new(placeholder, cx))
}

fn enable_numeric(entity: &Entity<TextInput>, cx: &mut Context<SaleEntryView>) {
    entity.update(cx, |input, cx| input.set_numeric(true, cx));
}

fn focus_handle(cx: &mut Context<SaleEntryView>) -> FocusHandle {
    cx.focus_handle().tab_stop(true)
}

fn set_text(
    entity: &Entity<TextInput>,
    text: impl Into<SharedString>,
    cx: &mut Context<SaleEntryView>,
) {
    entity.update(cx, |input, cx| input.set_content(text, cx));
}

fn str_at(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn button_element_id(action: ButtonAction) -> SharedString {
    SharedString::from(format!("sale-button-{action:?}"))
}

fn button_is_interactive(style: ButtonStyle) -> bool {
    style != ButtonStyle::Disabled
}

fn catalog_party_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn optional_catalog_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn same_party_name(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

const LOCAL_DB_UNAVAILABLE_TITLE: &str = "Local inventory database could not be opened";

fn local_inventory_db_label(available: bool) -> &'static str {
    if available {
        "Local inventory database connected"
    } else {
        "Local inventory database unavailable"
    }
}

fn local_inventory_db_unavailable_detail(build_note: &str) -> String {
    format!(
        "Database detail: {build_note} Customer and item dropdown searches and catalog customer saves require this local inventory database. Raw session autosave uses a separate sale UI draft store and is unaffected. No remote server is required."
    )
}

fn effective_quantity(raw: &str) -> &str {
    if raw.trim().is_empty() {
        "1"
    } else {
        raw.trim()
    }
}

fn is_positive_decimal(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let mut dots = 0;
    let mut digits = 0;
    for ch in value.chars() {
        match ch {
            '.' => dots += 1,
            ch if ch.is_ascii_digit() => digits += 1,
            _ => return false,
        }
    }
    if dots > 1 || digits == 0 {
        return false;
    }
    value
        .parse::<f64>()
        .map(|number| number.is_finite() && number > 0.0)
        .unwrap_or(false)
}

fn section_title(text: impl Into<SharedString>) -> Div {
    let text: SharedString = text.into();
    div()
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::ink())
        .child(text)
}

fn field_label(text: &'static str) -> Div {
    div()
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::ink_soft())
        .child(text)
}

fn chip(text: impl Into<SharedString>, fg: Rgba, bg: Rgba) -> Div {
    let text: SharedString = text.into();
    div()
        .px_2()
        .py_1()
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(px(9.5))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .child(text)
}

fn help_line(keys: &'static str, description: &'static str) -> Div {
    div()
        .flex()
        .flex_row()
        .gap_2()
        .child(
            div()
                .w(px(92.))
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::ink_soft())
                .child(keys),
        )
        .child(
            div()
                .text_size(px(10.))
                .text_color(theme::ink_muted())
                .child(description),
        )
}

fn derived_note(label: &'static str, value: impl Into<SharedString>) -> Div {
    let value: SharedString = value.into();
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_size(px(9.5))
                .text_color(theme::ink_muted())
                .child(label),
        )
        .child(chip(value, theme::accent(), theme::accent_soft()))
}

fn summary_row(label: &'static str, value: impl Into<SharedString>) -> Div {
    let value: SharedString = value.into();
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_size(px(10.5))
                .text_color(theme::ink_muted())
                .child(label),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(theme::warning())
                .child(value),
        )
}

fn summary_row_strong(label: &'static str, value: impl Into<SharedString>) -> Div {
    let value: SharedString = value.into();
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::ink())
                .child(label),
        )
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::warning())
                .child(value),
        )
}

fn table_cell(text: impl Into<SharedString>, width: f32, ellipsis: bool) -> Div {
    let text = text.into();
    let text = if text.is_empty() {
        SharedString::from("—")
    } else {
        text
    };
    let cell = div()
        .w(px(width))
        .px_2()
        .py_2()
        .text_size(px(10.5))
        .text_color(theme::ink_soft())
        .overflow_hidden()
        .whitespace_nowrap()
        .child(text);
    if ellipsis {
        cell.text_ellipsis()
    } else {
        cell
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_requires_enabled_autosave_and_a_draft_store() {
        assert!(add_can_persist(true, true));
        assert!(!add_can_persist(true, false));
        assert!(!add_can_persist(false, true));
        assert!(!add_can_persist(false, false));
        assert!(add_is_durable(true, true, false));
        assert!(!add_is_durable(true, true, true));
        assert!(should_autosave(false, true));
        assert!(!should_autosave(true, true));
    }

    #[test]
    fn stale_prefill_guard_compares_numerically() {
        // Oracle F6: only a numeric difference from the *current* default is an
        // explicit rate change.
        assert!(!rate_is_explicit_change("140.00", Some("140")));
        assert!(!rate_is_explicit_change("140", Some(" 140.0 ")));
        assert!(rate_is_explicit_change("120", Some("140")));
        assert!(rate_is_explicit_change("140", Some("120")));
        // A blank/missing current default with a real entered rate is a change.
        assert!(rate_is_explicit_change("140", None));
        assert!(rate_is_explicit_change("140", Some("   ")));
        // Unparseable input is never reported as an explicit change.
        assert!(!rate_is_explicit_change("", Some("140")));
        assert!(!rate_is_explicit_change("abc", Some("140")));
        // An unparseable stored default cannot be treated as an equal match.
        assert!(rate_is_explicit_change("140", Some("n/a")));
    }

    #[test]
    fn negative_warning_uuids_are_replaced_by_names() {
        let item = Uuid::new_v4();
        let warning = format!("Item {item} has negative stock -2 after this sale");
        let named = name_line_uuids(&warning, &[(item, "Notebook".to_string())]);
        assert_eq!(named, "Item Notebook has negative stock -2 after this sale");
        // Unknown ids and blank names are left untouched.
        assert_eq!(
            name_line_uuids(&warning, &[(Uuid::new_v4(), "Other".to_string())]),
            warning
        );
    }

    #[test]
    fn sale_date_range_filter_is_inclusive_and_null_safe() {
        assert!(sale_matches_date_range("10/12/2026", None, None));
        assert!(sale_matches_date_range(
            "10/12/2026",
            Some("10/12/2026"),
            Some("10/12/2026")
        ));
        assert!(sale_matches_date_range(
            "11/12/2026",
            Some("10/12/2026"),
            Some("12/12/2026")
        ));
        assert!(!sale_matches_date_range(
            "09/12/2026",
            Some("10/12/2026"),
            None
        ));
        assert!(!sale_matches_date_range(
            "13/12/2026",
            None,
            Some("12/12/2026")
        ));
        // An unparseable row date is excluded only when a bound is set.
        assert!(sale_matches_date_range("", None, None));
        assert!(!sale_matches_date_range("", Some("10/12/2026"), None));
        // ISO stored text is accepted.
        assert!(sale_matches_date_range(
            "2026-12-10",
            Some("10/12/2026"),
            Some("10/12/2026")
        ));
    }

    #[test]
    fn payment_set_validation_mirrors_purchase_rules() {
        use rust_decimal::Decimal;
        let payment = |id: Uuid, amount: &str| PaymentValue {
            payment_id: id,
            method: PaymentMethod::Cash,
            amount: amount.into(),
            reference: String::new(),
        };
        assert_eq!(
            validate_payment_set(&[], Some(Decimal::from(236))),
            PaymentSetValidation::Empty
        );
        assert_eq!(
            validate_payment_set(
                &[
                    payment(Uuid::new_v4(), "100"),
                    payment(Uuid::new_v4(), "36")
                ],
                Some(Decimal::from(236))
            ),
            PaymentSetValidation::Valid {
                total: Decimal::from(136)
            }
        );
        let id = Uuid::new_v4();
        for values in [
            vec![payment(id, "0")],
            vec![payment(id, "1.001")],
            vec![payment(id, "237")],
            vec![payment(id, "1"), payment(id, "1")],
            vec![payment(Uuid::nil(), "1")],
        ] {
            assert!(matches!(
                validate_payment_set(&values, Some(Decimal::from(236))),
                PaymentSetValidation::Invalid { .. }
            ));
        }
    }

    #[test]
    fn bill_errors_are_reported_before_payment_validation() {
        let invalid = bill_completion_blocker(
            true,
            &BillPreview::Invalid(
                "Bill discount cannot exceed the amount being discounted".to_string(),
            ),
        )
        .expect("an invalid bill blocks completion");
        assert!(invalid.contains("Bill discount cannot exceed the amount being discounted"));
        assert!(!invalid.contains("priced item"));

        let empty = bill_completion_blocker(false, &BillPreview::Invalid("ignored".to_string()))
            .expect("a bill with no lines blocks completion");
        assert!(empty.contains("at least one item line"));

        let ready = BillPreview::Ready(BillAmounts {
            items_total: rust_decimal::Decimal::from(100),
            item_gst: rust_decimal::Decimal::ZERO,
            bill_discount: rust_decimal::Decimal::ZERO,
            freight: rust_decimal::Decimal::ZERO,
            roundoff: rust_decimal::Decimal::ZERO,
            precision_adjustment: rust_decimal::Decimal::ZERO,
            payable: rust_decimal::Decimal::from(100),
        });
        assert!(bill_completion_blocker(true, &ready).is_none());
    }

    #[test]
    fn payment_validation_reports_an_unavailable_bill_total() {
        let values = [PaymentValue {
            payment_id: Uuid::new_v4(),
            method: PaymentMethod::Cash,
            amount: "10".to_string(),
            reference: String::new(),
        }];
        match validate_payment_set(&values, None) {
            PaymentSetValidation::Invalid { message } => {
                assert!(message.contains("valid bill total"));
                assert!(!message.contains("priced item"));
            }
            other => panic!("expected invalid, got {other:?}"),
        }
    }

    #[test]
    fn editor_content_and_dangling_edit_guards() {
        let mut snapshot = json!({
            "line_form": {
                "barcode": "", "item_name": "", "rate": "", "qty": "1",
                "discount_value": "0", "mrp": "", "group": "",
                "item_id": null, "identity_resolution": "unresolved"
            },
            "lines": [{ "seq": 1, "item_name": "Book", "qty": "2" }],
            "edit": { "seq": 1 }
        });
        assert!(!editor_has_content(&snapshot));
        snapshot["line_form"]["item_name"] = json!("Pen");
        assert!(editor_has_content(&snapshot));
        clear_line_form(&mut snapshot);
        assert!(!editor_has_content(&snapshot));
        set_edit_seq(&mut snapshot, None);
        assert!(!has_dangling_edit(&snapshot));
        snapshot["edit"] = json!({ "seq": 9 });
        assert!(has_dangling_edit(&snapshot));
    }

    #[test]
    fn new_bill_snapshot_resets_identity_and_pending_state() {
        let old_document = Uuid::new_v4();
        let new_document = Uuid::new_v4();
        let device = Uuid::new_v4();
        let snapshot = json!({
            "schema": 2,
            "document_id": old_document.to_string(),
            "device": { "id": device.to_string(), "display_name": "Device-test" },
            "typed": {
                "revision": 7,
                "pending_command": { "command_id": Uuid::new_v4().to_string() }
            },
            "lines": [{ "seq": 1, "item_name": "Old row" }],
            "edit": { "seq": 1 }
        });
        let reset = new_bill_snapshot(snapshot, new_document);
        assert_eq!(
            reset["document_id"].as_str(),
            Some(new_document.to_string().as_str())
        );
        assert_eq!(reset["typed"]["revision"], 0);
        assert!(reset["typed"]["pending_command"].is_null());
        assert_eq!(reset["lines"].as_array().map(Vec::len), Some(0));
        assert!(reset["edit"].is_null());
        assert_eq!(
            reset["device"]["id"].as_str(),
            Some(device.to_string().as_str())
        );
    }

    #[test]
    fn labels_describe_whole_bill_vs_per_unit() {
        assert_eq!(item_discount_label(DiscountMode::Rupees), "Rupees / unit");
        assert_eq!(bill_discount_label(DiscountMode::Rupees), "Flat ₹ off bill");
        assert_eq!(
            bill_discount_label(DiscountMode::Percent),
            "Percent of items"
        );
        assert_eq!(payment_mode_label(PaymentMode::Credit), "Credit");
        assert!(!button_is_interactive(ButtonStyle::Disabled));
        assert!(button_is_interactive(ButtonStyle::Primary));
        assert!(button_is_interactive(ButtonStyle::Success));
    }
}
