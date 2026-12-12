//! Native GPUI purchase-entry page for Jainam Book House.
//!
//! Every raw field is editable and durable in a separate UI draft database. Item
//! and bill amounts are previewed live through `jainam_inventory::pricing`, while
//! completion atomically saves local stock, supplier/payment and input-GST facts.
//! Full accounting, printing and remote synchronization remain deferred.
//!
//! **Save bill draft** stores a typed *draft* capture (raw entered text plus a
//! frozen calculation snapshot when it can be priced). It never posts stock and
//! never changes a supplier balance or accounting. A separate explicit **Add**
//! may create an item master in the inventory database; that command runs before
//! the raw draft snapshot is written, so a snapshot-save failure can leave the
//! allowed master item behind. The raw per-keystroke `DraftStore` remains the
//! working-session authority for unfinished input.

use gpui::{
    App, ClickEvent, Context, Div, Entity, FocusHandle, FontWeight, MouseDownEvent, MouseButton,
    Render, Rgba, ScrollHandle, ScrollWheelEvent, SharedString, Window, div, prelude::*, px,
};
use jainam_inventory::pricing::{
    self, BillAdjustmentInput, BillAmounts, DiscountKind, GstInput, LineAmounts, LineInput,
    PriceError,
};
use jainam_inventory::party_save::{PartyIdentity, PartySavePlan, party_save_plan};
use jainam_inventory::purchase_completion::{CompletePurchaseBill, PurchasePaymentInput};
use jainam_inventory::purchase_document::{
    CalculationSnapshot, IdentityResolution, LoadedPurchaseDocument, PartyDisplay,
    PurchaseAttribution, PurchaseCapture, PurchaseHistoryOperation, PurchaseSearchResult,
    SavePurchaseCapture, capture_from_ui_snapshot,
};
use jainam_inventory::storage::{AuditActor, CreatePurchaseItemOnAdd, LocalStore, StorageError};
use jainam_inventory::ui_drafts::{DraftError, DraftStore};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

// The bill-entry action set and its key bindings are shared with the future
// sale page. They are defined once in `super::bill_actions` and imported here
// under their existing names, so dispatch targets and key contexts stay
// exactly as in v1.0.0.
use super::bill_actions::{
    AddItem, Dismiss, FocusNext, FocusPrev, FocusSearch, NextField, SaveDraft, SuggestionNext,
    SuggestionPrev,
};
use super::text_input::TextInput;
use super::theme;

mod barcode;
mod catalog;
mod completion;
mod date;
mod edit;
mod layout;
mod server_panel;
mod sync_panel;
const DRAFT_KEY: &str = "active-purchase";
const SUGGESTION_LIMIT: usize = 8;
const DUPLICATE_CHECK_LIMIT: usize = 20;
/// Saved-bill search loads this many rows per page.
const BILL_SEARCH_PAGE_SIZE: usize = 50;
/// Fetch another page when the user is this close to the end of the loaded list.
const BILL_SEARCH_PREFETCH_ROWS: usize = 10;

/// Bind the purchase-entry keymap. The bindings themselves are defined once in
/// [`super::bill_actions`] so the future sale page can share them; this
/// wrapper keeps the `ui::bind_keys` call site and registration order
/// (`text_input` first, then bill actions) unchanged from v1.0.0.
pub fn bind_keys(cx: &mut App) {
    super::bill_actions::bind_keys(cx);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaymentMode {
    Cash,
    Credit,
}

impl PaymentMode {
    fn key(self) -> &'static str {
        match self {
            Self::Cash => "cash",
            Self::Credit => "credit",
        }
    }

    fn from_key(value: &str) -> Self {
        if value.eq_ignore_ascii_case("credit") {
            Self::Credit
        } else {
            Self::Cash
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ItemGroup {
    Books,
    Stationery,
    Uniforms,
    General,
    Custom,
}

impl ItemGroup {
    fn label(self) -> &'static str {
        match self {
            Self::Books => "Books",
            Self::Stationery => "Stationery",
            Self::Uniforms => "Uniforms",
            Self::General => "General",
            Self::Custom => "Custom",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Books => Self::Stationery,
            Self::Stationery => Self::Uniforms,
            Self::Uniforms => Self::General,
            Self::General => Self::Custom,
            Self::Custom => Self::Books,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Books => "books",
            Self::Stationery => "stationery",
            Self::Uniforms => "uniforms",
            Self::General => "general",
            Self::Custom => "custom",
        }
    }

    fn from_key(value: &str) -> Self {
        match value {
            "stationery" => Self::Stationery,
            "uniforms" => Self::Uniforms,
            "general" => Self::General,
            "custom" => Self::Custom,
            _ => Self::Books,
        }
    }

    /// Map a stored group label back to the closest standard group. Anything
    /// unrecognized is kept verbatim as a custom group.
    fn from_label(label: &str) -> (Self, String) {
        match label.to_ascii_lowercase().as_str() {
            "books" => (Self::Books, String::new()),
            "stationery" => (Self::Stationery, String::new()),
            "uniforms" => (Self::Uniforms, String::new()),
            "general" => (Self::General, String::new()),
            _ => (Self::Custom, label.to_string()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiscountMode {
    Percent,
    Rupees,
}

impl DiscountMode {
    fn label(self) -> &'static str {
        match self {
            Self::Percent => "Percent (%)",
            Self::Rupees => "Rupees / unit",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Percent => "%",
            Self::Rupees => "₹",
        }
    }

    /// Item discount is applied per unit either way, so a rupee discount is a
    /// per-unit amount, never a one-off line deduction.
    fn pricing_kind(self) -> DiscountKind {
        match self {
            Self::Percent => DiscountKind::Percent,
            Self::Rupees => DiscountKind::RupeesPerUnit,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Percent => Self::Rupees,
            Self::Rupees => Self::Percent,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Percent => "percent",
            Self::Rupees => "rupees",
        }
    }

    fn from_key(value: &str) -> Self {
        if value.eq_ignore_ascii_case("rupees") {
            Self::Rupees
        } else {
            Self::Percent
        }
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaxMode {
    SgstCgst,
    Igst,
}

impl TaxMode {
    fn label(self) -> &'static str {
        match self {
            Self::SgstCgst => "SGST + CGST",
            Self::Igst => "IGST",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::SgstCgst => Self::Igst,
            Self::Igst => Self::SgstCgst,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::SgstCgst => "sgst_cgst",
            Self::Igst => "igst",
        }
    }

    fn from_key(value: &str) -> Self {
        if value.eq_ignore_ascii_case("igst") {
            Self::Igst
        } else {
            Self::SgstCgst
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusKind {
    Info,
    Warning,
    Error,
}

/// A transient, self-dismissing confirmation shown over the workspace. It is
/// separate from the persistent status line so an explicit catalog save is
/// visibly acknowledged even when the user is not looking at the footer.
struct Toast {
    message: SharedString,
    kind: StatusKind,
    generation: u64,
}

/// Which page the main content area shows. The sidebar navigates between the
/// purchase workspace and the sync/server pages, so those controls stop
/// pushing the whole workspace down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavPage {
    Purchases,
    Sync,
    Server,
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
    // The Save bill draft button was removed from the toolbar, but the whole
    // path stays wired (action, handler, Ctrl+S unbound by request) so the
    // button can return without new plumbing.
    #[allow(dead_code)]
    SaveDraft,
    FinalSave,
    AddItem,
    CancelEdit,
    ClearEntry,
    CycleGroup,
    SetPayment(PaymentMode),
    CycleItemDiscount,
    CycleTax,
    CycleBillDiscount,
    AddPayment,
    CyclePaymentMethod(Uuid),
    RemovePayment(Uuid),
    RemoveLine(u64),
    ToggleHelp,
    ToggleSupplierDetails,
    CreateSupplier,
    ConfirmReopen,
    CancelReopen,
    ConfirmNewBill,
    CancelNewBill,
    ConfirmDuplicateAdd,
    CancelDuplicateAdd,
    ConfirmDuplicateSupplier,
    CancelDuplicateSupplier,
    ConfirmDuplicateCompletion,
    CancelDuplicateCompletion,
    RetryDatabase,
    ToggleHistory,
    NavPurchases,
    ToggleSidebar,
    ToggleSync,
    SyncLogin,
    SyncNow,
    SyncSignOut,
    SyncRetryConflicts,
    SyncClose,
    SyncDiscover,
    ToggleServer,
    ServerStart,
    ServerStop,
    ServerAddUser,
    ServerRevokeUser,
    ServerRefresh,
    ServerClose,
    SearchApplyRange,
    SearchToday,
    SearchAllDates,
    SearchLoadMore,
}

/// Which editor field a table cell routes a click to. Derived-amount columns map
/// back to the rate input; mode columns route to their toggle, never to free
/// text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditField {
    Barcode,
    Name,
    Group,
    Qty,
    Rate,
    Discount,
    Tax,
    Mrp,
    Selling,
    Hsn,
    Stickers,
}

/// Field to focus when a validation error is reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusField {
    Barcode,
    Name,
    Group,
    CustomGroup,
    Hsn,
    Qty,
    Rate,
    Discount,
    Sgst,
    Cgst,
    Igst,
    Mrp,
    Selling,
    Stickers,
    Date,
}

struct SupplierForm {
    invoice_number: Entity<TextInput>,
    bill_date: Entity<TextInput>,
    supplier_name: Entity<TextInput>,
    contact: Entity<TextInput>,
    gstin: Entity<TextInput>,
    email: Entity<TextInput>,
    address: Entity<TextInput>,
}

struct LineForm {
    barcode: Entity<TextInput>,
    item_name: Entity<TextInput>,
    size: Entity<TextInput>,
    hsn: Entity<TextInput>,
    qty: Entity<TextInput>,
    rate: Entity<TextInput>,
    discount_value: Entity<TextInput>,
    sgst: Entity<TextInput>,
    cgst: Entity<TextInput>,
    igst: Entity<TextInput>,
    mrp: Entity<TextInput>,
    selling_price: Entity<TextInput>,
    stickers: Entity<TextInput>,
    custom_group: Entity<TextInput>,
    /// Nullable catalog link for the pending line and how it was established.
    item_id: Option<Uuid>,
    identity: IdentityResolution,
    /// The name text the current link was chosen for; free typing clears it.
    linked_name: Option<String>,
    /// Identity-bearing text at the moment the link was chosen. Editing the
    /// barcode or HSN away from these values clears the stale catalog link.
    linked_barcode: Option<String>,
    linked_hsn: Option<String>,
}

struct PaymentRow {
    payment_id: Uuid,
    method: PaymentMethod,
    amount: Entity<TextInput>,
    reference: Entity<TextInput>,
    /// True only while the amount still follows the current payable. Any
    /// manual amount/method/reference/source edit clears this permanently.
    auto_amount: bool,
    /// Last value this app wrote for the auto amount, used to ignore the
    /// resulting text notification without turning auto mode off.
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
    /// No payment rows: valid as unpaid/credit/zero-paid.
    Empty,
    Valid {
        total: rust_decimal::Decimal,
    },
    Invalid {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FrozenCompletionSummary {
    revision: i64,
    completed_revision: i64,
    payable: String,
    paid: String,
    balance: String,
    accounting_status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingComplete {
    command_id: Uuid,
    fingerprint: String,
    request: Option<CompletePurchaseBill>,
}

#[derive(Clone)]
struct DraftLine {
    seq: u64,
    barcode: String,
    group: String,
    custom_group: String,
    item_name: String,
    size: String,
    hsn: String,
    qty: String,
    rate: String,
    discount_mode: DiscountMode,
    discount_value: String,
    tax_mode: TaxMode,
    sgst: String,
    cgst: String,
    igst: String,
    mrp: String,
    selling_price: String,
    stickers: String,
    item_id: Option<Uuid>,
    identity: IdentityResolution,
    remove_focus: FocusHandle,
}

/// Live mapping result for the item editor. `Incomplete` is the calm empty
/// state (no rate/quantity typed yet); `Invalid` carries the pricing engine's
/// own error text so the UI never invents a number.
enum PreviewAmounts {
    Incomplete,
    Invalid(String),
    Ready(LineAmounts),
}

/// Bill-level mapping result. `Invalid` means at least one saved line or a bill
/// adjustment cannot be priced, so no total is shown instead of a wrong one.
enum BillPreview {
    Ready(BillAmounts),
    Invalid(String),
}

/// A typed inventory save that has been attempted but whose outcome may be
/// ambiguous. The command id is reused for the identical request so a retry is
/// idempotent instead of double-saving.
#[derive(Clone)]
struct PendingSave {
    command_id: Uuid,
    fingerprint: String,
}

/// A `create_purchase_item_on_add` command that may have been accepted but whose
/// outcome is ambiguous. The command id is persisted and reused for the
/// identical request so a retry cannot create a duplicate master item.
#[derive(Clone)]
struct PendingItemCreate {
    command_id: Uuid,
    fingerprint: String,
}

/// A visible pre-create duplicate-name check. Storage still owns item creation;
/// this prompt only pauses the explicit Add until the user confirms or cancels.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DuplicateNameMatch {
    name: String,
    barcode: String,
    group: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DuplicateAddPrompt {
    name: String,
    barcode: String,
    matches: Vec<DuplicateNameMatch>,
    search_error: Option<String>,
}

/// Canonical identity returned by the explicit Add command. When an entered
/// barcode links an existing item, the saved line uses these values instead of
/// leaving typed name/group/HSN attached to a different catalog id.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CatalogIdentity {
    name: String,
    group: String,
    barcode: String,
    hsn: String,
}

/// A typed-save revision conflict. The command/expected revision is not
/// retried blindly; the user must reopen and review the latest saved revision.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SaveConflict {
    document_id: Uuid,
    expected_revision: i64,
    current_revision: i64,
}

impl DuplicateAddPrompt {
    fn matches_values(&self, values: &EditorValues) -> bool {
        self.name == values.name && self.barcode == values.barcode.trim()
    }
}

/// Current editor values, read once so validation and construction agree.
struct EditorValues {
    barcode: String,
    name: String,
    custom_group: String,
    size: String,
    hsn: String,
    qty: String,
    rate: String,
    discount_value: String,
    sgst: String,
    cgst: String,
    igst: String,
    mrp: String,
    selling_price: String,
    stickers: String,
}

struct EditorError {
    field: FocusField,
    message: String,
}

/// Modes captured before an edit began so an explicit Cancel restores the
/// pending-new defaults.
struct EditorBackup {
    item_group: ItemGroup,
    custom_group: String,
    discount_mode: DiscountMode,
    tax_mode: TaxMode,
}

/// Map one durably saved line's raw strings onto the parent pricing API. The
/// saved strings are the source of truth so a restored draft recomputes exactly
/// what the user entered.
fn draft_line_amounts(line: &DraftLine) -> Result<LineAmounts, PriceError> {
    let gst = match line.tax_mode {
        TaxMode::SgstCgst => GstInput::Split {
            sgst: &line.sgst,
            cgst: &line.cgst,
        },
        TaxMode::Igst => GstInput::Integrated(&line.igst),
    };
    pricing::line_amounts(&LineInput {
        vendor_rate: &line.rate,
        quantity: &line.qty,
        discount_kind: line.discount_mode.pricing_kind(),
        discount: &line.discount_value,
        gst,
    })
}

/// An Add may only be persisted when autosave is enabled and a draft store
/// exists. Kept pure so the failure / no-data-loss decision has a fast test.
fn add_can_persist(autosave_enabled: bool, has_draft_store: bool) -> bool {
    autosave_enabled && has_draft_store
}

/// Add/Update may only create or modify durable data when the raw session draft
/// is writable and no unresolved save conflict exists.
fn add_is_durable(autosave_enabled: bool, has_draft_store: bool, has_save_conflict: bool) -> bool {
    !has_save_conflict && add_can_persist(autosave_enabled, has_draft_store)
}

/// Observer-driven autosave is suppressed while a document is being replaced.
fn should_autosave(loading_document: bool, autosave_enabled: bool) -> bool {
    !loading_document && autosave_enabled
}

/// Payment amounts are entered as money text: positive, at most two decimal
/// places. A zero/blank row is not an active payment.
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

/// Validate the complete current payment set, not an increment. Empty is the
/// valid zero/credit state. Row total may not exceed the current payable.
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
            message: "Payments total must not exceed the bill payable.".to_string(),
        };
    }
    PaymentSetValidation::Valid { total }
}

/// The real reason completion cannot proceed, checked before the payment set.
///
/// [`current_payable`] collapses both "no lines" and "the bill preview is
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
    cx: &mut Context<PurchaseEntryView>,
) -> PaymentRow {
    make_payment_row(Uuid::new_v4(), method, amount, reference, auto_amount, cx)
}

fn make_payment_row(
    payment_id: Uuid,
    method: PaymentMethod,
    amount: &str,
    reference: &str,
    auto_amount: bool,
    cx: &mut Context<PurchaseEntryView>,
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

/// Apply the identity fields for a brand-new raw session bill. UI-only flags
/// and the stable device id are intentionally not part of this snapshot.
fn new_bill_snapshot(mut snapshot: Value, document_id: Uuid) -> Value {
    snapshot["document_id"] = json!(document_id.to_string());
    snapshot["typed"]["revision"] = json!(0);
    snapshot["typed"]["pending_command"] = Value::Null;
    snapshot["typed"]["pending_item_create"] = Value::Null;
    snapshot["lines"] = json!([]);
    snapshot["edit"] = Value::Null;
    snapshot["completion"] = json!({
        "completed_revision": Value::Null,
        "frozen_summary": Value::Null,
        "pending_complete": Value::Null,
    });
    snapshot
}

fn focus_field_for_price_error(field: &str, tax_mode: TaxMode) -> FocusField {
    match field {
        "Purchase Rate" => FocusField::Rate,
        "Quantity" => FocusField::Qty,
        "Item discount" => FocusField::Discount,
        "SGST" => FocusField::Sgst,
        "CGST" => FocusField::Cgst,
        "IGST" => FocusField::Igst,
        "GST" => match tax_mode {
            TaxMode::SgstCgst => FocusField::Sgst,
            TaxMode::Igst => FocusField::Igst,
        },
        _ => FocusField::Rate,
    }
}

pub struct PurchaseEntryView {
    supplier: SupplierForm,
    supplier_party_id: Option<Uuid>,
    supplier_linked_name: Option<String>,
    /// Exact identity this form last saved or linked manually. While it equals
    /// the current fields the save button stays green and repeated clicks are
    /// idempotent. Editing an identity field clears it.
    supplier_saved: Option<PartyIdentity>,
    /// The bill-date text this form auto-filled from the live clock, if the user
    /// has not edited it. `refresh_today_defaults` rolls the field forward only
    /// while the current text still equals this value.
    auto_bill_date: Option<String>,
    line_form: LineForm,
    lines: Vec<DraftLine>,
    next_seq: u64,
    edit_seq: Option<u64>,
    editor_backup: Option<EditorBackup>,
    /// The item name the hidden compatibility `size` belongs to. Cleared (along
    /// with the size) when the user explicitly edits the item name.
    hidden_size_name: Option<String>,
    item_group: ItemGroup,
    payment_mode: PaymentMode,
    item_discount_mode: DiscountMode,
    tax_mode: TaxMode,
    bill_discount_mode: DiscountMode,
    bill_discount_value: Entity<TextInput>,
    freight: Entity<TextInput>,
    roundoff: Entity<TextInput>,
    search: Entity<TextInput>,
    search_from: Entity<TextInput>,
    search_to: Entity<TextInput>,
    /// The validated range currently applied to the saved-bill query. The text
    /// fields may hold unapplied edits; results always use these values.
    search_range_from: Option<String>,
    search_range_to: Option<String>,
    /// Local today's date (`dd/mm/yyyy`) captured when the store opened.
    search_today: String,
    search_scroll: ScrollHandle,
    search_has_more: bool,
    search_load_scheduled: bool,
    /// Set by the search popup's own mousedown so the root outside-click
    /// handler can tell a click inside the popup from one outside it.
    search_popup_clicked: bool,
    /// Last barcode text the fast catalog autofill looked up, so repeated
    /// observer firings do not re-query the same text.
    barcode_autofill_query: Option<String>,
    /// Saved bills matching the text typed into the invoice-number field;
    /// selecting one prefills the invoice number and the supplier identity.
    invoice_matches: Vec<PurchaseSearchResult>,
    invoice_error: Option<String>,
    invoice_highlight: usize,
    payments: Vec<PaymentRow>,
    payments_touched: bool,
    syncing_payment_defaults: bool,
    completed_revision: Option<i64>,
    frozen_completion: Option<FrozenCompletionSummary>,
    pending_complete: Option<PendingComplete>,
    pending_duplicate_complete: Option<(String, Vec<String>)>,
    frozen_calculation: Option<CalculationSnapshot>,
    frozen_pricing_fingerprint: Option<String>,
    database_path: PathBuf,
    retry_database_focus: FocusHandle,
    history_focus: FocusHandle,
    search_apply_focus: FocusHandle,
    search_today_focus: FocusHandle,
    search_all_dates_focus: FocusHandle,
    search_load_more_focus: FocusHandle,
    show_history: bool,
    history: Vec<PurchaseHistoryOperation>,
    /// Which page fills the main content area. Sync and Server live on their
    /// own pages instead of pushing the workspace down.
    nav_page: NavPage,
    /// Whether the sidebar rail is currently rendered. Hover near the left
    /// edge opens it; moving into the content closes it unless pinned.
    sidebar_open: bool,
    /// Explicit pin from the sidebar toggle button. When pinned the sidebar
    /// stays open regardless of cursor position.
    sidebar_pinned: bool,
    sidebar_toggle_focus: FocusHandle,
    purchases_nav_focus: FocusHandle,
    sync_toggle_focus: FocusHandle,
    sync_panel: sync_panel::SyncPanelState,
    server_toggle_focus: FocusHandle,
    server_panel: server_panel::ServerPanelState,
    document_id: Uuid,
    typed_revision: i64,
    /// Stable per-install device identity, persisted in the raw snapshot so it is
    /// never regenerated after a restart. Used for item-create and audit attribution.
    device_id: Uuid,
    device_display_name: String,
    device_registered: bool,
    pending_save: Option<PendingSave>,
    save_conflict: Option<SaveConflict>,
    pending_item_create: Option<PendingItemCreate>,
    pending_duplicate_add: Option<DuplicateAddPrompt>,
    /// An existing catalog party whose name and contact details exactly match
    /// the typed supplier. Saving proceeds only after explicit confirmation.
    pending_duplicate_supplier: Option<String>,
    /// Retained for the explicit duplicate-confirmation path. Exact catalog
    /// matches now link instead of prompting, so this is currently write-only.
    #[allow(dead_code)]
    supplier_duplicate_confirmed: bool,
    pending_reopen: Option<PurchaseSearchResult>,
    pending_new_bill: bool,
    /// Suppress observer-driven autosave/relink work while a saved document is
    /// being replaced field by field. One snapshot is saved after the swap.
    loading_document: bool,
    payment_cash_focus: FocusHandle,
    payment_credit_focus: FocusHandle,
    group_focus: FocusHandle,
    item_discount_mode_focus: FocusHandle,
    tax_mode_focus: FocusHandle,
    bill_discount_mode_focus: FocusHandle,
    add_item_focus: FocusHandle,
    cancel_edit_focus: FocusHandle,
    clear_entry_focus: FocusHandle,
    #[allow(dead_code)]
    save_draft_focus: FocusHandle,
    final_save_focus: FocusHandle,
    duplicate_confirm_focus: FocusHandle,
    duplicate_cancel_focus: FocusHandle,
    supplier_duplicate_confirm_focus: FocusHandle,
    supplier_duplicate_cancel_focus: FocusHandle,
    add_payment_focus: FocusHandle,
    help_focus: FocusHandle,
    supplier_details_focus: FocusHandle,
    supplier_create_focus: FocusHandle,
    new_bill_focus: FocusHandle,
    new_bill_confirm_focus: FocusHandle,
    new_bill_cancel_focus: FocusHandle,
    reopen_focus: FocusHandle,
    reopen_cancel_focus: FocusHandle,
    party_matches: Vec<catalog::PartySuggestion>,
    party_highlight: usize,
    party_error: Option<String>,
    item_matches: Vec<catalog::ItemSuggestion>,
    item_highlight: usize,
    item_error: Option<String>,
    status: String,
    status_kind: StatusKind,
    toast: Option<Toast>,
    toast_generation: u64,
    form_error: Option<String>,
    show_help: bool,
    show_supplier_details: bool,
    build_note: String,
    local_store: Option<LocalStore>,
    search_results: Vec<PurchaseSearchResult>,
    search_error: Option<String>,
    search_checked: bool,
    /// Focus handles for the currently rendered saved-draft rows (up to five).
    result_focuses: Vec<FocusHandle>,
    draft_store: Option<DraftStore>,
    draft_revision: u64,
    autosave_enabled: bool,
    autosave_note: String,
    autosave_error: Option<String>,
    last_snapshot: Option<Value>,
    baseline_snapshot: Option<Value>,
}

impl PurchaseEntryView {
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
            item_name: text_input(cx, "Item name (include size/uniform)"),
            size: text_input(cx, "e.g. 32, M, XL"),
            hsn: text_input(cx, "Optional HSN"),
            qty: text_input(cx, "1"),
            rate: text_input(cx, "0.00"),
            discount_value: text_input(cx, "0"),
            sgst: text_input(cx, "0"),
            cgst: text_input(cx, "0"),
            igst: text_input(cx, "0"),
            mrp: text_input(cx, "0.00"),
            selling_price: text_input(cx, "0.00"),
            stickers: text_input(cx, "Optional"),
            custom_group: text_input(cx, "Custom group name"),
            item_id: None,
            identity: IdentityResolution::Unresolved,
            linked_name: None,
            linked_barcode: None,
            linked_hsn: None,
        };
        // Quantity starts as a real pristine default of 1: the field shows 1,
        // "Add item" works without typing it, and the first typed digit
        // replaces it wholesale (2, never 12). This must run after the
        // enable_numeric pass below, which would otherwise clear the pristine
        // state.
        line_form
            .discount_value
            .update(cx, |input, cx| input.set_content("0", cx));
        for gst in [&line_form.sgst, &line_form.cgst, &line_form.igst] {
            gst.update(cx, |input, cx| input.set_content("0", cx));
        }
        for numeric in [
            &line_form.qty,
            &line_form.rate,
            &line_form.discount_value,
            &line_form.sgst,
            &line_form.cgst,
            &line_form.igst,
            &line_form.mrp,
            &line_form.selling_price,
            &line_form.stickers,
        ] {
            enable_numeric(numeric, cx);
        }
        line_form.qty.update(cx, |input, cx| {
            input.set_content("1", cx);
            input.set_numeric_pristine_default(cx);
        });

        let supplier = SupplierForm {
            invoice_number: text_input(cx, "Supplier invoice no."),
            bill_date: text_input(cx, "dd/mm/yyyy"),
            supplier_name: text_input(cx, "Supplier / party name"),
            contact: text_input(cx, "Phone"),
            gstin: {
                let gstin = text_input(cx, "GSTIN · 15 characters");
                gstin.update(cx, |input, cx| input.set_uppercase(true, cx));
                gstin
            },
            email: text_input(cx, "Optional email"),
            address: text_input(cx, "Supplier address"),
        };
        // The invoice date defaults to the local database's today so a new bill
        // rarely needs the field retyped; reopening a saved draft overwrites it
        // from the stored value.
        let initial_today = local_store
            .as_ref()
            .and_then(|store| store.today_local_date().ok());
        if let Some(today) = &initial_today {
            supplier.bill_date.update(cx, |input, cx| {
                input.set_content(today.clone(), cx);
            });
        }

        let bill_discount_value = text_input(cx, "0");
        bill_discount_value.update(cx, |input, cx| input.set_content("0", cx));
        let freight = text_input(cx, "0.00");
        freight.update(cx, |input, cx| input.set_content("0.00", cx));
        let roundoff = text_input(cx, "Auto (blank)");
        // Deliberately left blank: a blank round-off means "automatic nearest
        // rupee". A restored "0.00" is a manual signed adjustment and stays
        // manual, so old drafts are not silently reinterpreted.
        let search = text_input(cx, "Search bills by invoice or supplier…");
        let search_from = text_input(cx, "dd/mm/yyyy");
        let search_to = text_input(cx, "dd/mm/yyyy");
        for numeric in [&bill_discount_value, &freight, &roundoff] {
            enable_numeric(numeric, cx);
        }
        // No payment row is added automatically. A new bill starts unpaid; the
        // user adds Cash/Bank/UPI rows explicitly via "Add payment source".

        // Stable device identity for item-create and audit attribution. Persisted in the
        // raw snapshot; a restart never regenerates it. The display name is
        // derived from the id so re-registration is byte-identical.
        let device_id = Uuid::new_v4();
        let device_display_name = format!("Device-{}", &device_id.to_string()[..8]);
        // Connection fields come only from device-local sync_state. A PIN is
        // never read from or written to storage; the field starts empty.
        let sync_panel =
            sync_panel::SyncPanelState::new(cx, local_store.as_ref(), &device_display_name);
        let server_panel = server_panel::ServerPanelState::new(cx, &database_path);
        // Startup gate: with no configured sync server the app opens on the
        // Sync page (connect + sign-in). "Close sync"/Escape returns to
        // Purchases; a successful sign-in also lands there.
        let has_server = local_store
            .as_ref()
            .and_then(|store| store.sync_state_get("sync_server").ok().flatten())
            .is_some_and(|value| !value.trim().is_empty());
        Self {
            supplier,
            supplier_party_id: None,
            supplier_linked_name: None,
            supplier_saved: None,
            auto_bill_date: initial_today,
            line_form,
            lines: Vec::new(),
            next_seq: 1,
            edit_seq: None,
            editor_backup: None,
            hidden_size_name: None,
            item_group: ItemGroup::Books,
            payment_mode: PaymentMode::Cash,
            item_discount_mode: DiscountMode::Percent,
            tax_mode: TaxMode::SgstCgst,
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
            search_has_more: false,
            search_load_scheduled: false,
            search_popup_clicked: false,
            barcode_autofill_query: None,
            invoice_matches: Vec::new(),
            invoice_error: None,
            invoice_highlight: 0,
            payments: Vec::new(),
            payments_touched: false,
            syncing_payment_defaults: false,
            completed_revision: None,
            frozen_completion: None,
            pending_complete: None,
            pending_duplicate_complete: None,
            frozen_calculation: None,
            frozen_pricing_fingerprint: None,
            database_path,
            retry_database_focus: focus_handle(cx),
            history_focus: focus_handle(cx),
            search_apply_focus: focus_handle(cx),
            search_today_focus: focus_handle(cx),
            search_all_dates_focus: focus_handle(cx),
            search_load_more_focus: focus_handle(cx),
            show_history: false,
            history: Vec::new(),
            nav_page: if has_server {
                NavPage::Purchases
            } else {
                NavPage::Sync
            },
            sidebar_open: false,
            sidebar_pinned: false,
            sidebar_toggle_focus: focus_handle(cx),
            purchases_nav_focus: focus_handle(cx),
            sync_toggle_focus: focus_handle(cx),
            sync_panel,
            server_toggle_focus: focus_handle(cx),
            server_panel,
            document_id: Uuid::new_v4(),
            typed_revision: 0,
            device_id,
            device_display_name,
            device_registered: false,
            pending_save: None,
            save_conflict: None,
            pending_item_create: None,
            pending_duplicate_add: None,
    pending_duplicate_supplier: None,
    supplier_duplicate_confirmed: false,
            pending_reopen: None,
            pending_new_bill: false,
            loading_document: false,
            payment_cash_focus: focus_handle(cx),
            payment_credit_focus: focus_handle(cx),
            group_focus: focus_handle(cx),
            item_discount_mode_focus: focus_handle(cx),
            tax_mode_focus: focus_handle(cx),
            bill_discount_mode_focus: focus_handle(cx),
            add_item_focus: focus_handle(cx),
            cancel_edit_focus: focus_handle(cx),
            clear_entry_focus: focus_handle(cx),
            save_draft_focus: focus_handle(cx),
            final_save_focus: focus_handle(cx),
            duplicate_confirm_focus: focus_handle(cx),
            duplicate_cancel_focus: focus_handle(cx),
            supplier_duplicate_confirm_focus: focus_handle(cx),
            supplier_duplicate_cancel_focus: focus_handle(cx),
            add_payment_focus: focus_handle(cx),
            help_focus: focus_handle(cx),
            supplier_details_focus: focus_handle(cx),
            supplier_create_focus: focus_handle(cx),
            new_bill_focus: focus_handle(cx),
            new_bill_confirm_focus: focus_handle(cx),
            new_bill_cancel_focus: focus_handle(cx),
            reopen_focus: focus_handle(cx),
            reopen_cancel_focus: focus_handle(cx),
            party_matches: Vec::new(),
            party_highlight: 0,
            party_error: None,
            item_matches: Vec::new(),
            item_highlight: 0,
            item_error: None,
            status: "Session draft ready. Item and bill amounts preview live from the entered values. Raw fields autosave locally; use Save bill draft to store a typed draft. An explicit Add can create an item master; bill completion, stock, ledger, supplier balance and accounting/default updates are not implemented in this build.".to_string(),
            status_kind: StatusKind::Info,
            toast: None,
            toast_generation: 0,
            form_error: None,
            show_help: false,
            show_supplier_details: true,
            build_note,
            local_store,
            search_results: Vec::new(),
            search_error: None,
            search_checked: false,
            result_focuses: Vec::new(),
            draft_store,
            draft_revision: 0,
            autosave_enabled: has_store,
            autosave_note: if has_store {
                "Local session draft store ready".to_string()
            } else {
                "Memory only — local draft store unavailable".to_string()
            },
            autosave_error: None,
            last_snapshot: None,
            baseline_snapshot: None,
        }
    }

    /// Load the previous local session snapshot, then start observing every raw
    /// field so every text edit is persisted. Called after the entity exists.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        let loaded = self.draft_store.as_ref().map(|store| store.load(DRAFT_KEY));
        let mut save_defaults = false;
        match loaded {
            Some(Ok(Some((revision, value)))) => {
                self.restore_from_value(&value, cx);
                self.draft_revision = revision;
                // Record the restored snapshot so notifications raised while
                // restoring cannot re-save identical content.
                let snapshot = self.build_snapshot(cx);
                self.last_snapshot = Some(snapshot.clone());
                self.baseline_snapshot = Some(snapshot);
                self.autosave_note = format!("Restored local draft revision {revision}");
                self.status = format!(
                    "Restored local session draft (revision {revision}). Nothing was posted."
                );
                self.status_kind = StatusKind::Info;
            }
            Some(Ok(None)) => {
                self.autosave_note = "New local session draft".to_string();
                save_defaults = true;
            }
            Some(Err(error)) => {
                self.autosave_enabled = false;
                self.autosave_error = Some(error.to_string());
                self.autosave_note = "Autosave paused after load error".to_string();
                self.status = format!(
                    "Could not load the local session draft: {error}. Inputs are still editable; autosave is paused."
                );
                self.status_kind = StatusKind::Warning;
            }
            None => {
                self.autosave_enabled = false;
                self.autosave_note = "Memory only — local draft store unavailable".to_string();
                self.status = "Local draft store unavailable; this session is memory-only. Inputs stay editable but will not survive a restart. Nothing was posted.".to_string();
                self.status_kind = StatusKind::Warning;
            }
        }

        self.install_observers(cx);
        if save_defaults && self.autosave_enabled {
            self.autosave(cx);
        }
        // Establish a clean baseline so reopening a saved draft only prompts when
        // the working draft really differs from what was last acknowledged.
        if self.baseline_snapshot.is_none() {
            self.baseline_snapshot = Some(self.build_snapshot(cx));
        }
        // Browse today's bills by default, then filter by invoice/supplier and an
        // optional explicit date range. Bills with blank invoice numbers can
        // still be found by supplier name.
        self.initialize_search_range(cx);
        self.refresh_saved_search(cx);
        let has_server = self
            .local_store
            .as_ref()
            .and_then(|store| store.sync_state_get("sync_server").ok().flatten())
            .is_some_and(|value| !value.trim().is_empty());
        if !has_server {
            self.discover_sync_server(true, cx);
        }
        cx.notify();
    }

    /// Default the saved-bill dropdown to the local business day. A missing or
    /// unreadable store leaves both bounds blank (all dates) so the search is
    /// still usable; the DB-unavailable banner explains the missing catalog.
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

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.nav_page {
            NavPage::Sync => self.sync_panel.focus_initial(window, cx),
            NavPage::Server => self.server_panel.focus_initial(window, cx),
            NavPage::Purchases => window.focus(&self.line_form.barcode.read(cx).handle()),
        }
    }

    /// Show the purchase **entry** workspace and focus its barcode field.
    ///
    /// Used by the application shell when the Purchase entry page tab (top strip
    /// or app sidebar) is activated and on startup, so a plain start shows the
    /// entry form rather than the Sync/Server panels. The shell also uses it when
    /// the already-active Purchase entry tab is clicked again.
    pub fn show_entry_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.nav_page = NavPage::Purchases;
        self.focus_initial(window, cx);
        cx.notify();
    }

    /// Show the Sync page (never toggle it closed) and focus its server field.
    ///
    /// Mirrors the show branch of `toggle_sync` so the shell-owned sidebar can
    /// reach the same page as the old in-page rail. Clicking Sync while already
    /// on the Sync page is a no-op that only keeps focus where it is.
    pub fn show_sync_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_page == NavPage::Sync {
            return;
        }
        // Cached counts/token state can change from CLI or another process.
        let _ = self.refresh_sync_cached();
        self.nav_page = NavPage::Sync;
        cx.notify();
        self.sync_panel.focus_server(window, cx);
    }

    /// Show the Server page (never toggle it closed) and focus its bind field.
    /// Clicking Server while already on the Server page is a no-op.
    pub fn show_server_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_page == NavPage::Server {
            return;
        }
        self.nav_page = NavPage::Server;
        self.server_panel.focus_bind_ip(window, cx);
        cx.notify();
    }

    /// Whether the Sync page is the visible purchase page.
    pub fn on_sync_page(&self) -> bool {
        self.nav_page == NavPage::Sync
    }

    /// Whether the Server page is the visible purchase page.
    pub fn on_server_page(&self) -> bool {
        self.nav_page == NavPage::Server
    }

    /// Whether the embedded sync server is running on this device. Shown as the
    /// Server row's subtitle in the shell sidebar.
    pub fn server_is_running(&self) -> bool {
        self.server_panel.is_running()
    }

    fn install_observers(&mut self, cx: &mut Context<Self>) {
        let mut entities = vec![
            self.supplier.invoice_number.clone(),
            self.supplier.bill_date.clone(),
            self.supplier.contact.clone(),
            self.supplier.gstin.clone(),
            self.supplier.email.clone(),
            self.supplier.address.clone(),
            self.line_form.barcode.clone(),
            self.line_form.size.clone(),
            self.line_form.hsn.clone(),
            self.line_form.qty.clone(),
            self.line_form.rate.clone(),
            self.line_form.discount_value.clone(),
            self.line_form.igst.clone(),
            self.line_form.mrp.clone(),
            self.line_form.selling_price.clone(),
            self.line_form.stickers.clone(),
            self.line_form.custom_group.clone(),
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

        // Any bill-date value that differs from the auto-filled text marks the
        // date as user/stored, so midnight rollover must not move it.
        let bill_date = self.supplier.bill_date.clone();
        cx.observe(&bill_date, |this, _, cx| {
            this.note_bill_date_changed(cx);
            cx.notify();
        })
        .detach();

        // Supplier name drives the party autocomplete and clears a stale link
        // the moment the text no longer matches the chosen party.
        let supplier_name = self.supplier.supplier_name.clone();
        cx.observe(&supplier_name, |this, _, cx| {
            this.refresh_party_matches(cx);
            this.autosave(cx);
            cx.notify();
        })
        .detach();

        // Every identity-bearing supplier field invalidates the green "saved"
        // state when it changes away from the saved snapshot. A second observer
        // is used (the generic autosave loop above cannot tell which field
        // fired) and unrelated edits never reach this path.
        for entity in [
            self.supplier.supplier_name.clone(),
            self.supplier.contact.clone(),
            self.supplier.gstin.clone(),
            self.supplier.email.clone(),
            self.supplier.address.clone(),
        ] {
            cx.observe(&entity, |this, _, cx| {
                this.clear_supplier_saved_if_changed(cx);
            })
            .detach();
        }

        // The invoice number drives a saved-bill dropdown; picking one prefills
        // the invoice number and the supplier identity from that bill.
        let invoice_number = self.supplier.invoice_number.clone();
        cx.observe(&invoice_number, |this, _, cx| {
            this.refresh_invoice_matches(cx);
            this.autosave(cx);
            cx.notify();
        })
        .detach();

        // Item name drives the item autocomplete and clears a stale catalog link
        // on free typing so two same-named items stay distinct.
        let item_name = self.line_form.item_name.clone();
        cx.observe(&item_name, |this, _, cx| {
            this.refresh_item_matches(cx);
            this.autosave(cx);
            cx.notify();
        })
        .detach();

        // Barcode/HSN are identity-bearing. Editing either after a catalog
        // selection clears the old item_id so the line cannot be linked to one
        // item while carrying another item's identifier text.
        let barcode = self.line_form.barcode.clone();
        cx.observe(&barcode, |this, _, cx| {
            this.clear_stale_item_link_if_identifier_changed(cx);
            // A stored barcode/ISBN fills the pending line immediately; the
            // dropdown offers the substring matches for everything else.
            this.autofill_line_from_barcode(cx);
            this.refresh_item_matches_from_barcode(cx);
            this.autosave(cx);
            cx.notify();
        })
        .detach();
        let hsn = self.line_form.hsn.clone();
        cx.observe(&hsn, |this, _, cx| {
            this.clear_stale_item_link_if_identifier_changed(cx);
            this.autosave(cx);
            cx.notify();
        })
        .detach();

        // Saved-bill search is a live read against the inventory database.
        let search = self.search.clone();
        cx.observe(&search, |this, _, cx| {
            this.refresh_search(cx);
            cx.notify();
        })
        .detach();

        // SGST and CGST mirror one another. Equality check stops recursion after
        // one update; IGST is a separate mutually exclusive mode.
        let sgst = self.line_form.sgst.clone();
        let cgst = self.line_form.cgst.clone();
        cx.observe(&sgst, |this, _, cx| {
            if this.loading_document {
                cx.notify();
                return;
            }
            let sgst_value = this.line_form.sgst.read(cx).content().to_string();
            let cgst_value = this.line_form.cgst.read(cx).content().to_string();
            if sgst_value != cgst_value {
                this.line_form
                    .cgst
                    .update(cx, |input, cx| input.set_content(sgst_value, cx));
            }
            this.autosave(cx);
            cx.notify();
        })
        .detach();
        cx.observe(&cgst, |this, _, cx| {
            if this.loading_document {
                cx.notify();
                return;
            }
            let cgst_value = this.line_form.cgst.read(cx).content().to_string();
            let sgst_value = this.line_form.sgst.read(cx).content().to_string();
            if cgst_value != sgst_value {
                this.line_form
                    .sgst
                    .update(cx, |input, cx| input.set_content(cgst_value, cx));
            }
            this.autosave(cx);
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
        // fingerprint will decide reuse on the next explicit Complete click.
        self.pending_duplicate_complete = None;
    }

    /// Map the item editor's raw text onto the parent pricing API. This is the
    /// only place the form becomes numbers; the pricing error is returned
    /// untouched so the caller can name the failing field.
    fn form_line_amounts(&self, cx: &App) -> Result<LineAmounts, PriceError> {
        let rate = self.line_form.rate.read(cx).content().to_string();
        let qty_raw = self.line_form.qty.read(cx).content();
        let qty = effective_quantity(&qty_raw).to_string();
        let discount = self.line_form.discount_value.read(cx).content().to_string();
        let sgst = self.line_form.sgst.read(cx).content().to_string();
        let cgst = self.line_form.cgst.read(cx).content().to_string();
        let igst = self.line_form.igst.read(cx).content().to_string();
        let gst = match self.tax_mode {
            TaxMode::SgstCgst => GstInput::Split {
                sgst: &sgst,
                cgst: &cgst,
            },
            TaxMode::Igst => GstInput::Integrated(&igst),
        };
        pricing::line_amounts(&LineInput {
            vendor_rate: &rate,
            quantity: &qty,
            discount_kind: self.item_discount_mode.pricing_kind(),
            discount: &discount,
            gst,
        })
    }

    /// Live preview for the item fields before Add. A missing vendor rate is
    /// reported as `Incomplete` (a calm state) rather than an error; a blank
    /// quantity is priced as its default 1.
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

    /// Bill totals from every saved line plus the current bill adjustments. A
    /// single invalid restored line blocks the total rather than silently
    /// dropping that line from the sum. A row being edited is still counted from
    /// its saved `lines` entry until an explicit Update.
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

    /// A blank round-off field means automatic nearest-rupee rounding; any
    /// typed value, including zero, is a manual signed adjustment.
    fn roundoff_is_auto(&self, cx: &App) -> bool {
        self.roundoff.read(cx).content().trim().is_empty()
    }

    /// Read the shared editor once so validation, duplicate checks, and line
    /// construction all agree on the same values.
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
            custom_group: self
                .line_form
                .custom_group
                .read(cx)
                .content()
                .trim()
                .to_string(),
            size: self.line_form.size.read(cx).content().to_string(),
            hsn: self.line_form.hsn.read(cx).content().to_string(),
            qty: effective_quantity(&self.line_form.qty.read(cx).content()).to_string(),
            rate: self.line_form.rate.read(cx).content().to_string(),
            discount_value: self.line_form.discount_value.read(cx).content().to_string(),
            sgst: self.line_form.sgst.read(cx).content().to_string(),
            cgst: self.line_form.cgst.read(cx).content().to_string(),
            igst: self.line_form.igst.read(cx).content().to_string(),
            mrp: self.line_form.mrp.read(cx).content().to_string(),
            selling_price: self.line_form.selling_price.read(cx).content().to_string(),
            stickers: self
                .line_form
                .stickers
                .read(cx)
                .content()
                .trim()
                .to_string(),
        }
    }

    /// Validate the editor and price the line. The error names the exact field
    /// so the caller can focus it; nothing is silently zeroed.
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
        if !values.stickers.is_empty() && !is_non_negative_integer(&values.stickers) {
            return Err(EditorError {
                field: FocusField::Stickers,
                message: "Sticker quantity must be a non-negative whole number.".to_string(),
            });
        }
        if self.item_group == ItemGroup::Custom && values.custom_group.is_empty() {
            return Err(EditorError {
                field: FocusField::CustomGroup,
                message: "Enter a custom group name when Custom is selected.".to_string(),
            });
        }
        let gst = match self.tax_mode {
            TaxMode::SgstCgst => GstInput::Split {
                sgst: &values.sgst,
                cgst: &values.cgst,
            },
            TaxMode::Igst => GstInput::Integrated(&values.igst),
        };
        pricing::line_amounts(&LineInput {
            vendor_rate: &values.rate,
            quantity: &values.qty,
            discount_kind: self.item_discount_mode.pricing_kind(),
            discount: &values.discount_value,
            gst,
        })
        .map_err(|error| EditorError {
            field: focus_field_for_price_error(error.field, self.tax_mode),
            message: error.to_string(),
        })
    }

    fn resolved_group(&self, custom_group: &str) -> String {
        if self.item_group == ItemGroup::Custom {
            custom_group.to_string()
        } else {
            self.item_group.label().to_string()
        }
    }

    /// Build a row from the (already validated) editor values. `barcode` is
    /// passed separately because Add may generate one for a blank field while
    /// Update never regenerates.
    fn line_from_values(
        &self,
        seq: u64,
        values: &EditorValues,
        barcode: String,
        cx: &mut Context<Self>,
    ) -> DraftLine {
        DraftLine {
            seq,
            barcode,
            group: self.resolved_group(&values.custom_group),
            custom_group: values.custom_group.clone(),
            item_name: values.name.clone(),
            size: values.size.clone(),
            hsn: values.hsn.clone(),
            qty: values.qty.clone(),
            rate: values.rate.clone(),
            discount_mode: self.item_discount_mode,
            discount_value: values.discount_value.clone(),
            tax_mode: self.tax_mode,
            sgst: values.sgst.clone(),
            cgst: values.cgst.clone(),
            igst: values.igst.clone(),
            mrp: values.mrp.clone(),
            selling_price: values.selling_price.clone(),
            stickers: values.stickers.clone(),
            item_id: self.line_form.item_id,
            identity: self.line_form.identity,
            remove_focus: focus_handle(cx),
        }
    }

    fn focus_field(&self, field: FocusField, window: &mut Window, cx: &App) {
        let handle = match field {
            FocusField::Barcode => self.line_form.barcode.read(cx).handle(),
            FocusField::Name => self.line_form.item_name.read(cx).handle(),
            FocusField::Group => self.group_focus.clone(),
            FocusField::CustomGroup => self.line_form.custom_group.read(cx).handle(),
            FocusField::Hsn => self.line_form.hsn.read(cx).handle(),
            FocusField::Qty => self.line_form.qty.read(cx).handle(),
            FocusField::Rate => self.line_form.rate.read(cx).handle(),
            FocusField::Discount => self.line_form.discount_value.read(cx).handle(),
            FocusField::Sgst => self.line_form.sgst.read(cx).handle(),
            FocusField::Cgst => self.line_form.cgst.read(cx).handle(),
            FocusField::Igst => self.line_form.igst.read(cx).handle(),
            FocusField::Mrp => self.line_form.mrp.read(cx).handle(),
            FocusField::Selling => self.line_form.selling_price.read(cx).handle(),
            FocusField::Stickers => self.line_form.stickers.read(cx).handle(),
            FocusField::Date => self.supplier.bill_date.read(cx).handle(),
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

    /// Refresh explicit search only; there is no automatic recent list. The
    /// result list is paged: the first query loads today's bills (or the applied
    /// range) 50 at a time, and the scroll handler appends another 50 near the
    /// end.
    fn refresh_saved_search(&mut self, cx: &mut Context<Self>) {
        self.refresh_search(cx);
    }

    fn refresh_search(&mut self, cx: &mut Context<Self>) {
        self.search_has_more = false;
        self.search_results.clear();
        self.result_focuses.clear();
        self.search_scroll.scroll_to_item(0);
        self.load_search_page(true, cx);
    }

    /// Validate the typed From/To fields and apply them to the next query. The
    /// text itself is never rewritten here, so a partially typed date is not
    /// mangled; an error asks for a complete dd/mm/yyyy date instead.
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
        if let (Some(from), Some(to)) = (from.as_deref(), to.as_deref()) {
            let from_key = date::parse_day_first(from).ok();
            let to_key = date::parse_day_first(to).ok();
            if let (Some(from_key), Some(to_key)) = (from_key, to_key) {
                let from_order = (from_key.year, from_key.month, from_key.day);
                let to_order = (to_key.year, to_key.month, to_key.day);
                if from_order > to_order {
                    self.search_error =
                        Some("From date is after To date. Swap them or clear both.".to_string());
                    self.search_checked = true;
                    self.search_has_more = false;
                    cx.notify();
                    return;
                }
            }
        }
        self.search_range_from = from;
        self.search_range_to = to;
        self.refresh_search(cx);
        cx.notify();
    }

    /// Apply the local business day as both bounds; this is the default browse
    /// mode and the quickest way back from a wider range.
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

    /// Clear both bounds so the current fragment searches every saved date.
    fn apply_search_all_dates(&mut self, cx: &mut Context<Self>) {
        self.search_range_from = None;
        self.search_range_to = None;
        self.search_from.update(cx, |input, cx| input.clear(cx));
        self.search_to.update(cx, |input, cx| input.clear(cx));
        self.refresh_search(cx);
        cx.notify();
    }

    /// Load one page. `reset` starts at offset zero; otherwise the page is
    /// appended to the rows already on screen.
    fn load_search_page(&mut self, reset: bool, cx: &mut Context<Self>) {
        self.search_checked = true;
        let fragment = self.search.read(cx).content().trim().to_string();
        let offset = if reset { 0 } else { self.search_results.len() };
        let existing: std::collections::HashSet<Uuid> = self
            .search_results
            .iter()
            .map(|row| row.document_id)
            .collect();
        let result = self.local_store.as_ref().map(|store| {
            store.search_purchase_documents_in_range(
                &fragment,
                self.search_range_from.as_deref(),
                self.search_range_to.as_deref(),
                offset,
                BILL_SEARCH_PAGE_SIZE + 1,
            )
        });
        match result {
            Some(Ok(mut results)) => {
                let has_more = results.len() > BILL_SEARCH_PAGE_SIZE;
                results.truncate(BILL_SEARCH_PAGE_SIZE);
                if reset {
                    self.search_results = results;
                } else {
                    results.retain(|row| !existing.contains(&row.document_id));
                    self.search_results.extend(results);
                }
                self.search_has_more = has_more;
                self.search_error = None;
                self.ensure_result_focuses(cx);
            }
            Some(Err(error)) => {
                if reset {
                    self.search_results.clear();
                    self.result_focuses.clear();
                }
                self.search_error = Some(error.to_string());
                self.search_has_more = false;
            }
            None => {
                if reset {
                    self.search_results.clear();
                    self.result_focuses.clear();
                }
                self.search_error =
                    Some("local inventory database unavailable in this session".to_string());
                self.search_has_more = false;
            }
        }
    }

    fn load_more_search_results(&mut self, cx: &mut Context<Self>) {
        if !self.search_has_more {
            return;
        }
        self.load_search_page(false, cx);
        cx.notify();
    }

    /// Fetch the next page when the user scrolls into the last few rows. The
    /// short delay lets the scroll offset settle before asking the handle for
    /// the bottom visible row.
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

    /// Saved-bill suggestions for the text typed into the invoice-number
    /// field. Matching is the same bounded invoice-fragment search as the top
    /// search bar, over every date, excluding the document already open.
    fn refresh_invoice_matches(&mut self, cx: &mut Context<Self>) {
        if self.loading_document {
            return;
        }
        let query = self
            .supplier
            .invoice_number
            .read(cx)
            .content()
            .trim()
            .to_string();
        if query.is_empty() {
            self.invoice_matches.clear();
            self.invoice_error = None;
            return;
        }
        let result = self.local_store.as_ref().map(|store| {
            store.search_purchase_documents_in_range(&query, None, None, 0, SUGGESTION_LIMIT)
        });
        match result {
            Some(Ok(matches)) => {
                self.invoice_matches = matches
                    .into_iter()
                    .filter(|bill| bill.document_id != self.document_id)
                    .collect();
                self.invoice_error = None;
            }
            Some(Err(error)) => {
                self.invoice_matches.clear();
                self.invoice_error = Some(error.to_string());
            }
            None => {
                self.invoice_matches.clear();
                self.invoice_error = None;
            }
        }
    }

    /// Prefill the invoice number's bill identity: supplier party link, name,
    /// contacts, and the invoice number itself. Lines, dates and payments of
    /// the working bill are never touched.
    fn select_invoice(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(bill) = self.invoice_matches.get(index).cloned() else {
            return;
        };
        self.invoice_matches.clear();
        if self.document_id == bill.document_id {
            return;
        }
        let loaded = self
            .local_store
            .as_ref()
            .map(|store| store.load_purchase_document(bill.document_id));
        // The field writes below re-fire the invoice observer; the loading
        // guard keeps the prefill from immediately re-querying and reopening
        // the dropdown.
        self.loading_document = true;
        let loaded = match loaded {
            Some(Ok(Some(loaded))) => loaded,
            _ => {
                self.loading_document = false;
                self.invoice_error = Some(format!(
                    "Saved bill {} could not be opened for prefill.",
                    bill.supplier_invoice_number
                ));
                cx.notify();
                return;
            }
        };
        let capture = loaded.document.capture.clone();
        let prefill_error =
            self.fill_supplier_from_capture(&capture, &loaded.party_display, cx);
        self.loading_document = false;
        if let Some(error) = prefill_error {
            self.invoice_error = Some(error);
        } else {
            self.invoice_error = None;
        }
        self.status = format!(
            "Prefilled supplier {} and invoice {} from the saved bill; items, date and payments of the current bill were not changed.",
            self.supplier.supplier_name.read(cx).content(),
            capture.supplier_invoice_number
        );
        self.status_kind = StatusKind::Info;
        self.autosave(cx);
        cx.notify();
    }

    /// Write one capture's supplier identity into the form. Returns an error
    /// text on internal failure instead of half-filling the fields.
    fn fill_supplier_from_capture(
        &mut self,
        capture: &PurchaseCapture,
        party_display: &PartyDisplay,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let (name, contact, address, gstin, email) = match party_display {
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
                capture.supplier.contact.clone(),
                capture.supplier.address.clone(),
                capture.supplier.gstin.clone(),
                capture.supplier.email.clone(),
            ),
        };
        self.supplier_party_id = capture.supplier.party_id;
        self.supplier_saved = None;
        self.supplier_linked_name = capture
            .supplier
            .party_id
            .map(|_| name.clone())
            .filter(|name| !name.trim().is_empty());
        set_text(&self.supplier.supplier_name, name, cx);
        set_text(&self.supplier.contact, contact, cx);
        set_text(&self.supplier.address, address, cx);
        set_text(&self.supplier.gstin, gstin, cx);
        set_text(&self.supplier.email, email, cx);
        set_text(
            &self.supplier.invoice_number,
            capture.supplier_invoice_number.clone(),
            cx,
        );
        None
    }

    fn refresh_party_matches(&mut self, cx: &mut Context<Self>) {
        if self.loading_document {
            return;
        }
        let query = self
            .supplier
            .supplier_name
            .read(cx)
            .content()
            .trim()
            .to_string();
        if let Some(linked) = self.supplier_linked_name.clone() {
            if query != linked {
                self.supplier_linked_name = None;
                self.supplier_party_id = None;
                self.supplier_saved = None;
            }
        }
        if query.is_empty() || self.supplier_linked_name.is_some() {
            self.party_matches.clear();
            self.party_highlight = 0;
            self.party_error = None;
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
                self.party_matches = catalog::filter_parties(&query, &suggestions);
                self.party_error = None;
            }
            Some(Err(error)) => {
                self.party_matches.clear();
                self.party_error = Some(error.to_string());
            }
            None => {
                self.party_matches.clear();
                self.party_error = None;
            }
        }
        self.party_highlight = 0;
    }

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
                self.line_form.linked_hsn = None;
                self.pending_item_create = None;
            }
        }
        // The hidden compatibility size belongs to the previous identity; an
        // explicit item-name edit drops it so it is never carried onto a
        // different item. It is otherwise preserved untouched.
        if let Some(base_name) = self.hidden_size_name.clone() {
            if query != base_name {
                self.line_form.size.update(cx, |input, cx| input.clear(cx));
                self.hidden_size_name = None;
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

    /// Search suggestions for one explicit query, whether typed into the item
    /// name or into the barcode/ISBN box. Fills `item_matches` from the catalog
    /// plus rows already added this session; the caller decides when the list
    /// is cleared.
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
            hsn: line.hsn.clone(),
            group: line.group.clone(),
            custom_group: line.custom_group.clone(),
            identity: line.identity,
        }));
        let session = catalog::dedupe_session_against_catalog(&catalog_suggestions, session);
        let mut suggestions = catalog_suggestions;
        suggestions.extend(session);
        self.item_matches = catalog::filter_items(query, &suggestions);
        self.item_highlight = 0;
    }

    /// Typing in the barcode/ISBN box also drives the suggestion dropdown: an
    /// exactly stored barcode autofills silently (see
    /// `autofill_line_from_barcode`), and anything else offers the substring
    /// matches for picking. A linked item (autofilled or just selected) clears
    /// the dropdown.
    fn refresh_item_matches_from_barcode(&mut self, cx: &mut Context<Self>) {
        if self.loading_document {
            return;
        }
        let clear = self.line_form.linked_barcode.is_some()
            || self
                .line_form
                .barcode
                .read(cx)
                .content()
                .trim()
                .is_empty();
        if clear {
            self.item_matches.clear();
            self.item_highlight = 0;
            self.item_error = None;
            return;
        }
        let query = self
            .line_form
            .barcode
            .read(cx)
            .content()
            .trim()
            .to_string();
        self.refresh_item_matches_for_query(&query);
    }

    /// Barcode changes clear the selected identity. HSN is deliberately editable
    /// on that same item; its default updates only when the bill is completed.
    fn clear_stale_item_link_if_identifier_changed(&mut self, cx: &Context<Self>) {
        if self.loading_document || self.line_form.item_id.is_none() {
            return;
        }
        let barcode = self.line_form.barcode.read(cx).content().to_string();
        let barcode_changed = self.line_form.linked_barcode.as_deref().unwrap_or("") != barcode;
        if !barcode_changed {
            return;
        }
        self.line_form.item_id = None;
        self.line_form.identity = IdentityResolution::Unresolved;
        self.line_form.linked_name = None;
        self.line_form.linked_barcode = None;
        self.line_form.linked_hsn = None;
        self.pending_item_create = None;
        self.status = "Barcode changed after selecting an item; the old catalog link was cleared. Select the intended item or use Add for the new identity.".to_string();
        self.status_kind = StatusKind::Info;
    }

    /// Actionable reason Add/Update must not touch catalog or row data.
    fn commit_block_reason(&self) -> Option<String> {
        if let Some(conflict) = &self.save_conflict {
            return Some(format!(
                "Add/Update is paused: saved bill {} changed to revision {} while this window expected revision {}. Nothing was created or overwritten. Search by invoice or supplier (Ctrl+F), then reopen the latest revision to review it; entered values remain here.",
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
                    "the local session draft store is unavailable".to_string()
                } else {
                    "local autosave is paused".to_string()
                }
            });
            return Some(format!(
                "Add/Update is paused because the local session draft is not durable: {detail}. Entered values remain in this window. Save bill draft can still store the typed document when the local inventory DB is available; otherwise reopen the latest saved draft or restart after the local draft store is available. No catalog item was created."
            ));
        }
        None
    }

    /// The current identity-bearing supplier fields, trimmed. Used to decide
    /// whether a repeat save is a no-op and whether the green saved state is
    /// still valid.
    fn supplier_identity(&self, cx: &App) -> PartyIdentity {
        let name = self.supplier.supplier_name.read(cx).content().to_string();
        let phone = self.supplier.contact.read(cx).content().to_string();
        let gstin = self.supplier.gstin.read(cx).content().to_string();
        let email = self.supplier.email.read(cx).content().to_string();
        let address = self.supplier.address.read(cx).content().to_string();
        PartyIdentity::from_parts(&name, &phone, &gstin, &email, &address)
    }

    /// Drop the green "saved" state the moment any identity-bearing field
    /// differs from the saved snapshot. Unrelated edits (bill date, invoice
    /// number, line items) never reach this path.
    fn clear_supplier_saved_if_changed(&mut self, cx: &mut Context<Self>) {
        let Some(saved) = self.supplier_saved.clone() else {
            return;
        };
        if self.supplier_identity(cx) != saved {
            self.supplier_saved = None;
            cx.notify();
        }
    }

    fn select_party(&mut self, index: usize, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(party) = self.party_matches.get(index).cloned() else {
            return;
        };
        // Selecting/deselecting a linked party is an explicit identity change;
        // the green saved state belongs to the previous form identity.
        self.supplier_saved = None;
        self.supplier_party_id = Some(party.party_id);
        self.supplier_linked_name = Some(party.name.clone());
        self.supplier
            .supplier_name
            .update(cx, |input, cx| input.set_content(party.name.clone(), cx));
        // Set every contact field, including blanks, so switching suppliers
        // cannot leave the previous party's phone/GSTIN/email/address behind.
        self.supplier
            .contact
            .update(cx, |input, cx| input.set_content(party.phone.clone(), cx));
        self.supplier
            .gstin
            .update(cx, |input, cx| input.set_content(party.gstin.clone(), cx));
        self.supplier
            .email
            .update(cx, |input, cx| input.set_content(party.email.clone(), cx));
        self.supplier
            .address
            .update(cx, |input, cx| input.set_content(party.address.clone(), cx));
        self.party_matches.clear();
        self.party_highlight = 0;
        self.autosave(cx);
        cx.notify();
    }

    /// Explicit supplier catalog create. This is intentionally not called by
    /// autosave, typing, or Save bill draft. It writes a party master row and
    /// links the exact new party. It is optional: completion also creates new
    /// suppliers atomically when the user has not selected a catalog identity.
    fn create_supplier_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.validate_supplier_fields(window, cx) {
            return;
        }
        let name = match catalog_supplier_name(
            &self.supplier.supplier_name.read(cx).content().to_string(),
        ) {
            Some(name) => name,
            None => {
                self.status = "Enter a supplier name before saving a supplier to the catalog. No supplier was created.".to_string();
                self.status_kind = StatusKind::Warning;
                self.form_error = Some(self.status.clone());
                cx.notify();
                return;
            }
        };
        if self.local_store.is_none() {
            self.status = "Supplier catalog unavailable: the local inventory database is not open in this session. No supplier was created.".to_string();
            self.status_kind = StatusKind::Warning;
            self.form_error = Some(self.status.clone());
            cx.notify();
            return;
        }

        let address_text = self.supplier.address.read(cx).content().to_string();
        let phone_text = self.supplier.contact.read(cx).content().to_string();
        let gstin_text = self.supplier.gstin.read(cx).content().to_string();
        let email_text = self.supplier.email.read(cx).content().to_string();
        let address = optional_catalog_text(&address_text);
        let phone = optional_catalog_text(&phone_text);
        let gstin = optional_catalog_text(&gstin_text);
        let email = optional_catalog_text(&email_text);

        // An exact catalog match (same name AND whole contact set) is linked
        // rather than duplicated, and an unchanged repeat click on the green
        // button is a no-op. Same-name parties with different contact details
        // remain separate records and are still created.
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
                    "Could not check existing supplier names: {error}. No supplier was created; entered values were kept."
                );
                self.status_kind = StatusKind::Error;
                self.form_error = Some(self.status.clone());
                cx.notify();
                return;
            }
        };
        let same_name_count = matches
            .iter()
            .filter(|matched| same_supplier_name(&matched.name, &name))
            .count();
        let current_identity = PartyIdentity::from_parts(
            &name,
            phone.as_deref().unwrap_or(""),
            gstin.as_deref().unwrap_or(""),
            email.as_deref().unwrap_or(""),
            address.as_deref().unwrap_or(""),
        );
        match party_save_plan(
            self.supplier_saved.as_ref(),
            &current_identity,
            &matches,
        ) {
            PartySavePlan::AlreadySaved => {
                self.supplier_duplicate_confirmed = false;
                self.pending_duplicate_supplier = None;
                self.form_error = None;
                self.status = format!(
                    "Supplier \"{name}\" is already saved to the catalog and linked to this bill. No duplicate was created."
                );
                self.status_kind = StatusKind::Info;
                self.show_toast(
                    format!("Supplier \"{name}\" is already saved · no duplicate created."),
                    StatusKind::Info,
                    cx,
                );
                self.autosave(cx);
                cx.notify();
                return;
            }
            PartySavePlan::LinkExisting { party_id } => {
                // Reuse the existing party instead of inserting a second row.
                self.supplier_party_id = Some(party_id);
                self.supplier_linked_name = Some(name.clone());
                self.supplier_saved = Some(current_identity.clone());
                self.supplier_duplicate_confirmed = false;
                self.pending_duplicate_supplier = None;
                self.form_error = None;
                self.status = format!(
                    "Supplier \"{name}\" already exists in the catalog (id {}); linked it to this bill instead of creating a duplicate.",
                    &party_id.to_string()[..8]
                );
                self.status_kind = StatusKind::Info;
                self.show_toast(
                    format!("Supplier \"{name}\" already existed · linked to this bill."),
                    StatusKind::Info,
                    cx,
                );
                self.refresh_party_matches(cx);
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
                    "Supplier was not saved to the catalog: {error}. Entered contact fields were kept; the bill link was not changed."
                );
                self.status_kind = StatusKind::Error;
                self.form_error = Some(self.status.clone());
                cx.notify();
                return;
            }
        };
        // Explicit catalog save is optional; when used, link the exact newly
        // created identity so final completion cannot create it a second time.
        self.supplier_party_id = Some(created_id);
        self.supplier_linked_name = Some(name.clone());
        self.supplier_saved = Some(current_identity);
        self.supplier_duplicate_confirmed = false;

        // Confirm searchability against the same read API the autocomplete uses.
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
            Ok(false) => " The record was created but was not confirmed in supplier search; reopen the search to check it.".to_string(),
            Err(error) => format!(
                " The record was created but searchability could not be confirmed: {error}."
            ),
        };
        let duplicate_note = if same_name_count > 0 {
            format!(
                " Warning: {same_name_count} existing supplier(s) already use this name; a separate record was created and nothing was merged."
            )
        } else {
            String::new()
        };
        self.status = format!(
            "Saved supplier \"{name}\" to the catalog (id {}).{duplicate_note}{search_note} Complete bill will reuse this supplier.",
            &created_id.to_string()[..8]
        );
        self.status_kind = if same_name_count > 0 || !searchable_ok {
            StatusKind::Warning
        } else {
            StatusKind::Info
        };
        let toast_kind = self.status_kind;
        self.show_toast(
            format!("Supplier \"{name}\" saved to the catalog."),
            toast_kind,
            cx,
        );
        self.form_error = None;
        self.refresh_party_matches(cx);
        self.autosave(cx);
        cx.notify();
    }

    fn validate_supplier_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use jainam_inventory::supplier_validation::{ContactField, validate_contacts};
        let result = validate_contacts(
            &self.supplier.contact.read(cx).content(),
            &self.supplier.gstin.read(cx).content(),
            &self.supplier.email.read(cx).content(),
        );
        match result {
            Ok(contacts) => {
                let name = self
                    .supplier
                    .supplier_name
                    .read(cx)
                    .content()
                    .trim()
                    .to_owned();
                set_text(&self.supplier.supplier_name, name, cx);
                set_text(
                    &self.supplier.contact,
                    contacts.phone.unwrap_or_default(),
                    cx,
                );
                set_text(&self.supplier.gstin, contacts.gstin.unwrap_or_default(), cx);
                set_text(&self.supplier.email, contacts.email.unwrap_or_default(), cx);
                true
            }
            Err(error) => {
                self.show_supplier_details = true;
                self.form_error = Some(error.to_string());
                self.status = error.to_string();
                self.status_kind = StatusKind::Error;
                let input = match error.field {
                    ContactField::Phone => &self.supplier.contact,
                    ContactField::Gstin => &self.supplier.gstin,
                    ContactField::Email => &self.supplier.email,
                };
                window.focus(&input.read(cx).handle());
                cx.notify();
                false
            }
        }
    }

    fn select_item(&mut self, index: usize, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.item_matches.get(index).cloned() else {
            return;
        };
        self.apply_item_suggestion(item, cx);
    }

    /// Fill the pending line from a chosen suggestion: the catalog identity
    /// link plus the name/barcode/HSN/group fields. Clears the suggestion list.
    fn apply_item_suggestion(
        &mut self,
        item: catalog::ItemSuggestion,
        cx: &mut Context<Self>,
    ) {
        self.line_form.item_id = item.item_id;
        self.line_form.identity = normalize_identity(item.item_id, item.identity);
        self.line_form.linked_name = Some(item.name.clone());
        self.line_form.linked_barcode = Some(item.barcode.clone());
        self.line_form.linked_hsn = Some(item.hsn.clone());
        self.pending_duplicate_add = None;
        self.line_form
            .item_name
            .update(cx, |input, cx| input.set_content(item.name.clone(), cx));

        // A selected suggestion fully replaces the identity-bearing fields.
        // Blank catalog values clear an old barcode/HSN instead of leaving the
        // previous item's data attached. The legacy item master has no size, so
        // the user's typed size is preserved and never invented.
        self.line_form
            .barcode
            .update(cx, |input, cx| input.set_content(item.barcode.clone(), cx));
        self.line_form
            .hsn
            .update(cx, |input, cx| input.set_content(item.hsn.clone(), cx));

        // Stored master prices prefill MRP and selling price so a known item
        // needs only rate/quantity. A blank master default never clears a
        // typed value — nothing stored means nothing to fill from.
        if !item.mrp.trim().is_empty() {
            self.line_form
                .mrp
                .update(cx, |input, cx| input.set_content(item.mrp.clone(), cx));
        }
        if !item.selling_price.trim().is_empty() {
            self.line_form.selling_price.update(cx, |input, cx| {
                input.set_content(item.selling_price.clone(), cx)
            });
        }

        let (group, parsed_custom_group) = if !item.custom_group.trim().is_empty() {
            ItemGroup::from_label(item.custom_group.trim())
        } else {
            ItemGroup::from_label(item.group.trim())
        };
        self.item_group = group;
        let custom_group_text = match group {
            ItemGroup::Custom if !item.custom_group.trim().is_empty() => item.custom_group.clone(),
            ItemGroup::Custom => parsed_custom_group,
            _ => String::new(),
        };
        self.line_form
            .custom_group
            .update(cx, |input, cx| input.set_content(custom_group_text, cx));

        self.item_matches.clear();
        self.item_highlight = 0;
        self.autosave(cx);
        cx.notify();
    }

    /// Exact barcode/ISBN lookup in the item catalog: one bounded read narrowed
    /// by [`catalog::exact_barcode_match`] to the single item whose stored
    /// barcode equals the text; `items.barcode UNIQUE` guarantees at most one.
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

    /// Fast catalog lookup on the barcode/ISBN box: when the typed text is an
    /// exactly stored barcode, the pending line is filled from the item master
    /// (name, group, HSN). Kept synchronous like the item-name suggestions —
    /// one indexed SQLite read for changed text only — so a scanner burst
    /// autofills without any visible delay.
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
        self.apply_item_suggestion(suggestion, cx);
        self.status = "Barcode matched a stored item; name, group and HSN were filled from the catalog. Rate still needs your entry; quantity defaults to 1.".to_string();
        self.status_kind = StatusKind::Info;
        self.autosave(cx);
        cx.notify();
    }

    fn restore_from_value(&mut self, value: &Value, cx: &mut Context<Self>) {
        let supplier = value.get("supplier").cloned().unwrap_or(Value::Null);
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
            // A persisted device id is authoritative; it is never regenerated.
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
        self.pending_item_create = typed
            .and_then(|typed| typed.get("pending_item_create"))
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
                Some(PendingItemCreate {
                    command_id,
                    fingerprint,
                })
            });
        self.pending_duplicate_add = None;
        self.pending_new_bill = false;
        self.loading_document = false;
        self.save_conflict = None;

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
                payable: str_at(summary, "payable"),
                paid: str_at(summary, "paid"),
                balance: str_at(summary, "balance"),
                accounting_status: str_at(summary, "accounting_status"),
            });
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

        self.frozen_calculation = completion
            .get("snapshot")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok());
        self.frozen_pricing_fingerprint = completion
            .get("pricing_fingerprint")
            .and_then(Value::as_str)
            .map(str::to_owned);

        self.payments.clear();
        match value.get("payments").and_then(Value::as_array) {
            Some(payments) => {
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
                        // Reopening recorded/completed payments must never put an
                        // edited row back into automatic full-cash mode.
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
            None => {}
        }
        self.payments_touched = value
            .get("payments_touched")
            .and_then(Value::as_bool)
            .unwrap_or(self.payments.is_empty());
        if self.completed_revision.is_some() {
            self.payments_touched = true;
        }

        self.payment_mode = PaymentMode::from_key(&str_at(&supplier, "payment_mode"));
        self.item_group = ItemGroup::from_key(&str_at(&line_form, "group"));
        self.item_discount_mode = DiscountMode::from_key(&str_at(&line_form, "discount_mode"));
        self.tax_mode = TaxMode::from_key(&str_at(&line_form, "tax_mode"));
        self.bill_discount_mode = DiscountMode::from_key(&str_at(&bill, "discount_mode"));
        self.show_help = ui
            .get("show_help")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.show_supplier_details = ui
            .get("show_supplier_details")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        self.supplier_party_id = supplier
            .get("party_id")
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok());
        set_text(
            &self.supplier.invoice_number,
            str_at(&supplier, "invoice_number"),
            cx,
        );
        // A blank stored date means "nothing typed yet", so the today default
        // set for a new bill is kept instead of being overwritten with empty
        // text. A stored date (including a legacy ISO string) displays as-is.
        let stored_bill_date = str_at(&supplier, "bill_date");
        if !stored_bill_date.trim().is_empty() {
            // A restored draft keeps its stored date; never let midnight roll it.
            self.auto_bill_date = None;
            set_text(
                &self.supplier.bill_date,
                date::display_for_raw(&stored_bill_date),
                cx,
            );
        }
        let supplier_name = str_at(&supplier, "supplier_name");
        self.supplier_linked_name = self
            .supplier_party_id
            .map(|_| supplier_name.clone())
            .filter(|name| !name.trim().is_empty());
        set_text(&self.supplier.supplier_name, supplier_name, cx);
        set_text(&self.supplier.contact, str_at(&supplier, "contact"), cx);
        set_text(&self.supplier.gstin, str_at(&supplier, "gstin"), cx);
        set_text(&self.supplier.email, str_at(&supplier, "email"), cx);
        set_text(&self.supplier.address, str_at(&supplier, "address"), cx);

        set_text(&self.line_form.barcode, str_at(&line_form, "barcode"), cx);
        let editor_name = str_at(&line_form, "item_name");
        set_text(&self.line_form.item_name, editor_name.clone(), cx);
        set_text(&self.line_form.size, str_at(&line_form, "size"), cx);
        set_text(&self.line_form.hsn, str_at(&line_form, "hsn"), cx);
        set_text(&self.line_form.qty, str_at(&line_form, "qty"), cx);
        set_text(&self.line_form.rate, str_at(&line_form, "rate"), cx);
        set_text(
            &self.line_form.discount_value,
            str_at(&line_form, "discount_value"),
            cx,
        );
        set_text(&self.line_form.sgst, str_at(&line_form, "sgst"), cx);
        set_text(&self.line_form.cgst, str_at(&line_form, "cgst"), cx);
        set_text(&self.line_form.igst, str_at(&line_form, "igst"), cx);
        set_text(&self.line_form.mrp, str_at(&line_form, "mrp"), cx);
        set_text(
            &self.line_form.selling_price,
            str_at(&line_form, "selling_price"),
            cx,
        );
        set_text(&self.line_form.stickers, str_at(&line_form, "stickers"), cx);
        set_text(
            &self.line_form.custom_group,
            str_at(&line_form, "custom_group"),
            cx,
        );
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
        self.line_form.linked_hsn = self.line_form.item_id.map(|_| str_at(&line_form, "hsn"));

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
                    custom_group: str_at(line_value, "custom_group"),
                    item_name: str_at(line_value, "item_name"),
                    size: str_at(line_value, "size"),
                    hsn: str_at(line_value, "hsn"),
                    qty: str_at(line_value, "qty"),
                    rate: str_at(line_value, "rate"),
                    discount_mode: DiscountMode::from_key(&str_at(line_value, "discount_mode")),
                    discount_value: str_at(line_value, "discount_value"),
                    tax_mode: TaxMode::from_key(&str_at(line_value, "tax_mode")),
                    sgst: str_at(line_value, "sgst"),
                    cgst: str_at(line_value, "cgst"),
                    igst: str_at(line_value, "igst"),
                    mrp: str_at(line_value, "mrp"),
                    selling_price: str_at(line_value, "selling_price"),
                    stickers: str_at(line_value, "stickers"),
                    item_id: line_value
                        .get("item_id")
                        .and_then(Value::as_str)
                        .and_then(|text| Uuid::parse_str(text).ok()),
                    identity: line_value
                        .get("identity_resolution")
                        .and_then(Value::as_str)
                        .and_then(IdentityResolution::from_key)
                        .unwrap_or(IdentityResolution::Unresolved),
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

        // Resume a keyed pending edit only when its row still exists.
        self.edit_seq = if edit::has_dangling_edit(value) {
            None
        } else {
            edit::edit_seq(value)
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
        // A resumed keyed edit keeps its hidden compatibility size tied to the
        // row's name until the user explicitly edits that name.
        self.hidden_size_name = self.edit_seq.and_then(|seq| {
            self.lines
                .iter()
                .find(|line| line.seq == seq)
                .filter(|line| !line.size.trim().is_empty())
                .map(|line| line.item_name.clone())
        });
    }

    fn build_snapshot(&self, cx: &App) -> Value {
        let supplier = &self.supplier;
        let line_form = &self.line_form;
        json!({
            "schema": 2,
            "draft_key": DRAFT_KEY,
            "note": "Raw UI inputs only. Amounts are previewed live from these values; stock, ledger, and posting effects are not written.",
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
                "pending_item_create": self.pending_item_create.as_ref().map(|pending| json!({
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
                    "payable": summary.payable,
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
            "supplier": {
                "party_id": self.supplier_party_id.map(|id| id.to_string()),
                "invoice_number": supplier.invoice_number.read(cx).content().to_string(),
                "bill_date": supplier.bill_date.read(cx).content().to_string(),
                "payment_mode": self.payment_mode.key(),
                "supplier_name": supplier.supplier_name.read(cx).content().to_string(),
                "contact": supplier.contact.read(cx).content().to_string(),
                "gstin": supplier.gstin.read(cx).content().to_string(),
                "email": supplier.email.read(cx).content().to_string(),
                "address": supplier.address.read(cx).content().to_string(),
            },
            "line_form": {
                "barcode": line_form.barcode.read(cx).content().to_string(),
                "group": self.item_group.key(),
                "custom_group": line_form.custom_group.read(cx).content().to_string(),
                "item_name": line_form.item_name.read(cx).content().to_string(),
                "size": line_form.size.read(cx).content().to_string(),
                "hsn": line_form.hsn.read(cx).content().to_string(),
                "qty": line_form.qty.read(cx).content().to_string(),
                "rate": line_form.rate.read(cx).content().to_string(),
                "discount_mode": self.item_discount_mode.key(),
                "discount_value": line_form.discount_value.read(cx).content().to_string(),
                "tax_mode": self.tax_mode.key(),
                "sgst": line_form.sgst.read(cx).content().to_string(),
                "cgst": line_form.cgst.read(cx).content().to_string(),
                "igst": line_form.igst.read(cx).content().to_string(),
                "mrp": line_form.mrp.read(cx).content().to_string(),
                "selling_price": line_form.selling_price.read(cx).content().to_string(),
                "stickers": line_form.stickers.read(cx).content().to_string(),
                "item_id": self.line_form.item_id.map(|id| id.to_string()),
                "identity_resolution": self.line_form.identity.as_key(),
            },
            "lines": self.lines.iter().map(|line| json!({
                "seq": line.seq,
                "barcode": line.barcode,
                "group": line.group,
                "custom_group": line.custom_group,
                "item_name": line.item_name,
                "size": line.size,
                "hsn": line.hsn,
                "qty": line.qty,
                "rate": line.rate,
                "discount_mode": line.discount_mode.key(),
                "discount_value": line.discount_value,
                "tax_mode": line.tax_mode.key(),
                "sgst": line.sgst,
                "cgst": line.cgst,
                "igst": line.igst,
                "mrp": line.mrp,
                "selling_price": line.selling_price,
                "stickers": line.stickers,
                "item_id": line.item_id.map(|id| id.to_string()),
                "identity_resolution": line.identity.as_key(),
            })).collect::<Vec<_>>(),
            "edit": self.edit_seq.map(|seq| json!({ "seq": seq })),
            "next_seq": self.next_seq,
            "bill": {
                "discount_mode": self.bill_discount_mode.key(),
                "discount_value": self.bill_discount_value.read(cx).content().to_string(),
                "freight": self.freight.read(cx).content().to_string(),
                "roundoff": self.roundoff.read(cx).content().to_string(),
            },
            "ui": {
                "show_help": self.show_help,
                "show_supplier_details": self.show_supplier_details,
            }
        })
    }

    fn autosave(&mut self, cx: &mut Context<Self>) {
        if !should_autosave(self.loading_document, self.autosave_enabled) {
            return;
        }
        // A prepared completion carries its payload fingerprint. Only an actual
        // changed payload gets a fresh command on the next explicit completion;
        // unchanged observer notifications must not erase crash-retry identity.
        let snapshot = self.build_snapshot(cx);
        // Restore and mode-mirroring can notify observers even when the visible
        // content is unchanged. Skip identical snapshots so opening the app does
        // not burn draft revisions.
        if self.last_snapshot.as_ref() == Some(&snapshot) {
            return;
        }

        if self.draft_store.is_none() {
            self.autosave_note = "Memory only — local draft store unavailable".to_string();
            return;
        }

        self.persist_snapshot(snapshot);
    }

    /// Persist one complete snapshot as the durable last snapshot. Returns
    /// `true` only when the store accepted it; on failure `last_snapshot` is left
    /// unchanged so a later retry cannot skip the write. Shared by the ordinary
    /// autosave and the atomic Add/Update paths.
    fn persist_snapshot(&mut self, snapshot: Value) -> bool {
        if self.draft_store.is_none() {
            self.autosave_note = "Memory only — local draft store unavailable".to_string();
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

    /// Build the snapshot of a completed Add/Update: the row is present, the
    /// shared editor is reset, and any edit marker is cleared. Persisting this
    /// single value means a crash cannot restore a row both saved and pending.
    fn staged_commit_snapshot(&self, cx: &App) -> Value {
        let mut snapshot = self.build_snapshot(cx);
        edit::clear_line_form(&mut snapshot);
        edit::set_edit_seq(&mut snapshot, None);
        snapshot
    }

    fn reset_editor_inputs(&mut self, cx: &mut Context<Self>) {
        self.line_form.item_id = None;
        self.line_form.identity = IdentityResolution::Unresolved;
        self.line_form.linked_name = None;
        self.line_form.linked_barcode = None;
        self.line_form.linked_hsn = None;
        self.hidden_size_name = None;
        self.pending_item_create = None;
        self.pending_duplicate_add = None;
        self.line_form
            .barcode
            .update(cx, |input, cx| input.clear(cx));
        self.line_form
            .item_name
            .update(cx, |input, cx| input.clear(cx));
        // Clear means clear the typed custom-group name. The group selector may
        // remain on Custom; only the text is discarded.
        self.line_form
            .custom_group
            .update(cx, |input, cx| input.clear(cx));
        self.line_form.size.update(cx, |input, cx| input.clear(cx));
        self.line_form.hsn.update(cx, |input, cx| input.clear(cx));
        self.line_form.rate.update(cx, |input, cx| input.clear(cx));
        self.line_form.mrp.update(cx, |input, cx| input.clear(cx));
        self.line_form
            .selling_price
            .update(cx, |input, cx| input.clear(cx));
        self.line_form
            .stickers
            .update(cx, |input, cx| input.clear(cx));
        // Quantity resets to its pristine default of 1 (replaced wholesale by
        // the first typed digit) instead of an empty field.
        self.line_form.qty.update(cx, |input, cx| {
            input.set_content("1", cx);
            input.set_numeric_pristine_default(cx);
        });
        self.line_form
            .discount_value
            .update(cx, |input, cx| input.set_content("0", cx));
        self.line_form
            .sgst
            .update(cx, |input, cx| input.set_content("0", cx));
        self.line_form
            .cgst
            .update(cx, |input, cx| input.set_content("0", cx));
        self.line_form
            .igst
            .update(cx, |input, cx| input.set_content("0", cx));
    }

    fn reset_payment_state_for_new_bill(&mut self, _cx: &mut Context<Self>) {
        self.payments.clear();
        self.payments_touched = false;
        self.syncing_payment_defaults = false;
        self.completed_revision = None;
        self.frozen_completion = None;
        self.pending_complete = None;
        self.pending_duplicate_complete = None;
        self.frozen_calculation = None;
        self.frozen_pricing_fingerprint = None;
        self.history.clear();
    }

    fn set_payment_mode(&mut self, mode: PaymentMode, cx: &mut Context<Self>) {
        if mode == self.payment_mode {
            return;
        }
        // The payment set is entirely user-managed: switching modes never adds
        // or removes rows, so an unpaid bill stays unpaid by choice.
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
                    && self.current_payable(cx) == Some(rust_decimal::Decimal::ZERO)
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

    fn current_payable(&self, cx: &App) -> Option<rust_decimal::Decimal> {
        if self.lines.is_empty() {
            return None;
        }
        match self.bill_preview(cx) {
            BillPreview::Ready(bill) => Some(bill.payable),
            BillPreview::Invalid(_) => None,
        }
    }

    fn validate_current_payments(&self, cx: &App) -> PaymentSetValidation {
        validate_payment_set(&self.read_payment_values(cx), self.current_payable(cx))
    }

    /// Keep the initial automatic Cash row aligned with the current payable until
    /// the user edits its amount/method. Runs before render and only writes when
    /// the text actually changes, so it cannot loop.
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
            self.item_group = backup.item_group;
            self.item_discount_mode = backup.discount_mode;
            self.tax_mode = backup.tax_mode;
            self.line_form
                .custom_group
                .update(cx, |input, cx| input.set_content(backup.custom_group, cx));
        } else {
            self.item_group = ItemGroup::Books;
            self.item_discount_mode = DiscountMode::Percent;
            self.tax_mode = TaxMode::SgstCgst;
        }
    }

    /// Show a short-lived confirmation. The generation guard means a newer toast
    /// is never cleared early by an older timer.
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

    /// Today's day-first text from the local database clock; blank when no
    /// store is open (the dd/mm/yyyy placeholder still explains the format).
    fn today_text(&self) -> String {
        self.local_store
            .as_ref()
            .and_then(|store| store.today_local_date().ok())
            .unwrap_or_default()
    }

    /// A user edit (or a stored document date) that no longer matches the
    /// auto-filled value clears the rollover marker so midnight never overwrites
    /// a deliberate date.
    fn note_bill_date_changed(&mut self, cx: &Context<Self>) {
        let current = self
            .supplier
            .bill_date
            .read(cx)
            .content()
            .trim()
            .to_string();
        if self.auto_bill_date.as_deref() != Some(current.as_str()) {
            self.auto_bill_date = None;
        }
    }

    /// Roll the auto-filled bill date and the untouched saved-bill search range
    /// forward to the live business day. Loaded/restored bills keep their stored
    /// date because their marker is cleared on load. Called by the shell
    /// whenever the Purchase page is activated, and safe to call at any time.
    pub fn refresh_today_defaults(&mut self, cx: &mut Context<Self>) {
        let today = self
            .local_store
            .as_ref()
            .and_then(|store| store.today_local_date().ok());
        self.roll_auto_bill_date(today.as_deref(), cx);
        self.roll_auto_search_range(today.as_deref(), cx);
        cx.notify();
    }

    fn roll_auto_bill_date(&mut self, today: Option<&str>, cx: &mut Context<Self>) {
        let Some(auto) = self.auto_bill_date.clone() else {
            return;
        };
        let current = self
            .supplier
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
            self.supplier
                .bill_date
                .update(cx, |input, cx| input.set_content(today.to_string(), cx));
        }
    }

    /// Saved-bill search defaults to today at install. If the user has not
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
        let raw = self.supplier.bill_date.read(cx).content().to_string();
        match date::normalize(&raw) {
            Ok(None) => Ok(()),
            Ok(Some(text)) => {
                if text != raw {
                    self.supplier
                        .bill_date
                        .update(cx, |input, cx| input.set_content(text, cx));
                }
                Ok(())
            }
            Err(error) => Err(format!("Bill date: {error}")),
        }
    }

    fn handle_button(&mut self, action: ButtonAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            ButtonAction::NewBill => self.request_new_bill(window, cx),
            ButtonAction::SaveDraft => self.save_draft(window, cx),
            ButtonAction::FinalSave => {
                self.complete_bill(false, window, cx);
            }
            ButtonAction::ConfirmDuplicateCompletion => self.complete_bill(true, window, cx),
            ButtonAction::CancelDuplicateCompletion => {
                self.pending_duplicate_complete = None;
                self.status =
                    "Completion cancelled; no stock or supplier balance was changed.".into();
                cx.notify();
            }
            ButtonAction::RetryDatabase => self.retry_database(cx),
            ButtonAction::ToggleHistory => {
                self.show_history = !self.show_history;
                if self.show_history {
                    self.refresh_history();
                }
                cx.notify();
            }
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
            ButtonAction::CycleGroup => {
                self.item_group = self.item_group.next();
                self.autosave(cx);
                cx.notify();
            }
            ButtonAction::SetPayment(mode) => self.set_payment_mode(mode, cx),
            ButtonAction::CycleItemDiscount => {
                self.item_discount_mode = self.item_discount_mode.next();
                self.autosave(cx);
                cx.notify();
            }
            ButtonAction::CycleTax => {
                self.tax_mode = self.tax_mode.next();
                self.autosave(cx);
                cx.notify();
            }
            ButtonAction::CycleBillDiscount => {
                self.bill_discount_mode = self.bill_discount_mode.next();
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
            ButtonAction::ToggleSupplierDetails => {
                self.show_supplier_details = !self.show_supplier_details;
                cx.notify();
            }
            ButtonAction::CreateSupplier => self.create_supplier_catalog(window, cx),
            ButtonAction::ConfirmReopen => self.confirm_reopen(cx),
            ButtonAction::CancelReopen => {
                self.pending_reopen = None;
                self.status = "Kept the current working draft.".to_string();
                self.status_kind = StatusKind::Info;
                cx.notify();
            }
            ButtonAction::ConfirmNewBill => self.start_new_bill(cx),
            ButtonAction::CancelNewBill => {
                self.pending_new_bill = false;
                self.status =
                    "Kept the current working draft; no new bill was started.".to_string();
                self.status_kind = StatusKind::Info;
                window.focus(&self.line_form.barcode.read(cx).handle());
                cx.notify();
            }
            ButtonAction::ConfirmDuplicateAdd => self.confirm_duplicate_add(window, cx),
            ButtonAction::ConfirmDuplicateSupplier => {
                self.supplier_duplicate_confirmed = true;
                self.pending_duplicate_supplier = None;
                self.create_supplier_catalog(window, cx);
            }
            ButtonAction::CancelDuplicateSupplier => {
                self.pending_duplicate_supplier = None;
                self.supplier_duplicate_confirmed = false;
                self.status =
                    "Cancelled the duplicate supplier save. Nothing was created.".to_string();
                self.status_kind = StatusKind::Info;
                cx.notify();
            }            ButtonAction::CancelDuplicateAdd => {
                self.pending_duplicate_add = None;
                self.form_error = None;
                self.status =
                    "Cancelled the possible-duplicate Add. Nothing was created and entered values were kept."
                        .to_string();
                self.status_kind = StatusKind::Info;
                window.focus(&self.line_form.item_name.read(cx).handle());
                cx.notify();
            }
            ButtonAction::NavPurchases => {
                self.nav_page = NavPage::Purchases;
                window.focus(&self.line_form.barcode.read(cx).handle());
                cx.notify();
            }
            ButtonAction::ToggleSidebar => {
                self.sidebar_pinned = !self.sidebar_pinned;
                self.sidebar_open = self.sidebar_pinned;
                cx.notify();
            }
            ButtonAction::ToggleSync => self.toggle_sync(window, cx),
            ButtonAction::SyncLogin => self.sync_login(window, cx),
            ButtonAction::SyncNow => self.sync_now(window, cx),
            ButtonAction::SyncSignOut => self.sync_sign_out(window, cx),
            ButtonAction::SyncRetryConflicts => self.sync_retry_conflicts(window, cx),
            ButtonAction::SyncClose => self.close_sync(window, cx),
            ButtonAction::SyncDiscover => self.discover_sync_server(false, cx),
            ButtonAction::ToggleServer => self.toggle_server(window, cx),
            ButtonAction::ServerStart => self.start_server(cx),
            ButtonAction::ServerStop => self.stop_server(cx),
            ButtonAction::ServerAddUser => self.add_server_user(cx),
            ButtonAction::ServerRevokeUser => self.revoke_server_user(cx),
            ButtonAction::ServerRefresh => self.refresh_server(cx),
            ButtonAction::ServerClose => self.close_server(window, cx),
        }
    }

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
            "Removed line #{display_number} from the session draft. No stock or ledger was posted."
        );
        self.status_kind = StatusKind::Info;
        cx.notify();
    }

    /// Start editing an added row through the shared editor. Blocks — with an
    /// actionable message — when the pending-new editor or another row's edit
    /// would be silently discarded.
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
        if edit::editor_has_content(&self.build_snapshot(cx)) {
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

        self.pending_duplicate_add = None;
        self.editor_backup = Some(EditorBackup {
            item_group: self.item_group,
            custom_group: self.line_form.custom_group.read(cx).content().to_string(),
            discount_mode: self.item_discount_mode,
            tax_mode: self.tax_mode,
        });
        self.edit_seq = Some(seq);

        let (group, custom_group) = ItemGroup::from_label(&line.group);
        self.item_group = group;
        self.item_discount_mode = line.discount_mode;
        self.tax_mode = line.tax_mode;
        self.line_form.item_id = line.item_id;
        self.line_form.identity = line.identity;
        self.line_form.linked_name = line
            .item_id
            .map(|_| line.item_name.clone())
            .filter(|name| !name.trim().is_empty());
        self.line_form.linked_barcode = line.item_id.map(|_| line.barcode.clone());
        self.line_form.linked_hsn = line.item_id.map(|_| line.hsn.clone());
        self.hidden_size_name = (!line.size.trim().is_empty()).then(|| line.item_name.clone());

        for (entity, value) in [
            (&self.line_form.barcode, line.barcode.clone()),
            (&self.line_form.item_name, line.item_name.clone()),
            (&self.line_form.custom_group, custom_group),
            (&self.line_form.size, line.size.clone()),
            (&self.line_form.hsn, line.hsn.clone()),
            (&self.line_form.qty, line.qty.clone()),
            (&self.line_form.rate, line.rate.clone()),
            (&self.line_form.discount_value, line.discount_value.clone()),
            (&self.line_form.sgst, line.sgst.clone()),
            (&self.line_form.cgst, line.cgst.clone()),
            (&self.line_form.igst, line.igst.clone()),
            (&self.line_form.mrp, line.mrp.clone()),
            (&self.line_form.selling_price, line.selling_price.clone()),
            (&self.line_form.stickers, line.stickers.clone()),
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
            EditField::Group => FocusField::Group,
            EditField::Qty => FocusField::Qty,
            EditField::Rate => FocusField::Rate,
            EditField::Discount => FocusField::Discount,
            EditField::Tax => match self.tax_mode {
                TaxMode::SgstCgst => FocusField::Sgst,
                TaxMode::Igst => FocusField::Igst,
            },
            EditField::Mrp => FocusField::Mrp,
            EditField::Selling => FocusField::Selling,
            EditField::Hsn => FocusField::Hsn,
            EditField::Stickers => FocusField::Stickers,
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

    fn clear_entry(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_seq.is_some() {
            self.cancel_edit(_window, cx);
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
        // Defensive re-check: even if an observer has not run yet, an edited
        // identifier must not update a line against the old item link.
        self.clear_stale_item_link_if_identifier_changed(cx);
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

        // A renamed row loses its catalog link by design: free-typed text is a
        // new identity, and a line must never carry one item's id with another
        // item's text. When the row's barcode still exactly matches a stored
        // item, re-link to that master and snap the identity text onto it —
        // the same outcome the Add command produces for these values.
        let mut relinked_note = String::new();
        if self.line_form.item_id.is_none() {
            if let Some(item) = self.catalog_item_by_barcode(&values.barcode) {
                if let Some(item_id) = item.item_id {
                    self.line_form.item_id = item.item_id;
                    self.line_form.identity = IdentityResolution::ExactBarcode;
                    self.line_form.linked_name = Some(item.name.clone());
                    self.line_form.linked_barcode = Some(item.barcode.clone());
                    self.line_form.linked_hsn = Some(item.hsn.clone());
                    set_text(&self.line_form.item_name, item.name.clone(), cx);
                    set_text(&self.line_form.barcode, item.barcode.clone(), cx);
                    set_text(&self.line_form.hsn, item.hsn.clone(), cx);
                    values.name = item.name.clone();
                    values.barcode = item.barcode.clone();
                    values.hsn = item.hsn.clone();
                    relinked_note = format!(
                        " Relinked to catalog item {} by barcode; the item name follows the master.",
                        &item_id.to_string()[..8]
                    );
                }
            }
        } else if let Some(item_id) = self.line_form.item_id {
            // A linked row whose name was retyped renames the catalog item
            // itself, keeping the link. Historical rows keep their recorded
            // name snapshots; future suggestions show the new name.
            let linked_name = self
                .line_form
                .linked_name
                .clone()
                .unwrap_or_default();
            if values.name.trim() != linked_name.trim() {
                let actor = AuditActor {
                    user_id: None,
                    device_id: self.device_registered.then_some(self.device_id),
                };
                let renamed = self.local_store.as_mut().map(|store| {
                    store
                        .rename_purchase_item(item_id, &values.name, actor)
                        .map_err(|error| error.to_string())
                });
                match renamed {
                    Some(Ok(())) => {
                        self.line_form.linked_name = Some(values.name.clone());
                        relinked_note = format!(
                            " Catalog item {} renamed to \"{}\".",
                            &item_id.to_string()[..8],
                            values.name.trim()
                        );
                    }
                    Some(Err(message)) => {
                        set_text(&self.line_form.item_name, linked_name.clone(), cx);
                        values.name = linked_name;
                        relinked_note =
                            format!(" Item name was not changed: {message}.");
                    }
                    None => {}
                }
            }
        }

        // Update never regenerates a barcode; the line's stored raw code (or the
        // user's new explicit entry) is kept exactly.
        let updated = self.line_from_values(seq, &values, values.barcode.clone(), cx);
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
                "Updated line #{display_number}: {} incl. GST, saved in one draft write.{warnings}{relinked_note} No stock or ledger was posted.",
                pricing::currency(amounts.total)
            );
            self.status_kind = if warnings.is_empty() {
                StatusKind::Info
            } else {
                StatusKind::Warning
            };
            window.focus(&self.line_form.barcode.read(cx).handle());
        } else {
            // Roll the original row back and keep the editor values plus the edit
            // marker so nothing typed is lost.
            self.lines[index] = original;
            let detail = self
                .autosave_error
                .clone()
                .unwrap_or_else(|| "local draft store unavailable".to_string());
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

    /// Resolve the item identity for an explicit Add.
    ///
    /// A catalog selection is used as-is (`ExplicitManual`/`ExactBarcode`). Every
    /// other Add calls the inventory create/lookup command, so a new master is
    /// created only on an explicit action. A blank barcode is generated by the
    /// store from the local inventory database (beginning at `J100000`, next is
    /// the highest existing `J` number + 1); if that local code space is
    /// exhausted the store returns a clear error and every entered field is
    /// kept. A supplied/scanned barcode is used verbatim, subject to the local
    /// exact-match/uniqueness behavior; the local store owns that rule.
    fn resolve_item_identity(
        &mut self,
        values: &EditorValues,
        cx: &mut Context<Self>,
    ) -> Result<
        (
            Option<Uuid>,
            IdentityResolution,
            Option<String>,
            Vec<String>,
            Option<CatalogIdentity>,
        ),
        String,
    > {
        if self.line_form.item_id.is_some() {
            return Ok((
                self.line_form.item_id,
                self.line_form.identity,
                None,
                Vec::new(),
                None,
            ));
        }
        if self.local_store.is_none() {
            return Err("the local inventory database is unavailable, so this item cannot be matched or added to the catalog. Your entered fields remain in the local session draft; make the local inventory database available and retry. No remote server is required.".to_string());
        }
        if let Some(reason) = self.commit_block_reason() {
            return Err(reason);
        }

        let name = values.name.clone();
        let group_name = self.resolved_group(&values.custom_group);
        let barcode =
            (!barcode::is_blank(&values.barcode)).then(|| values.barcode.trim().to_string());
        let hsn = (!values.hsn.trim().is_empty()).then(|| values.hsn.trim().to_string());
        let device_id = self.device_id;
        let device_name = self.device_display_name.clone();
        let device_registered = self.device_registered;

        let fingerprint = serde_json::to_string(&(device_id, &name, &group_name, &barcode, &hsn))
            .unwrap_or_default();
        let command_id = match &self.pending_item_create {
            Some(pending) if pending.fingerprint == fingerprint => pending.command_id,
            _ => Uuid::new_v4(),
        };
        self.pending_item_create = Some(PendingItemCreate {
            command_id,
            fingerprint,
        });
        // The attempted command id and fingerprint must be durable *before*
        // `create_purchase_item_on_add`. A failed/absent local draft store means
        // the catalog is not contacted at all.
        let pending_snapshot = self.build_snapshot(cx);
        if !self.persist_snapshot(pending_snapshot) {
            let detail = self.autosave_error.clone().unwrap_or_else(|| {
                "the local session draft store did not accept the write".to_string()
            });
            return Err(format!(
                "the item-create command id could not be saved durably before contacting the catalog: {detail}. Nothing was created and the entered values were kept."
            ));
        }

        let mut just_registered = false;
        let result = {
            let store = self
                .local_store
                .as_mut()
                .expect("local store checked above");
            if !device_registered {
                if let Err(error) = store.register_purchase_device(device_id, &device_name) {
                    return Err(format!(
                        "could not register this device for audit attribution: {error}"
                    ));
                }
                just_registered = true;
            }
            store.create_purchase_item_on_add(CreatePurchaseItemOnAdd {
                command_id,
                device_id,
                name,
                group_name: Some(group_name),
                barcode,
                hsn_code: hsn,
            })
        };
        if just_registered {
            self.device_registered = true;
        }

        match result {
            Ok(created) => {
                let canonical = CatalogIdentity {
                    name: created.name.clone(),
                    group: created.group_name.clone(),
                    barcode: created.barcode.clone().unwrap_or_default(),
                    hsn: created.hsn_code.clone().unwrap_or_default(),
                };
                Ok((
                    Some(created.item_id),
                    created.identity_resolution,
                    created.barcode,
                    created.warnings,
                    Some(canonical),
                ))
            }
            Err(error) => Err(create_error_message(&error)),
        }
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
        self.clear_stale_item_link_if_identifier_changed(cx);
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

        // A pending prompt is a deliberate pause: only the explicit Continue
        // Add action may proceed. Pressing Add again on the same values keeps
        // the prompt visible instead of silently creating a second master item.
        if let Some(prompt) = self.pending_duplicate_add.clone() {
            if prompt.matches_values(&values) {
                self.status = "Possible duplicate item name. Nothing has been created yet; choose Continue Add to add a separate item, or Cancel.".to_string();
                self.status_kind = StatusKind::Warning;
                cx.notify();
                return;
            }
            self.pending_duplicate_add = None;
        }

        // Check the current catalog *before* create. An exact barcode link is
        // accepted without a prompt because storage reuses that item instead of
        // creating one; a same-named item with a different barcode is surfaced
        // here so the user explicitly chooses to create a separate master.
        if let Some(prompt) = self.duplicate_name_prompt(&values) {
            self.pending_duplicate_add = Some(prompt);
            self.form_error = Some(
                "Review the possible duplicate item name before creating a new item.".to_string(),
            );
            self.status = "Possible existing item with this name. Nothing has been created yet. Continue Add creates a separate item; Cancel keeps the entered values and creates nothing.".to_string();
            self.status_kind = StatusKind::Warning;
            cx.notify();
            return;
        }

        self.commit_add(values, amounts, window, cx);
    }

    /// Read-only pre-create check for same-named catalog items. Exact barcode
    /// matches are skipped because the storage Add command links that item
    /// instead of creating a duplicate. No master row is written here.
    fn duplicate_name_prompt(&self, values: &EditorValues) -> Option<DuplicateAddPrompt> {
        if self.line_form.item_id.is_some() || values.name.is_empty() {
            return None;
        }
        let store = self.local_store.as_ref()?;
        let barcode = values.barcode.trim().to_string();
        let mut search_error = None;

        if !barcode.is_empty() {
            match store.search_purchase_items(&barcode, DUPLICATE_CHECK_LIMIT) {
                Ok(matches) => {
                    if matches.iter().any(|matched| matched.barcode == barcode) {
                        return None;
                    }
                }
                Err(error) => search_error = Some(error.to_string()),
            }
        }

        let matches = match store.search_purchase_items(&values.name, DUPLICATE_CHECK_LIMIT) {
            Ok(matches) => matches,
            Err(error) => {
                search_error = Some(error.to_string());
                Vec::new()
            }
        };
        let same_name: Vec<DuplicateNameMatch> = matches
            .into_iter()
            .filter(|matched| matched.name.eq_ignore_ascii_case(&values.name))
            .filter(|matched| barcode.is_empty() || matched.barcode != barcode)
            .map(|matched| DuplicateNameMatch {
                name: matched.name,
                barcode: matched.barcode,
                group: matched.group_name,
            })
            .collect();

        if same_name.is_empty() && search_error.is_none() {
            return None;
        }
        Some(DuplicateAddPrompt {
            name: values.name.clone(),
            barcode,
            matches: same_name,
            search_error,
        })
    }

    fn confirm_duplicate_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.pending_duplicate_add.take() else {
            return;
        };
        let values = self.read_editor(cx);
        if !prompt.matches_values(&values) {
            // The name/barcode changed while the warning was open. Run the
            // ordinary check again rather than letting the old confirmation
            // bypass a warning for the new values.
            self.add_line(window, cx);
            return;
        }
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
        self.commit_add(values, amounts, window, cx);
    }

    fn commit_add(
        &mut self,
        values: EditorValues,
        amounts: LineAmounts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.commit_block_reason() {
            self.status = reason.clone();
            self.status_kind = StatusKind::Warning;
            self.form_error = Some(reason);
            cx.notify();
            return;
        }
        self.pending_duplicate_add = None;
        let typed_barcode_was_blank = barcode::is_blank(&values.barcode);
        let (item_id, identity, assigned_barcode, backend_warnings, canonical) =
            match self.resolve_item_identity(&values, cx) {
                Ok(resolved) => resolved,
                Err(message) => {
                    self.form_error = Some(message.clone());
                    self.status = format!(
                        "Cannot add item: {message} Entered values were kept; nothing was posted."
                    );
                    self.status_kind = StatusKind::Error;
                    window.focus(&self.line_form.barcode.read(cx).handle());
                    cx.notify();
                    return;
                }
            };
        self.line_form.item_id = item_id;
        self.line_form.identity = identity;
        let created_on_add = identity == IdentityResolution::CreatedOnAdd;
        let linked_existing = canonical.is_some() && identity == IdentityResolution::ExactBarcode;
        let mut values = values;
        if let Some(canonical) = canonical {
            // An exact barcode link is owned by the existing catalog item. Use
            // its canonical name/group/HSN so this line's item_id and identity
            // text cannot disagree. The visible editor is updated too, so a
            // snapshot-save failure and retry remain consistent.
            let CatalogIdentity {
                name,
                group,
                barcode,
                hsn,
            } = canonical;
            self.line_form.linked_name = Some(name.clone());
            self.line_form.linked_barcode = Some(barcode.clone());
            self.line_form.linked_hsn = Some(hsn.clone());
            self.line_form
                .item_name
                .update(cx, |input, cx| input.set_content(name.clone(), cx));
            self.line_form
                .barcode
                .update(cx, |input, cx| input.set_content(barcode.clone(), cx));
            self.line_form
                .hsn
                .update(cx, |input, cx| input.set_content(hsn.clone(), cx));
            values.name = name;
            values.barcode = barcode;
            values.hsn = hsn;

            let (item_group, parsed_custom_group) = ItemGroup::from_label(&group);
            self.item_group = item_group;
            let custom_group_text = match item_group {
                ItemGroup::Custom if !group.trim().is_empty() => parsed_custom_group,
                _ => String::new(),
            };
            values.custom_group = custom_group_text.clone();
            self.line_form
                .custom_group
                .update(cx, |input, cx| input.set_content(custom_group_text, cx));
        }

        let seq = self.next_seq;
        let barcode = assigned_barcode
            .filter(|code| !barcode::is_blank(code))
            .unwrap_or_else(|| values.barcode.clone());
        let line = self.line_from_values(seq, &values, barcode, cx);
        let mut warnings = self.line_warnings(&line);
        for warning in &backend_warnings {
            warnings.push_str(&format!(" {warning}."));
        }
        let barcode_note = if typed_barcode_was_blank {
            " Barcode generated locally as the next available J code."
        } else {
            ""
        };
        let created_note = if created_on_add {
            " A new catalog item was created by this explicit Add and remains in the catalog."
        } else {
            ""
        };
        let linked_note = if linked_existing {
            " The entered barcode matched an existing catalog item, so its saved name, group and HSN were used for this line."
        } else {
            ""
        };
        self.lines.push(line);
        self.next_seq += 1;
        self.form_error = None;

        // Build one snapshot that already contains the new row *and* the reset
        // pending editor, then persist it in a single write. The visible inputs
        // are cleared only after that write succeeds, so neither a crash nor a
        // failed save can restore the item both saved and still pending.
        let candidate = self.staged_commit_snapshot(cx);
        let saved = add_can_persist(self.autosave_enabled, self.draft_store.is_some())
            && self.persist_snapshot(candidate);

        if saved {
            self.reset_editor_inputs(cx);
            self.pending_item_create = None;
            self.item_matches.clear();
            let display_number = self.display_line_number(seq).unwrap_or(seq as usize);
            self.status = format!(
                "Added line #{display_number}: {} incl. GST, saved locally in one draft write.{created_note}{linked_note}{barcode_note}{warnings} No stock or ledger was posted.",
                pricing::currency(amounts.total)
            );
            self.status_kind = if warnings.is_empty() {
                StatusKind::Info
            } else {
                StatusKind::Warning
            };
            window.focus(&self.line_form.barcode.read(cx).handle());
        } else {
            // Roll the staged row back out of the visible table and leave every
            // entered value exactly as typed so the user can retry. Nothing is
            // claimed as saved and nothing is posted. If the create command ran,
            // its item (and the persisted command id) are retained so a retry
            // reuses the same item instead of creating a duplicate.
            self.lines.retain(|line| line.seq != seq);
            self.next_seq = seq;
            let detail = self
                .autosave_error
                .clone()
                .unwrap_or_else(|| "local draft store unavailable".to_string());
            self.form_error = Some(format!("The line was not added: {detail}"));
            self.status = format!(
                "The line was not added: the local save is unavailable or failed ({detail}). Entered values and editor recovery state were kept.{created_note}{linked_note}{barcode_note} If a catalog item was created it may legally remain; a retry reuses the same item/create command id and will not create another. No stock or ledger was posted and the row is not recorded."
            );
            self.status_kind = StatusKind::Warning;
        }
        cx.notify();
    }

    /// Same-name and duplicate-barcode warnings. Duplicate names with a
    /// different barcode are explicitly permitted; they are never merged.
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
            self.pending_duplicate_add = None;
            self.status = "Start a new bill? The current working values will be replaced. Save bill draft first if you want a typed saved copy; nothing is discarded until you choose Start new bill.".to_string();
            self.status_kind = StatusKind::Warning;
            window.focus(&self.new_bill_confirm_focus.clone());
            cx.notify();
            return;
        }
        self.start_new_bill(cx);
    }

    /// Start a fresh document with a new document id and typed revision 0 while
    /// keeping the stable device identity. The raw session snapshot is replaced
    /// only after an explicit user action (and confirmation when dirty).
    fn start_new_bill(&mut self, cx: &mut Context<Self>) {
        self.loading_document = true;
        self.pending_new_bill = false;
        self.pending_reopen = None;
        self.pending_duplicate_add = None;
        self.pending_save = None;
        self.pending_item_create = None;
        self.save_conflict = None;
        self.document_id = Uuid::new_v4();
        self.typed_revision = 0;

        self.supplier_party_id = None;
        self.supplier_linked_name = None;
        self.supplier_saved = None;
        let today = self.today_text();
        self.auto_bill_date = (!today.trim().is_empty()).then_some(today.clone());
        set_text(&self.supplier.invoice_number, "", cx);
        // The invoice date defaults to today on every new bill.
        set_text(&self.supplier.bill_date, today, cx);
        set_text(&self.supplier.supplier_name, "", cx);
        set_text(&self.supplier.contact, "", cx);
        set_text(&self.supplier.gstin, "", cx);
        set_text(&self.supplier.email, "", cx);
        set_text(&self.supplier.address, "", cx);

        self.lines.clear();
        self.next_seq = 1;
        self.edit_seq = None;
        self.editor_backup = None;
        self.hidden_size_name = None;
        self.item_group = ItemGroup::Books;
        self.payment_mode = PaymentMode::Cash;
        self.item_discount_mode = DiscountMode::Percent;
        self.tax_mode = TaxMode::SgstCgst;
        self.bill_discount_mode = DiscountMode::Percent;
        self.reset_payment_state_for_new_bill(cx);
        set_text(&self.bill_discount_value, "0", cx);
        set_text(&self.freight, "0.00", cx);
        set_text(&self.roundoff, "", cx);
        self.reset_editor_inputs(cx);
        self.party_matches.clear();
        self.item_matches.clear();
        self.party_error = None;
        self.item_error = None;
        self.loading_document = false;

        let snapshot = new_bill_snapshot(self.build_snapshot(cx), self.document_id);
        let persisted = self.persist_snapshot(snapshot.clone());
        self.baseline_snapshot = Some(snapshot);
        self.refresh_saved_search(cx);
        if persisted {
            self.status = "Started a new bill. The raw session snapshot now points at a new document; the previous typed saved draft was not overwritten. Save bill draft when ready.".to_string();
            self.status_kind = StatusKind::Info;
        } else {
            let detail = self
                .autosave_error
                .clone()
                .unwrap_or_else(|| "local session draft store unavailable".to_string());
            self.status = format!(
                "Started a new bill in this window, but the raw session snapshot could not be saved: {detail}. Nothing was posted; entered values remain editable."
            );
            self.status_kind = StatusKind::Warning;
        }
        cx.notify();
    }

    fn save_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_seq.is_some() {
            self.status = "Finish the current row with Update row or Cancel edit before saving the bill draft. The raw row inputs remain autosaved in the session draft; no typed bill draft is dropped.".to_string();
            self.status_kind = StatusKind::Warning;
            self.form_error = Some(self.status.clone());
            window.focus(&self.add_item_focus.clone());
            cx.notify();
            return;
        }
        if edit::editor_has_content(&self.build_snapshot(cx)) {
            self.status = "The item editor holds an unadded item. Press Add item to keep it, or Clear entry to discard it, before saving the bill draft. The raw inputs remain autosaved in the session draft; no typed bill draft is written yet.".to_string();
            self.status_kind = StatusKind::Warning;
            self.form_error = Some(self.status.clone());
            window.focus(&self.add_item_focus.clone());
            cx.notify();
            return;
        }
        if let Some(conflict) = self.save_conflict.clone() {
            self.status = format!(
                "Save is paused: saved bill {} changed to revision {} while this window expected revision {}. Nothing was overwritten or posted. Search by invoice or supplier (Ctrl+F), then reopen the latest revision to review it; your typed values stay here until you choose Open draft.",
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
            self.status = "The local inventory database is unavailable, so only the separate raw session draft was saved. No typed draft was written and no remote server was contacted.".to_string();
            self.status_kind = StatusKind::Warning;
            cx.notify();
            return;
        }

        // Explicit Save (never typing/autosave) establishes the persisted device
        // identity, then attributes the typed draft to it. A registration
        // failure is reported honestly but never blocks the local draft and is
        // never described as a sign-in/auth failure.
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
                        "Device attribution was not registered ({error}); the draft is saved without it. No sign-in or user account is required."
                    ));
                }
            }
        }

        // Attribution is part of the idempotent request, so it belongs in the
        // fingerprint too. A retry after the device registers gets a fresh
        // command id instead of being rejected as a reused command.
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
        // Persist the command id before the write so an ambiguous outcome can be
        // retried with the identical request.
        self.autosave(cx);

        let request = SavePurchaseCapture {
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
            store.save_purchase_capture(request)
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
                let duplicates = if receipt.duplicate_invoice_warnings.is_empty() {
                    String::new()
                } else {
                    format!(
                        " Duplicate invoice warning: {}.",
                        receipt.duplicate_invoice_warnings.join("; ")
                    )
                };
                let mut base = format!(
                    "Saved bill draft to inventory (revision {}). No stock, ledger, supplier balance or master record was changed.{issues}{duplicates}",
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
                // Refresh only the active search; no automatic recent list.
                self.refresh_saved_search(cx);
                let _ = self.refresh_sync_cached();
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
                        "Bill draft was not saved: {message}. Nothing was overwritten or posted. Your values are kept; search by invoice or supplier (Ctrl+F), reopen the latest revision, then review it. Save is paused until you do. The same command id is not retried against the stale revision."
                    );
                    self.status_kind = StatusKind::Error;
                    // Remove the old pending command/expected revision from the
                    // raw session snapshot so it is not retried indefinitely.
                    self.autosave(cx);
                    self.refresh_saved_search(cx);
                } else {
                    let message = error.to_string();
                    self.form_error = Some(message.clone());
                    self.status = format!(
                        "Bill draft was not saved: {message}. The entered values are kept, and the same command id is retained so retrying Save cannot double-save."
                    );
                    self.status_kind = StatusKind::Error;
                }
            }
        }
        cx.notify();
    }

    fn request_reopen(
        &mut self,
        document: PurchaseSearchResult,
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

    /// Open a saved purchase document by id from outside the page (the History
    /// row click). It reuses the same dirty-draft guard as the in-page reopen
    /// flow, so an unposted working draft is never discarded silently.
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
            .map(|store| store.load_purchase_document(document_id));
        match loaded {
            Some(Ok(Some(loaded))) => self.apply_loaded_document(loaded, cx),
            Some(Ok(None)) => {
                self.status = format!("Saved draft {document_id} was not found.");
                self.status_kind = StatusKind::Error;
            }
            Some(Err(error)) => {
                self.status = format!("Could not open the saved draft: {error}");
                self.status_kind = StatusKind::Error;
            }
            None => {
                self.status = "The local inventory database is unavailable, so saved drafts cannot be opened in this session. No remote server is involved.".to_string();
                self.status_kind = StatusKind::Warning;
            }
        }
        cx.notify();
    }

    fn apply_loaded_document(&mut self, loaded: LoadedPurchaseDocument, cx: &mut Context<Self>) {
        // Field-by-field replacement must not autosave or re-link from mixed
        // old/new state. Observers are suppressed until the swap is complete.
        self.loading_document = true;
        let capture = loaded.document.capture.clone();
        self.document_id = capture.document_id;
        self.typed_revision = loaded.document.revision;
        self.pending_save = None;
        self.save_conflict = None;
        self.pending_new_bill = false;
        self.pending_duplicate_add = None;
        self.pending_reopen = None;
        self.payments.clear();
        self.payments_touched = true;
        self.completed_revision = None;
        self.frozen_completion = None;
        self.pending_complete = None;
        self.pending_duplicate_complete = None;
        self.frozen_calculation = None;
        self.frozen_pricing_fingerprint = None;
        self.history.clear();
        self.party_matches.clear();
        self.party_highlight = 0;
        self.party_error = None;
        self.item_matches.clear();
        self.item_highlight = 0;
        self.item_error = None;
        self.edit_seq = None;
        self.editor_backup = None;
        self.item_group = ItemGroup::Books;
        self.item_discount_mode = DiscountMode::Percent;
        self.tax_mode = TaxMode::SgstCgst;
        self.payment_mode = PaymentMode::from_key(capture.payment_mode.as_key());
        self.bill_discount_mode = DiscountMode::from_key(capture.adjustment.discount_mode.as_key());

        self.supplier_party_id = capture.supplier.party_id;
        self.supplier_saved = None;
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
                    capture.supplier.contact.clone(),
                    capture.supplier.address.clone(),
                    capture.supplier.gstin.clone(),
                    capture.supplier.email.clone(),
                ),
            };
        self.supplier_linked_name = capture
            .supplier
            .party_id
            .map(|_| display_name.clone())
            .filter(|name| !name.trim().is_empty());
        set_text(&self.supplier.supplier_name, display_name, cx);
        set_text(&self.supplier.contact, display_contact, cx);
        set_text(&self.supplier.address, display_address, cx);
        set_text(&self.supplier.gstin, display_gstin, cx);
        set_text(&self.supplier.email, display_email, cx);
        set_text(
            &self.supplier.invoice_number,
            capture.supplier_invoice_number.clone(),
            cx,
        );
        set_text(
            &self.supplier.bill_date,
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
            let (group, custom_group) = ItemGroup::from_label(&line.group);
            lines.push(DraftLine {
                seq: line.seq,
                barcode: line.barcode.clone(),
                group: if custom_group.is_empty() {
                    group.label().to_string()
                } else {
                    line.group.clone()
                },
                custom_group: if line.custom_group.is_empty() {
                    custom_group
                } else {
                    line.custom_group.clone()
                },
                item_name: line.item_name.clone(),
                size: line.size.clone(),
                hsn: line.hsn.clone(),
                qty: line.quantity.clone(),
                rate: line.vendor_rate.clone(),
                discount_mode: DiscountMode::from_key(line.item_discount_mode.as_key()),
                discount_value: line.item_discount_value.clone(),
                tax_mode: TaxMode::from_key(line.gst_mode.as_key()),
                sgst: line.sgst.clone(),
                cgst: line.cgst.clone(),
                igst: line.igst.clone(),
                mrp: line.mrp.clone(),
                selling_price: line.selling_price.clone(),
                stickers: line.sticker_quantity.clone(),
                item_id: line.item_id,
                identity: line.identity_resolution,
                remove_focus: focus_handle(cx),
            });
        }
        self.lines = lines;
        let max_seq = self.lines.iter().map(|line| line.seq).max().unwrap_or(0);
        self.next_seq = max_seq + 1;
        self.reset_editor_inputs(cx);

        self.load_completion_for_document(cx);
        self.refresh_history();
        self.loading_document = false;
        // Exactly one raw-session write after the whole document has been
        // replaced, never an intermediate mixed snapshot.
        self.autosave(cx);
        self.baseline_snapshot = Some(self.build_snapshot(cx));
        self.status = if self.completed_revision.is_some() {
            format!(
                "Opened purchase {}. The last completed totals are frozen; edits apply only when you complete again. Full accounting remains pending.",
                capture.supplier_invoice_number
            )
        } else {
            reopen_status_text(&capture.supplier_invoice_number)
        };
        self.status_kind = StatusKind::Info;
    }

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, _: &mut Context<Self>) {
        window.focus_next();
    }

    /// Close the saved-bill search popup on any click that did not land inside
    /// it. The popup container marks its own mousedown first (descendants run
    /// before this root listener in the bubble phase), so a click on Apply, a
    /// date field or a result row keeps the popup open.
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
        if self.nav_page == NavPage::Server {
            self.close_server(window, cx);
            return;
        }
        if self.nav_page == NavPage::Sync {
            // Escape closes the sync page before any other panel or
            // confirmation, then restores the barcode working focus.
            self.close_sync(window, cx);
            return;
        }
        if self.search_checked {
            // Escape closes the saved-bill search popup first; a second Escape
            // falls through to the other dismissable panels.
            self.search_checked = false;
            self.status =
                "Closed the saved-bill search popup. The typed search text and applied range were kept."
                    .to_string();
            self.status_kind = StatusKind::Info;
            window.focus(&self.line_form.barcode.read(cx).handle());
            cx.notify();
            return;
        }
        if self.pending_duplicate_complete.is_some() {
            self.pending_duplicate_complete = None;
            self.status = "Cancelled duplicate-invoice completion; no effects applied.".into();
            self.status_kind = StatusKind::Info;
        } else if self.show_history {
            self.show_history = false;
        } else if self.pending_duplicate_add.is_some() {
            self.pending_duplicate_add = None;
            self.form_error = None;
            self.status =
                "Cancelled the possible-duplicate Add. Nothing was created and entered values were kept."
                    .to_string();
            self.status_kind = StatusKind::Info;
        } else if self.pending_duplicate_supplier.is_some() {
            self.pending_duplicate_supplier = None;
            self.supplier_duplicate_confirmed = false;
            self.status = "Cancelled the duplicate supplier save. Nothing was created.".to_string();
            self.status_kind = StatusKind::Info;
        } else if self.pending_new_bill {
            self.pending_new_bill = false;
            self.status = "Kept the current working draft; no new bill was started.".to_string();
            self.status_kind = StatusKind::Info;
        } else if !self.party_matches.is_empty()
            || !self.item_matches.is_empty()
            || !self.invoice_matches.is_empty()
        {
            self.party_matches.clear();
            self.item_matches.clear();
            self.invoice_matches.clear();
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
            if focused == self.supplier.bill_date.read(cx).handle() {
                // Leaving the field normalizes a valid date and names an invalid
                // one without discarding the typed text.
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
            if focused == self.supplier.supplier_name.read(cx).handle()
                && !self.party_matches.is_empty()
            {
                let index = self
                    .party_highlight
                    .min(self.party_matches.len().saturating_sub(1));
                self.select_party(index, window, cx);
                return;
            }
            if focused == self.supplier.invoice_number.read(cx).handle()
                && !self.invoice_matches.is_empty()
            {
                let index = self
                    .invoice_highlight
                    .min(self.invoice_matches.len().saturating_sub(1));
                self.select_invoice(index, cx);
                return;
            }
            // Scanner/barcode Enter is the most common path: pick a
            // highlighted suggestion when the dropdown is open, otherwise
            // jump straight to the item name instead of landing on the group
            // toggle.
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
            if focused == self.supplier.invoice_number.read(cx).handle()
                && !self.invoice_matches.is_empty()
            {
                let len = self.invoice_matches.len();
                self.invoice_highlight = (self.invoice_highlight + len - 1) % len;
                cx.notify();
                return;
            }
            if focused == self.supplier.supplier_name.read(cx).handle()
                && !self.party_matches.is_empty()
            {
                let len = self.party_matches.len();
                self.party_highlight = (self.party_highlight + len - 1) % len;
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
            if focused == self.supplier.invoice_number.read(cx).handle()
                && !self.invoice_matches.is_empty()
            {
                self.invoice_highlight =
                    (self.invoice_highlight + 1) % self.invoice_matches.len();
                cx.notify();
                return;
            }
            if focused == self.supplier.supplier_name.read(cx).handle()
                && !self.party_matches.is_empty()
            {
                self.party_highlight = (self.party_highlight + 1) % self.party_matches.len();
                cx.notify();
            }
        }
    }

    fn on_add_item(&mut self, _: &AddItem, window: &mut Window, cx: &mut Context<Self>) {
        self.handle_button(ButtonAction::AddItem, window, cx);
    }

    fn on_focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        // Ctrl+F re-opens the popup for the cached results after a dismissal.
        self.reopen_search_popup(cx);
        window.focus(&self.search.read(cx).handle());
    }

    /// Re-open the saved-bill search popup for the cached results when the
    /// search field regains focus. A dismissal only latches the popup closed;
    /// it never cleared the results, so focusing the field again shows them
    /// without retyping the fragment.
    fn reopen_search_popup(&mut self, cx: &mut Context<Self>) {
        if !self.search_checked
            && (!self.search_results.is_empty() || self.search_error.is_some())
        {
            self.search_checked = true;
            cx.notify();
        }
    }

    fn on_save_draft(&mut self, _: &SaveDraft, window: &mut Window, cx: &mut Context<Self>) {
        self.save_draft(window, cx);
    }
}

impl Render for PurchaseEntryView {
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

impl PurchaseEntryView {
    fn render_toast(&self) -> Option<Div> {
        let toast = self.toast.as_ref()?;
        let (bg, border, label) = match toast.kind {
            // A successful manual save is the green success variant.
            StatusKind::Info => (theme::success(), theme::success_hover(), "Saved"),
            StatusKind::Warning => (theme::warning(), theme::warning(), "Warning"),
            StatusKind::Error => (theme::danger(), theme::danger(), "Error"),
        };
        let ink = theme::white();
        Some(
            div()
                .absolute()
                .right(px(20.))
                .bottom(px(72.))
                .w(px(420.))
                .max_w(px(460.))
                .flex()
                .flex_col()
                .gap_1()
                .px(px(16.))
                .py(px(14.))
                .rounded_lg()
                .border_1()
                .border_color(border)
                .bg(bg)
                .text_color(ink)
                .shadow_xl()
                .child(
                    div()
                        .text_size(px(10.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ink)
                        .opacity(0.82)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ink)
                        .whitespace_normal()
                        .child(toast.message.clone()),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(ink)
                        .opacity(0.78)
                        .child("Saved locally · this confirmation closes automatically"),
                ),
        )
    }

    /// The saved-bill search is a compact, paged popup. It opens for the search
    /// field, the date filters, or any visible result row, so it does not vanish
    /// while the user is adjusting the range.
    fn render_search_results(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.search_checked {
            return None;
        }
        let today_active = !self.search_today.is_empty()
            && self.search_range_from.as_deref() == Some(self.search_today.as_str())
            && self.search_range_to.as_deref() == Some(self.search_today.as_str());
        let all_dates_active = self.search_range_from.is_none() && self.search_range_to.is_none();
        let applied_from = self
            .search_range_from
            .as_deref()
            .map(date::display_for_raw)
            .unwrap_or_else(|| "any".to_string());
        let applied_to = self
            .search_range_to
            .as_deref()
            .map(date::display_for_raw)
            .unwrap_or_else(|| "any".to_string());
        let range_row = div()
            .flex()
            .flex_row()
            .items_end()
            .gap_2()
            .pb_1()
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .w(px(96.))
                    .child(field_label("From"))
                    .child(self.search_from.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .w(px(96.))
                    .child(field_label("To"))
                    .child(self.search_to.clone()),
            )
            .child(self.mini_button(
                "Apply",
                self.search_apply_focus.clone(),
                ButtonAction::SearchApplyRange,
                false,
                cx,
            ))
            .child(self.mini_button(
                "Today",
                self.search_today_focus.clone(),
                ButtonAction::SearchToday,
                today_active,
                cx,
            ))
            .child(self.mini_button(
                "All dates",
                self.search_all_dates_focus.clone(),
                ButtonAction::SearchAllDates,
                all_dates_active,
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(9.))
                    .text_color(theme::ink_muted())
                    .child(format!(
                        "applied {applied_from}–{applied_to} · {} loaded",
                        self.search_results.len()
                    )),
            );

        let body = if let Some(error) = self.search_error.as_ref() {
            div()
                .px_1()
                .py_2()
                .text_size(px(10.))
                .text_color(theme::warning())
                .child(format!("Saved-bill search unavailable: {error}"))
        } else if self.search_results.is_empty() {
            div()
                .px_1()
                .py_2()
                .text_size(px(10.))
                .text_color(theme::ink_muted())
                .child("No saved bill matches this fragment in the selected date range.")
        } else {
            let list = div()
                .id("bill-search-popup-list")
                .flex()
                .flex_col()
                .gap_1()
                .max_h(px(260.))
                .overflow_y_scroll()
                .track_scroll(&self.search_scroll)
                .on_scroll_wheel(cx.listener(|this, _: &ScrollWheelEvent, _window, cx| {
                    this.search_scrolled(cx);
                }))
                .children(
                    self.search_results
                        .iter()
                        .enumerate()
                        .map(|(index, result)| self.render_search_row(index, result, cx)),
                );
            div().w_full().child(list)
        };

        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, _| {
                        this.search_popup_clicked = true;
                    }),
                )
                .child(range_row)
                .child(body)
                .children(self.search_has_more.then(|| {
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .child(self.mini_button(
                            "Load 50 more",
                            self.search_load_more_focus.clone(),
                            ButtonAction::SearchLoadMore,
                            false,
                            cx,
                        ))
                })),
        )
    }

    fn render_search_row(
        &self,
        index: usize,
        result: &PurchaseSearchResult,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let document_id = result.document_id;
        let for_click = result.clone();
        let invoice_label = if result.supplier_invoice_number.trim().is_empty() {
            "(no invoice)".to_string()
        } else {
            result.supplier_invoice_number.clone()
        };
        let payment = payment_mode_label(&result.payment_mode);
        let (payment_fg, payment_bg) = if payment.eq_ignore_ascii_case("credit") {
            (theme::warning(), theme::warning_soft())
        } else {
            (theme::accent(), theme::accent_soft())
        };
        let mut row = div()
            .id(SharedString::from(format!("open-draft-{document_id}")))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(26.))
            .w_full()
            .min_w_0()
            .px_2()
            .rounded_md()
            .hover(|this| this.bg(theme::accent_soft()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.request_reopen(for_click.clone(), window, cx);
            }))
            .child(chip(payment, payment_fg, payment_bg))
            .children(
                result
                    .supplier_name
                    .as_ref()
                    .filter(|name| !name.trim().is_empty())
                    .map(|name| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(10.5))
                            .text_color(theme::ink_soft())
                            .child(name.clone())
                    }),
            )
            .child(
                div()
                    .max_w(px(220.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::ink())
                    .truncate()
                    .child(invoice_label),
            );
        if let Some(focus) = self.result_focuses.get(index).cloned() {
            row = row
                .track_focus(&focus)
                .tab_stop(true)
                .focus(|this| this.border_1().border_color(theme::accent()));
        }
        row
    }

    /// Explicit confirmation before a saved draft replaces unsaved working
    /// values. This is UI state only; nothing is discarded until Open draft.
    fn render_reopen_confirm(&self, cx: &mut Context<Self>) -> Div {
        let label = self
            .pending_reopen
            .as_ref()
            .map(|document| document.supplier_invoice_number.clone())
            .unwrap_or_default();
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_3()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme::warning())
            .bg(theme::warning_soft())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::warning())
                            .child(format!("Open saved draft \"{label}\"?")),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(theme::ink_soft())
                            .child("This replaces the current working draft. Save bill draft first if you want to keep it."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.view_button(
                        "Keep current",
                        None,
                        self.reopen_cancel_focus.clone(),
                        ButtonAction::CancelReopen,
                        ButtonStyle::Secondary,
                        cx,
                    ))
                    .child(self.view_button(
                        "Open draft",
                        None,
                        self.reopen_focus.clone(),
                        ButtonAction::ConfirmReopen,
                        ButtonStyle::Primary,
                        cx,
                    )),
            )
    }

    fn render_help_panel(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .child(
                div()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Keyboard"),
            )
            .child(help_line("Tab / Shift+Tab", "Move between fields and buttons."))
            .child(help_line(
                "Enter",
                "Move to the next field. With an autocomplete list open, choose the highlighted suggestion.",
            ))
            .child(help_line(
                "Enter / Space",
                "Activate a focused button or saved-draft row. Plain typing and scanner input stay in the focused text field.",
            ))
            .child(help_line(
                "Up / Down",
                "Move the highlight in an open supplier/item suggestion list.",
            ))
            .child(help_line(
                "Ctrl+Enter",
                "Add the current item, or Update row while a row is being edited.",
            ))
            .child(help_line(
                "Ctrl+F",
                "Focus the saved-bill search. It loads today's bills 50 at a time; From/To plus Apply changes the range.",
            ))
            .child(help_line(
                "Ctrl+S",
                "Save an editable bill draft without changing stock or supplier balances.",
            ))
            .child(help_line(
                "Escape",
                "Cancel a duplicate-name confirmation, close suggestions/a panel, or clear a validation message. Never deletes entered data.",
            ))
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::ink_muted())
                    .child("A blank barcode is generated from the local inventory database, starting at J100000 (next is the highest existing J number + 1); if that code space is exhausted the Add is refused and your fields are kept. A scanned or typed barcode is used as-is. Sizes belong in the item name, not a separate field."),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::ink_muted())
                    .child("Round-off is a manual signed adjustment: whole-rupee examples are 10.13→10.00 and 10.50→11.00, and 10.125 displays as 10.13. GST is recorded as recoverable input GST in the saved draft; final accounting and item-default updates wait for Complete."),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::ink_muted())
                    .child("No bare printable key is bound to navigation, so typing and scanner input stay inside the focused field."),
            )
            .child(
                div()
                    .mt_1()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(self.build_note.clone()),
            )
    }

    fn view_button(
        &self,
        label: impl Into<SharedString>,
        hint: Option<&'static str>,
        focus: FocusHandle,
        action: ButtonAction,
        style: ButtonStyle,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let label = label.into();
        let (bg, fg, border, hover_bg) = match style {
            ButtonStyle::Primary => (
                theme::accent(),
                theme::white(),
                theme::accent(),
                theme::accent_hover(),
            ),
            ButtonStyle::Secondary => (
                theme::panel(),
                theme::ink_soft(),
                theme::border(),
                theme::panel_alt(),
            ),
            ButtonStyle::Active => (
                theme::accent_soft(),
                theme::accent(),
                theme::accent(),
                theme::accent_soft_2(),
            ),
            ButtonStyle::Success => (
                theme::success(),
                theme::success_ink(),
                theme::success(),
                theme::success_hover(),
            ),
            ButtonStyle::Disabled => (
                theme::panel_alt(),
                theme::ink_muted(),
                theme::border(),
                theme::panel_alt(),
            ),
        };
        let disabled = !button_is_interactive(style);
        div()
            .id(button_element_id(action))
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap_1()
            .h(px(30.))
            .px_3()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .track_focus(&focus)
            .tab_stop(!disabled)
            .focus(|this| this.border_2().border_color(theme::warning()))
            .when(disabled, |this| this.cursor_not_allowed())
            .when(!disabled, |this| this.cursor_pointer())
            .hover(move |this| if disabled { this } else { this.bg(hover_bg) })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if !disabled {
                    this.handle_button(action, window, cx);
                }
            }))
            .child(label)
            .children(hint.map(|hint| {
                div()
                    .text_size(px(9.))
                    .text_color(fg)
                    .opacity(0.75)
                    .child(hint)
            }))
    }

    /// Compact button for the search popup header/footer. It is a normal
    /// focusable div, so GPUI's built-in Enter/Space activation (which fires the
    /// click listener exactly once on key-up) works without a custom key
    /// handler.
    fn mini_button(
        &self,
        label: &'static str,
        focus: FocusHandle,
        action: ButtonAction,
        active: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let (bg, fg, border) = if active {
            (theme::accent_soft(), theme::accent(), theme::accent())
        } else {
            (theme::panel(), theme::ink_soft(), theme::border())
        };
        div()
            .id(button_element_id(action))
            .flex()
            .items_center()
            .justify_center()
            .h(px(22.))
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_size(px(9.5))
            .font_weight(FontWeight::MEDIUM)
            .track_focus(&focus)
            .tab_stop(true)
            .focus(|this| this.border_color(theme::accent()))
            .cursor_pointer()
            .hover(|this| this.bg(theme::accent_soft()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.handle_button(action, window, cx);
            }))
            .child(label)
    }

    fn icon_button(
        &self,
        label: &'static str,
        focus: FocusHandle,
        action: ButtonAction,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        // Every icon button needs its own element id: several payment rows
        // render at once, and shared stateful ids break their click targets.
        let id = button_element_id(action);
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .w(px(24.))
            .h(px(24.))
            .rounded_md()
            .border_1()
            .border_color(theme::danger_soft())
            .text_size(px(13.))
            .text_color(theme::danger())
            .track_focus(&focus)
            .tab_stop(true)
            .focus(|this| this.border_color(theme::danger()).bg(theme::danger_soft()))
            .cursor_pointer()
            .hover(|this| this.bg(theme::danger_soft()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.handle_button(action, window, cx);
            }))
            .child(label)
    }
}

/// Honest reopen wording: the visible amounts are recomputed from the saved raw
/// inputs by the current pricing policy. The frozen calculation snapshot stays
/// in storage but is not silently presented as the live preview.
fn reopen_status_text(invoice_number: &str) -> String {
    format!(
        "Opened saved bill draft {invoice_number}. Amounts are recomputed from saved inputs by current pricing policy; the frozen snapshot is preserved in storage. Supplier contacts are shown live. No stock or ledger was posted."
    )
}

fn text_input(cx: &mut Context<PurchaseEntryView>, placeholder: &str) -> Entity<TextInput> {
    let placeholder = placeholder.to_string();
    cx.new(move |cx| TextInput::new(placeholder, cx))
}

fn enable_numeric(entity: &Entity<TextInput>, cx: &mut Context<PurchaseEntryView>) {
    entity.update(cx, |input, cx| input.set_numeric(true, cx));
}

fn focus_handle(cx: &mut Context<PurchaseEntryView>) -> FocusHandle {
    cx.focus_handle().tab_stop(true)
}

fn set_text(
    entity: &Entity<TextInput>,
    text: impl Into<SharedString>,
    cx: &mut Context<PurchaseEntryView>,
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

/// Stable element identity for a button. Using the action instead of the visible
/// label keeps focus and element state attached when a toggle's label changes
/// (for example Contact details ↔ Hide contact).
fn button_element_id(action: ButtonAction) -> SharedString {
    SharedString::from(format!("button-{action:?}"))
}

/// Compact label for the stored bill payment mode.
fn payment_mode_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cash" => "Cash".to_string(),
        "credit" => "Credit".to_string(),
        other if !other.is_empty() => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Payment".to_string(),
            }
        }
        _ => "Payment".to_string(),
    }
}

/// A disabled visual button is inert: no click or keyboard activation reaches
/// its action handler.
fn button_is_interactive(style: ButtonStyle) -> bool {
    style != ButtonStyle::Disabled
}

/// Trimmed supplier name for an explicit catalog create. Blank/whitespace-only
/// names never enable the action.
fn catalog_supplier_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Optional contact text for `create_party`; blank fields remain absent rather
/// than being written as empty strings.
fn optional_catalog_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Same-name supplier advisory only; duplicate parties are never merged or
/// auto-linked by name alone.
fn same_supplier_name(left: &str, right: &str) -> bool {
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

/// Banner detail for an unavailable local inventory database. The exact
/// `build_note` (which carries main.rs's failure and path) is included verbatim
/// so the owner can diagnose permissions/schema problems without opening a
/// different database or inventing a reconnect path.
fn local_inventory_db_unavailable_detail(build_note: &str) -> String {
    format!(
        "Database detail: {build_note} Supplier and item dropdown searches, catalog item adds, and catalog supplier saves require this local inventory database. Raw session autosave uses a separate UI draft store and is unaffected. No remote server is required."
    )
}

/// The editor's effective quantity: a blank field means the single unit shown
/// as its placeholder, so "Add item" works without typing a quantity. Typed
/// text (including an explicit `0`) is used verbatim and still validated.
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

fn is_non_negative_integer(value: &str) -> bool {
    value.chars().all(|ch| ch.is_ascii_digit()) && !value.is_empty()
}

/// Keep a line's nullable catalog link consistent with how it was established:
/// a present id means a manual/exact link, an absent id means unresolved or a
/// new candidate. Used on restore so an older snapshot can never produce an
/// inconsistent capture.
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

/// Turn an item-create-command error into user-facing text.
///
/// The storage layer owns the exact, actionable wording — for example when the
/// local `J` code space is exhausted, or when a supplied barcode violates the
/// local exact-match/uniqueness rule — so it is surfaced verbatim here rather
/// than second-guessed with UI-invented policy.
fn create_error_message(error: &StorageError) -> String {
    error.to_string()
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
    if ellipsis { cell.text_ellipsis() } else { cell }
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
    }

    #[test]
    fn add_durability_requires_store_and_no_conflict() {
        assert!(add_is_durable(true, true, false));
        assert!(!add_is_durable(true, true, true));
        assert!(!add_is_durable(false, true, false));
        assert!(!add_is_durable(true, false, false));
        assert!(should_autosave(false, true));
        assert!(!should_autosave(true, true));
        assert!(!should_autosave(false, false));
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
    fn new_bill_snapshot_gets_new_document_and_clears_pending_state() {
        let old_document = Uuid::new_v4();
        let new_document = Uuid::new_v4();
        let device = Uuid::new_v4();
        let snapshot = json!({
            "schema": 2,
            "document_id": old_document.to_string(),
            "device": { "id": device.to_string(), "display_name": "Device-test" },
            "typed": {
                "revision": 7,
                "pending_command": { "command_id": Uuid::new_v4().to_string() },
                "pending_item_create": { "command_id": Uuid::new_v4().to_string() }
            },
            "lines": [{ "seq": 1, "item_name": "Old row" }],
            "edit": { "seq": 1 }
        });
        let reset = new_bill_snapshot(snapshot, new_document);
        let new_document_text = new_document.to_string();
        let device_text = device.to_string();
        assert_eq!(
            reset["document_id"].as_str(),
            Some(new_document_text.as_str())
        );
        assert_eq!(reset["typed"]["revision"], 0);
        assert!(reset["typed"]["pending_command"].is_null());
        assert!(reset["typed"]["pending_item_create"].is_null());
        assert_eq!(reset["lines"].as_array().map(Vec::len), Some(0));
        assert!(reset["edit"].is_null());
        assert_eq!(reset["device"]["id"].as_str(), Some(device_text.as_str()));
    }

    #[test]
    fn gst_price_error_focuses_tax_field_not_vendor_rate() {
        assert_eq!(
            focus_field_for_price_error("GST", TaxMode::SgstCgst),
            FocusField::Sgst
        );
        assert_eq!(
            focus_field_for_price_error("GST", TaxMode::Igst),
            FocusField::Igst
        );
        assert_eq!(
            focus_field_for_price_error("Purchase Rate", TaxMode::SgstCgst),
            FocusField::Rate
        );
    }

    #[test]
    fn positive_decimal_validation_matches_add_rules() {
        for ok in ["1", "2.5", "0.25", "10."] {
            assert!(is_positive_decimal(ok), "{ok}");
        }
        for bad in ["", "0", "-1", "1.2.3", "abc", "1e3"] {
            assert!(!is_positive_decimal(bad), "{bad}");
        }
    }

    #[test]
    fn identity_normalization_keeps_capture_consistent() {
        let id = Uuid::new_v4();
        // A present id with a non-linked resolution becomes a manual link.
        assert_eq!(
            normalize_identity(Some(id), IdentityResolution::Unresolved),
            IdentityResolution::ExplicitManual
        );
        // A created/linked resolution without an id is only honest as unresolved.
        assert_eq!(
            normalize_identity(None, IdentityResolution::CreatedOnAdd),
            IdentityResolution::Unresolved
        );
        assert_eq!(
            normalize_identity(None, IdentityResolution::ExactBarcode),
            IdentityResolution::Unresolved
        );
        // A genuine created-on-add link is preserved.
        assert_eq!(
            normalize_identity(Some(id), IdentityResolution::CreatedOnAdd),
            IdentityResolution::CreatedOnAdd
        );
        assert_eq!(
            normalize_identity(None, IdentityResolution::Unresolved),
            IdentityResolution::Unresolved
        );
    }

    #[test]
    fn create_error_message_surfaces_storage_wording_verbatim() {
        // The UI does not invent barcode policy; storage owns exhaustion and
        // uniqueness wording, and the message is passed through unchanged.
        let message = create_error_message(&StorageError::InvalidInput(
            "barcode code space is exhausted",
        ));
        assert_eq!(message, "barcode code space is exhausted");
    }

    #[test]
    fn reopen_status_is_recomputed_not_presented_as_the_frozen_snapshot() {
        let text = reopen_status_text("INV-42");
        assert!(text.contains("recomputed from saved inputs by current pricing policy"));
        assert!(text.contains("frozen snapshot is preserved in storage"));
        assert!(!text.contains("Line prices are the frozen saved values"));
    }

    #[test]
    fn local_database_banner_includes_exact_build_note_and_scope() {
        let build_note = "Native GPUI 0.2.2 build. inventory DB not initialized: permission denied (/home/owner/.local/share/jainam-book-house/inventory.sqlite3). Local UI draft store: ready.";
        let detail = local_inventory_db_unavailable_detail(build_note);
        assert!(detail.contains(build_note));
        assert!(detail.contains("permission denied"));
        assert!(detail.contains("Supplier and item dropdown searches"));
        assert!(detail.contains("catalog item adds"));
        assert!(detail.contains("catalog supplier saves"));
        assert!(detail.contains("Raw session autosave uses a separate UI draft store"));
        assert!(detail.contains("No remote server is required"));
        assert_eq!(
            local_inventory_db_label(true),
            "Local inventory database connected"
        );
        assert_eq!(
            local_inventory_db_label(false),
            "Local inventory database unavailable"
        );
        assert!(LOCAL_DB_UNAVAILABLE_TITLE.contains("could not be opened"));
    }

    #[test]
    fn supplier_catalog_name_requires_non_whitespace_text() {
        assert_eq!(
            catalog_supplier_name("  North Books  "),
            Some("North Books".to_string())
        );
        assert_eq!(catalog_supplier_name(""), None);
        assert_eq!(catalog_supplier_name("   "), None);
        assert_eq!(optional_catalog_text(" 98765 "), Some("98765".to_string()));
        assert_eq!(optional_catalog_text(" "), None);
        assert!(same_supplier_name("North Books", " north books "));
        assert!(!same_supplier_name("North Books", "North Book"));
    }

    #[test]
    fn compact_payment_labels_are_readable() {
        assert_eq!(payment_mode_label("cash"), "Cash");
        assert_eq!(payment_mode_label("CREDIT"), "Credit");
        assert_eq!(payment_mode_label("upi"), "Upi");
        assert_eq!(payment_mode_label(""), "Payment");
        assert!(!button_is_interactive(ButtonStyle::Disabled));
        assert!(button_is_interactive(ButtonStyle::Primary));
        assert!(button_is_interactive(ButtonStyle::Secondary));
        assert!(button_is_interactive(ButtonStyle::Active));
        assert!(button_is_interactive(ButtonStyle::Success));
    }

    #[test]
    fn toggle_buttons_keep_a_stable_element_id_across_label_changes() {
        // The visible label of ToggleSupplierDetails changes between
        // "Contact details" and "Hide contact"; the id must not.
        let first = button_element_id(ButtonAction::ToggleSupplierDetails);
        let second = button_element_id(ButtonAction::ToggleSupplierDetails);
        assert_eq!(first, second);
        assert_ne!(first, button_element_id(ButtonAction::ToggleHistory));
    }

    #[test]
    fn duplicate_prompt_only_continues_for_the_same_name_and_barcode() {
        let prompt = DuplicateAddPrompt {
            name: "Notebook".to_string(),
            barcode: "A001".to_string(),
            matches: Vec::new(),
            search_error: None,
        };
        let mut values = EditorValues {
            barcode: "A001".to_string(),
            name: "Notebook".to_string(),
            custom_group: String::new(),
            size: String::new(),
            hsn: String::new(),
            qty: "1".to_string(),
            rate: "10".to_string(),
            discount_value: "0".to_string(),
            sgst: "0".to_string(),
            cgst: "0".to_string(),
            igst: "0".to_string(),
            mrp: String::new(),
            selling_price: String::new(),
            stickers: String::new(),
        };
        assert!(prompt.matches_values(&values));
        values.barcode = "A002".to_string();
        assert!(!prompt.matches_values(&values));
        values.barcode = "A001".to_string();
        values.name = "Different item".to_string();
        assert!(!prompt.matches_values(&values));
    }
}
