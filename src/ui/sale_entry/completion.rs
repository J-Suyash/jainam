//! Sale completion: negative-stock projection, duplicate-number confirmation,
//! record-posting and frozen-state display.
//!
//! The page never invents a price or pretends to post. Completion is the only
//! point that deducts stock and writes customer payments; everything before it
//! is a local draft. The pre-completion projection names affected items (never
//! raw UUIDs) and requires an explicit "Sell anyway". A system-allocated
//! duplicate sale number is auto-confirmed once; a user-typed duplicate asks
//! first.

use jainam_inventory::sale_completion::CompleteSaleReceipt;
use jainam_inventory::sale_document::SaleLineCapture;

use super::*;

impl SaleEntryView {
    fn completion_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        jainam_inventory::logging::error(format!("sale completion stopped: {message}"));
        self.form_error = Some(message.clone());
        self.status = message;
        self.status_kind = StatusKind::Error;
        cx.notify();
    }

    pub(super) fn complete_bill(
        &mut self,
        allow_duplicate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.local_store.is_none() {
            self.retry_database(cx);
        }
        if self.local_store.is_none() {
            self.completion_error("Cannot complete until the local database opens. Retry local database shows the exact path/error; no remote server is needed.", cx);
            return;
        }
        if self.edit_seq.is_some() || editor_has_content(&self.build_snapshot(cx)) {
            self.completion_error("Finish the item editor with Add/Update or Clear/Cancel before completing. Your unadded inputs were kept.", cx);
            window.focus(&self.add_item_focus.clone());
            return;
        }
        if self.save_conflict.is_some() || !self.autosave_enabled || self.draft_store.is_none() {
            self.completion_error("Completion is paused while the local session has a save conflict or is unavailable. Values were kept; save a draft for recovery and reopen the latest saved revision.", cx);
            return;
        }
        if !self.validate_customer_fields(window, cx) {
            return;
        }
        if let Err(error) = self.normalize_bill_date(cx) {
            self.completion_error(error, cx);
            self.focus_field(FocusField::Date, window, cx);
            return;
        }
        if let Some(message) =
            bill_completion_blocker(!self.lines.is_empty(), &self.bill_preview(cx))
        {
            self.completion_error(message, cx);
            return;
        }
        self.sync_default_payment_amounts(cx);
        if let PaymentSetValidation::Invalid { message } = self.validate_current_payments(cx) {
            self.completion_error(message, cx);
            return;
        }
        let capture = match capture_from_ui_snapshot(self.document_id, &self.build_snapshot(cx)) {
            Ok(capture) => capture,
            Err(error) => {
                self.completion_error(error.to_string(), cx);
                return;
            }
        };
        let payments = self
            .read_payment_values(cx)
            .into_iter()
            .map(|value| SalePaymentInput {
                payment_id: value.payment_id,
                method: value.method.key().into(),
                amount: value.amount,
                reference: value.reference,
            })
            .collect::<Vec<_>>();
        if !self.device_registered {
            match self
                .local_store
                .as_mut()
                .unwrap()
                .register_purchase_device(self.device_id, &self.device_display_name)
            {
                Ok(_) => self.device_registered = true,
                Err(error) => {
                    self.completion_error(
                        format!("Could not register local device attribution: {error}"),
                        cx,
                    );
                    return;
                }
            }
        }
        let attribution = PurchaseAttribution {
            user_id: None,
            device_id: Some(self.device_id),
            client_ip: None,
        };
        let fingerprint = serde_json::to_string(&(
            self.typed_revision,
            self.completed_revision.unwrap_or(0),
            &capture,
            &payments,
            &attribution,
        ))
        .expect("serializable sale");

        // Pre-completion negative-stock projection, keyed to this exact request.
        // A bill change produces a new fingerprint and re-opens the projection.
        if self.negative_stock_confirmed.as_deref() != Some(fingerprint.as_str()) {
            match self.project_negative_stock(&capture) {
                Ok(items) if !items.is_empty() => {
                    self.pending_negative_stock = Some(NegativeStockPrompt {
                        fingerprint: fingerprint.clone(),
                        items,
                    });
                    self.form_error = None;
                    self.status = "Selling below zero stock. Review the projection and choose Sell anyway or Go back; nothing was posted.".to_string();
                    self.status_kind = StatusKind::Warning;
                    window.focus(&self.negative_confirm_focus.clone());
                    cx.notify();
                    return;
                }
                Ok(_) => {}
                Err(error) => {
                    self.completion_error(
                        format!(
                            "Could not verify current stock before completing: {error}. Nothing was posted."
                        ),
                        cx,
                    );
                    return;
                }
            }
        }

        if allow_duplicate
            && self
                .pending_duplicate_number
                .as_ref()
                .map(|value| &value.fingerprint)
                != Some(&fingerprint)
        {
            self.pending_duplicate_number = None;
            self.completion_error("The bill changed after the duplicate warning. Review it and press Complete sale again.", cx);
            return;
        }

        // Oracle F6: re-read each linked item's current default selling price and
        // compare numerically with the entered rate. Only a differing line is an
        // explicit default change, and the names are surfaced honestly.
        let default_updates = self.explicit_default_updates(&capture);

        self.submit_completion(
            capture,
            payments,
            attribution,
            fingerprint,
            allow_duplicate,
            default_updates,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_completion(
        &mut self,
        capture: SaleCapture,
        payments: Vec<SalePaymentInput>,
        attribution: PurchaseAttribution,
        fingerprint: String,
        allow_duplicate: bool,
        default_updates: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command_id = self
            .pending_complete
            .as_ref()
            .filter(|pending| pending.fingerprint == fingerprint)
            .and_then(|pending| pending.request.as_ref())
            .filter(|request| request.allow_duplicate_sale_number == allow_duplicate)
            .map(|request| request.command_id)
            .unwrap_or_else(Uuid::new_v4);
        let request = CompleteSaleBill {
            command_id,
            document_id: self.document_id,
            expected_revision: self.typed_revision,
            expected_completed_revision: self.completed_revision.unwrap_or(0),
            capture: capture.clone(),
            attribution: attribution.clone(),
            payments: payments.clone(),
            allow_duplicate_sale_number: allow_duplicate,
        };
        self.pending_complete = Some(PendingComplete {
            command_id,
            fingerprint: fingerprint.clone(),
            request: Some(request.clone()),
        });
        if !self.persist_snapshot(self.build_snapshot(cx)) {
            self.completion_error("Completion was not attempted: its retry command could not be saved to the local session. Entered values remain here.", cx);
            return;
        }
        let result = self
            .local_store
            .as_mut()
            .unwrap()
            .complete_sale_bill(request);
        match result {
            Ok(receipt) => self.apply_completion_receipt(receipt, &capture, &default_updates, cx),
            Err(StorageError::DuplicateInvoiceConfirmationRequired { warnings }) => {
                let auto_allocated = capture.sale_number.trim().is_empty();
                // A system-allocated duplicate is not a user decision: auto-confirm
                // and retry exactly once with a fresh command id.
                if auto_allocated
                    && !allow_duplicate
                    && self.auto_duplicate_retried.as_deref() != Some(fingerprint.as_str())
                {
                    self.auto_duplicate_retried = Some(fingerprint.clone());
                    self.pending_complete = None;
                    self.submit_completion(
                        capture,
                        payments,
                        attribution,
                        fingerprint,
                        true,
                        default_updates,
                        window,
                        cx,
                    );
                    return;
                }
                self.pending_duplicate_number = Some(DuplicateNumberPrompt {
                    fingerprint,
                    warnings: warnings.clone(),
                    auto_allocated,
                });
                self.form_error = None;
                self.status = "Duplicate sale number found. Review the warning and choose Continue anyway or Change number; nothing was posted.".to_string();
                self.status_kind = StatusKind::Warning;
                window.focus(&self.duplicate_number_confirm_focus.clone());
            }
            Err(error) => {
                if let StorageError::StaleRevision {
                    current_revision, ..
                } = &error
                {
                    self.save_conflict = Some(SaveConflict {
                        document_id: self.document_id,
                        expected_revision: self.typed_revision,
                        current_revision: *current_revision,
                    });
                }
                if matches!(error, StorageError::StaleCompletion { .. }) {
                    self.save_conflict = Some(SaveConflict {
                        document_id: self.document_id,
                        expected_revision: self.typed_revision,
                        current_revision: self.typed_revision,
                    });
                }
                self.pending_duplicate_number = None;
                self.completion_error(format!("Sale not completed: {error}. Values were kept. For a revision conflict reopen and review the latest saved sale; other errors can be retried safely."), cx);
            }
        }
        cx.notify();
    }

    fn apply_completion_receipt(
        &mut self,
        receipt: CompleteSaleReceipt,
        capture: &SaleCapture,
        default_updates: &[String],
        cx: &mut Context<Self>,
    ) {
        if let Some(party_id) = receipt.customer_party_id {
            self.customer_party_id = Some(party_id);
            self.customer_linked_name = Some(
                self.customer
                    .customer_name
                    .read(cx)
                    .content()
                    .trim()
                    .to_owned(),
            );
        }
        self.typed_revision = receipt.revision;
        // The completion may have allocated a blank sale number; show the
        // number this bill is now recorded under.
        if self
            .customer
            .sale_number
            .read(cx)
            .content()
            .trim()
            .is_empty()
            && !receipt.sale_number.trim().is_empty()
        {
            set_text(&self.customer.sale_number, receipt.sale_number.clone(), cx);
        }
        self.pending_complete = None;
        self.pending_negative_stock = None;
        self.negative_stock_confirmed = None;
        self.pending_duplicate_number = None;
        self.auto_duplicate_retried = None;
        self.pending_save = None;
        self.save_conflict = None;
        self.form_error = None;
        self.loading_document = true;
        self.load_completion_for_document(cx);
        self.loading_document = false;
        let checkpoint = self.persist_snapshot(self.build_snapshot(cx));
        self.baseline_snapshot = Some(self.build_snapshot(cx));
        self.refresh_search(cx);
        self.refresh_customer_matches(cx);

        let line_names: Vec<(Uuid, String)> = capture
            .lines
            .iter()
            .filter_map(|line| line.item_id.map(|id| (id, line.item_name.clone())))
            .collect();
        let warnings: Vec<String> = receipt
            .warnings
            .iter()
            .map(|warning| name_line_uuids(warning, &line_names))
            .collect();
        let duplicates = if receipt.duplicate_sale_number_warnings.is_empty() {
            String::new()
        } else {
            format!(
                " Duplicate sale number warning: {}.",
                receipt.duplicate_sale_number_warnings.join(" ")
            )
        };
        let warning_text = if warnings.is_empty() {
            String::new()
        } else {
            format!(" {}", warnings.join(" "))
        };
        let updates = if default_updates.is_empty() {
            String::new()
        } else {
            format!(
                " Selling-price default updated for: {}.",
                default_updates.join(", ")
            )
        };
        let checkpoint_text = if checkpoint {
            String::new()
        } else {
            " Session checkpoint failed; the completed sale is safe in inventory. Reopen it before editing further.".to_string()
        };
        let number = if receipt.sale_number.trim().is_empty() {
            "(system-allocated)".to_string()
        } else {
            receipt.sale_number.clone()
        };
        self.status = format!(
            "Completed locally · revision {} · sale {} · total ₹{} · paid ₹{} · outstanding ₹{}. Stock deducted and customer payments recorded.{duplicates}{warning_text}{updates}{checkpoint_text}",
            receipt.revision, number, receipt.total, receipt.paid, receipt.balance
        );
        self.status_kind = if checkpoint && warnings.is_empty() && duplicates.is_empty() {
            StatusKind::Info
        } else {
            StatusKind::Warning
        };
        self.show_toast(
            format!(
                "Sale saved · total ₹{} · paid ₹{} · outstanding ₹{}",
                receipt.total, receipt.paid, receipt.balance
            ),
            self.status_kind,
            cx,
        );
    }

    /// The item's current `default_selling_price`, read through the bounded
    /// catalog search and narrowed to the exact linked id. Never fabricated.
    fn current_default_selling_price(&self, line: &SaleLineCapture) -> Option<String> {
        let store = self.local_store.as_ref()?;
        let item_id = line.item_id?;
        let query = if !line.barcode.trim().is_empty() {
            line.barcode.trim().to_string()
        } else {
            line.item_name.trim().to_string()
        };
        if query.is_empty() {
            return None;
        }
        let matches = store.search_purchase_items(&query, SUGGESTION_LIMIT).ok()?;
        matches
            .into_iter()
            .find(|matched| matched.item_id == item_id)
            .map(|matched| matched.default_selling_price)
    }

    /// Item names whose entered rate differs numerically from the item's current
    /// stored default — the only lines the completion will treat as an explicit
    /// selling-price change. Deduplicated, in bill order.
    fn explicit_default_updates(&self, capture: &SaleCapture) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for line in &capture.lines {
            if line.item_id.is_none() || line.selling_price.trim().is_empty() {
                continue;
            }
            let current = self.current_default_selling_price(line);
            if !rate_is_explicit_change(&line.selling_price, current.as_deref()) {
                continue;
            }
            let name = line.item_name.trim();
            if !name.is_empty()
                && !names
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(name))
            {
                names.push(name.to_string());
            }
        }
        names
    }

    /// Projected stock per linked item after this bill, returning the items that
    /// would go negative with their projected quantity. Quantities of the same
    /// item on several lines are summed. Reads current stock for each item.
    fn project_negative_stock(
        &self,
        capture: &SaleCapture,
    ) -> Result<Vec<(String, String)>, StorageError> {
        let Some(store) = self.local_store.as_ref() else {
            return Ok(Vec::new());
        };
        let mut totals: Vec<(Uuid, String, rust_decimal::Decimal)> = Vec::new();
        for line in &capture.lines {
            let Some(item_id) = line.item_id else {
                continue;
            };
            let Ok(quantity) = rust_decimal::Decimal::from_str_exact(line.quantity.trim()) else {
                continue;
            };
            if let Some(entry) = totals.iter_mut().find(|(id, _, _)| *id == item_id) {
                entry.2 += quantity;
            } else {
                totals.push((item_id, line.item_name.clone(), quantity));
            }
        }
        let mut negatives = Vec::new();
        for (item_id, name, requested) in totals {
            let current_text = store.item_stock_quantity(item_id)?;
            let current = rust_decimal::Decimal::from_str_exact(current_text.trim())
                .unwrap_or(rust_decimal::Decimal::ZERO);
            let projected = current - requested;
            if projected < rust_decimal::Decimal::ZERO {
                let display = if name.trim().is_empty() {
                    "(unnamed item)".to_string()
                } else {
                    name.trim().to_string()
                };
                negatives.push((display, projected.normalize().to_string()));
            }
        }
        Ok(negatives)
    }

    pub(super) fn confirm_negative_stock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.pending_negative_stock.take() else {
            return;
        };
        // The stored fingerprint is checked again inside complete_bill, so a bill
        // edited between the prompt and this click re-opens the projection.
        self.negative_stock_confirmed = Some(prompt.fingerprint);
        self.complete_bill(false, window, cx);
    }

    pub(super) fn confirm_duplicate_number(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_duplicate_number.is_some() {
            self.complete_bill(true, window, cx);
        }
    }

    pub(super) fn load_completion_for_document(&mut self, cx: &mut Context<Self>) {
        let result = self
            .local_store
            .as_ref()
            .map(|store| store.load_sale_completion_state(self.document_id));
        match result {
            Some(Ok(Some(state))) => {
                let pricing = self
                    .local_store
                    .as_ref()
                    .unwrap()
                    .load_sale_revision(self.document_id, state.completed_revision)
                    .ok()
                    .flatten()
                    .map(|saved| pricing_fingerprint(&saved.capture));
                self.frozen_calculation = Some(state.snapshot.clone());
                self.frozen_pricing_fingerprint = pricing;
                self.completed_revision = Some(state.completed_revision);
                self.frozen_completion = Some(FrozenCompletionSummary {
                    revision: self.typed_revision,
                    completed_revision: state.completed_revision,
                    total: state.total,
                    paid: state.paid,
                    balance: state.balance,
                    accounting_status: state.accounting_status,
                });
                self.payments = state
                    .payments
                    .into_iter()
                    .map(|payment| {
                        make_payment_row(
                            payment.payment_id,
                            PaymentMethod::from_key(&payment.method),
                            &payment.amount,
                            &payment.reference,
                            false,
                            cx,
                        )
                    })
                    .collect();
                self.payments_touched = true;
                let ids = self
                    .payments
                    .iter()
                    .map(|row| row.payment_id)
                    .collect::<Vec<_>>();
                for id in ids {
                    self.observe_payment_row(id, cx);
                }
            }
            Some(Ok(None)) => {
                self.completed_revision = None;
                self.frozen_completion = None;
                self.frozen_calculation = None;
                self.frozen_pricing_fingerprint = None;
                if self.payments.is_empty() {
                    self.payments_touched = false;
                }
            }
            Some(Err(error)) => {
                self.save_conflict = Some(SaveConflict {
                    document_id: self.document_id,
                    expected_revision: self.typed_revision,
                    current_revision: self.typed_revision,
                });
                self.status = format!(
                    "Cannot read completed state: {error}. Completion paused; values kept."
                );
                self.status_kind = StatusKind::Error;
            }
            None => {}
        }
    }

    pub(super) fn frozen_for_current(&self, cx: &App) -> Option<&SaleCalculationSnapshot> {
        let capture = capture_from_ui_snapshot(self.document_id, &self.build_snapshot(cx)).ok()?;
        if self.frozen_pricing_fingerprint.as_ref()? == &pricing_fingerprint(&capture) {
            self.frozen_calculation.as_ref()
        } else {
            None
        }
    }

    pub(super) fn frozen_bill_preview(&self, snapshot: &SaleCalculationSnapshot) -> BillPreview {
        let bill = &snapshot.bill;
        let parsed: Result<BillAmounts, PriceError> = (|| {
            Ok(BillAmounts {
                items_total: saved_number(&bill.items_total)?,
                item_gst: saved_number(&bill.item_gst)?,
                bill_discount: saved_number(&bill.bill_discount)?,
                freight: saved_number(&bill.freight)?,
                roundoff: saved_number(&bill.roundoff)?,
                precision_adjustment: saved_number(&bill.precision_adjustment)?,
                payable: saved_number(&bill.payable)?,
            })
        })();
        match parsed {
            Ok(amounts) => BillPreview::Ready(amounts),
            Err(error) => BillPreview::Invalid(error.to_string()),
        }
    }

    pub(super) fn displayed_line_amounts(
        &self,
        line: &DraftLine,
        cx: &App,
    ) -> Result<LineAmounts, PriceError> {
        if let Some(snapshot) = self.frozen_for_current(cx) {
            let capture = capture_from_ui_snapshot(self.document_id, &self.build_snapshot(cx))
                .map_err(|_| PriceError {
                    field: "Snapshot",
                    message: "saved line identity is invalid",
                })?;
            let id = capture
                .lines
                .iter()
                .find(|capture| capture.seq == line.seq)
                .map(|capture| capture.line_id);
            if let Some(frozen) = snapshot
                .lines
                .iter()
                .find(|frozen| Some(frozen.line_id) == id)
            {
                return Ok(LineAmounts {
                    unit_after_discount: saved_number(&frozen.unit_after_discount)?,
                    unit_gst: saved_number(&frozen.unit_gst)?,
                    unit_including_gst: saved_number(&frozen.unit_including_gst)?,
                    quantity: saved_number(&frozen.quantity)?,
                    taxable_total: saved_number(&frozen.taxable_total)?,
                    gst_total: saved_number(&frozen.gst_total)?,
                    total: saved_number(&frozen.total)?,
                });
            }
            return Err(PriceError {
                field: "Snapshot",
                message: "saved line calculation is missing",
            });
        }
        draft_line_amounts(line)
    }

    pub(super) fn retry_database(&mut self, cx: &mut Context<Self>) {
        if self.local_store.is_some() {
            return;
        }
        match crate::local_startup::open_local_store(&self.database_path) {
            Ok(store) => {
                self.local_store = Some(store);
                self.device_registered = false;
                self.refresh_search(cx);
                self.refresh_customer_matches(cx);
                self.refresh_item_matches(cx);
                self.status = format!(
                    "Local inventory database connected at {}. Offline catalog searches and sale saves are available; no remote server is required.",
                    self.database_path.display()
                );
                self.status_kind = StatusKind::Info;
            }
            Err(error) => {
                self.build_note = format!(
                    "Local inventory database open failed: {error} ({})",
                    self.database_path.display()
                );
                self.status = self.build_note.clone();
                jainam_inventory::logging::error(format!(
                    "sale database retry failed: {error} path={}",
                    self.database_path.display()
                ));
                self.status_kind = StatusKind::Error;
            }
        }
        cx.notify();
    }

    pub(super) fn render_negative_stock_confirm(&self, cx: &mut Context<Self>) -> Option<Div> {
        let prompt = self.pending_negative_stock.as_ref()?;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(theme::danger())
                .bg(theme::danger_soft())
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::danger())
                        .child("Selling below zero stock — sell anyway?"),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::ink_soft())
                        .child("These items will go negative after this sale. Nothing has been posted yet."),
                )
                .children(prompt.items.iter().map(|(name, projected)| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(theme::panel())
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name.clone()),
                        )
                        .child(chip(
                            format!("projected {projected}"),
                            theme::danger(),
                            theme::danger_soft(),
                        ))
                }))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.view_button(
                            "Go back",
                            None,
                            self.negative_cancel_focus.clone(),
                            ButtonAction::CancelNegativeStock,
                            ButtonStyle::Secondary,
                            cx,
                        ))
                        .child(self.view_button(
                            "Sell anyway",
                            None,
                            self.negative_confirm_focus.clone(),
                            ButtonAction::ConfirmNegativeStock,
                            ButtonStyle::Primary,
                            cx,
                        )),
                ),
        )
    }

    pub(super) fn render_duplicate_number_confirm(&self, cx: &mut Context<Self>) -> Option<Div> {
        let prompt = self.pending_duplicate_number.as_ref()?;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(theme::warning())
                .bg(theme::warning_soft())
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::warning())
                        .child("Duplicate sale number — complete a separate bill?"),
                )
                .children(prompt.warnings.iter().map(|warning| {
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::ink_soft())
                        .child(warning.clone())
                }))
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(theme::ink_soft())
                        .child(if prompt.auto_allocated {
                            "The number was allocated by the system. Continuing keeps this sale under the allocated number; nothing was posted yet."
                        } else {
                            "You typed this number. Change it to a distinct number or continue anyway; nothing was posted yet."
                        }),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.view_button(
                            "Change number",
                            None,
                            self.duplicate_number_cancel_focus.clone(),
                            ButtonAction::CancelDuplicateNumber,
                            ButtonStyle::Secondary,
                            cx,
                        ))
                        .child(self.view_button(
                            "Continue anyway",
                            None,
                            self.duplicate_number_confirm_focus.clone(),
                            ButtonAction::ConfirmDuplicateNumber,
                            ButtonStyle::Primary,
                            cx,
                        )),
                ),
        )
    }
}

fn pricing_fingerprint(capture: &SaleCapture) -> String {
    let lines = capture
        .lines
        .iter()
        .map(|line| {
            (
                &line.line_id,
                &line.item_id,
                &line.quantity,
                &line.selling_price,
                &line.item_discount_mode,
                &line.item_discount_value,
            )
        })
        .collect::<Vec<_>>();
    serde_json::to_string(&(lines, &capture.adjustment)).expect("serializable sale pricing")
}

fn saved_number(value: &str) -> Result<rust_decimal::Decimal, PriceError> {
    rust_decimal::Decimal::from_str_exact(value).map_err(|_| PriceError {
        field: "Snapshot",
        message: "saved exact amount is invalid",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_numbers_round_trip_exactly() {
        assert_eq!(saved_number("140").unwrap().to_string(), "140");
        assert!(saved_number("not-a-number").is_err());
    }

    #[test]
    fn negative_projection_sums_quantities_per_item() {
        // Pure merge/projection arithmetic mirrored from `project_negative_stock`.
        use rust_decimal::Decimal;
        let mut totals: Vec<(Uuid, Decimal)> = Vec::new();
        let item = Uuid::new_v4();
        for quantity in ["2", "3"] {
            let qty = Decimal::from_str_exact(quantity).unwrap();
            if let Some(entry) = totals.iter_mut().find(|(id, _)| *id == item) {
                entry.1 += qty;
            } else {
                totals.push((item, qty));
            }
        }
        assert_eq!(totals[0].1, Decimal::from(5));
        let current = Decimal::from(4);
        assert!(current - totals[0].1 < Decimal::ZERO);
    }
}
