use super::*;

impl PurchaseEntryView {
    fn completion_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        jainam_inventory::logging::error(format!("completion stopped: {message}"));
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
            self.completion_error("Cannot complete until the local database opens. Retry local database shows the exact path/error; no remote server is needed.",cx);
            return;
        }
        if self.edit_seq.is_some() || edit::editor_has_content(&self.build_snapshot(cx)) {
            self.completion_error("Finish the item editor with Add/Update or Clear/Cancel before completing. Your unadded inputs were kept.",cx);
            window.focus(&self.add_item_focus.clone());
            return;
        }
        if self.save_conflict.is_some() || !self.autosave_enabled || self.draft_store.is_none() {
            self.completion_error("Completion is paused while the local session has a save conflict or is unavailable. Values were kept; save a bill draft for recovery and reopen/review the latest saved revision.",cx);
            return;
        }
        if !self.validate_supplier_fields(window, cx) {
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
            .map(|value| PurchasePaymentInput {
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
        .expect("serializable purchase");
        if allow_duplicate
            && self
                .pending_duplicate_complete
                .as_ref()
                .map(|value| &value.0)
                != Some(&fingerprint)
        {
            self.pending_duplicate_complete = None;
            self.completion_error("The bill changed after the duplicate warning. Review it and press Complete bill again.",cx);
            return;
        }
        let command_id = self
            .pending_complete
            .as_ref()
            .filter(|pending| pending.fingerprint == fingerprint)
            .and_then(|pending| pending.request.as_ref())
            .filter(|request| request.allow_duplicate_invoice == allow_duplicate)
            .map(|request| request.command_id)
            .unwrap_or_else(Uuid::new_v4);
        let request = CompletePurchaseBill {
            command_id,
            document_id: self.document_id,
            expected_revision: self.typed_revision,
            expected_completed_revision: self.completed_revision.unwrap_or(0),
            capture,
            attribution,
            payments,
            allow_duplicate_invoice: allow_duplicate,
        };
        self.pending_complete = Some(PendingComplete {
            command_id,
            fingerprint: fingerprint.clone(),
            request: Some(request.clone()),
        });
        if !self.persist_snapshot(self.build_snapshot(cx)) {
            self.completion_error("Completion was not attempted: its retry command could not be saved to the local session. Entered values remain here.",cx);
            return;
        }
        let result = self
            .local_store
            .as_mut()
            .unwrap()
            .complete_purchase_bill(request);
        match result {
            Ok(receipt) => {
                if let Some(party_id) = receipt.supplier_party_id {
                    self.supplier_party_id = Some(party_id);
                    self.supplier_linked_name = Some(
                        self.supplier
                            .supplier_name
                            .read(cx)
                            .content()
                            .trim()
                            .to_owned(),
                    );
                }
                self.typed_revision = receipt.revision;
                self.pending_complete = None;
                self.pending_duplicate_complete = None;
                self.pending_save = None;
                self.save_conflict = None;
                self.form_error = None;
                self.loading_document = true;
                self.load_completion_for_document(cx);
                self.loading_document = false;
                let checkpoint = self.persist_snapshot(self.build_snapshot(cx));
                self.baseline_snapshot = Some(self.build_snapshot(cx));
                self.refresh_saved_search(cx);
                self.refresh_history();
                self.refresh_party_matches(cx);
                let _ = self.refresh_sync_cached();
                self.status = format!(
                    "Completed locally · revision {} · payable ₹{} · paid ₹{} · outstanding ₹{}. Stock, supplier facts, input GST and item defaults saved together. Full accounting pending.{}{}",
                    receipt.revision,
                    receipt.payable,
                    receipt.paid,
                    receipt.balance,
                    if checkpoint {
                        String::new()
                    } else {
                        " Session checkpoint failed; the completed bill is safe in inventory. Reopen it before editing further.".into()
                    },
                    if receipt.warnings.is_empty() {
                        String::new()
                    } else {
                        format!(" {}", receipt.warnings.join(" "))
                    }
                );
                self.status_kind = if checkpoint && receipt.warnings.is_empty() {
                    StatusKind::Info
                } else {
                    StatusKind::Warning
                };
                // The saved-bill popup feedback: a self-dismissing confirmation
                // over the workspace in addition to the persistent status.
                self.show_toast(
                    format!(
                        "Bill saved · payable ₹{} · paid ₹{} · outstanding ₹{}",
                        receipt.payable, receipt.paid, receipt.balance
                    ),
                    self.status_kind,
                    cx,
                );
            }
            Err(StorageError::DuplicateInvoiceConfirmationRequired { warnings }) => {
                self.pending_duplicate_complete = Some((fingerprint, warnings));
                self.form_error = None;
                self.status="Duplicate supplier invoice found. Review the warning and choose Complete anyway or Cancel; nothing was posted.".into();
                self.status_kind = StatusKind::Warning;
                window.focus(&self.duplicate_confirm_focus.clone());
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
                self.pending_duplicate_complete = None;
                self.completion_error(format!("Bill not completed: {error}. Values were kept. For a revision conflict reopen and review the latest saved bill; other errors can be retried safely."),cx);
            }
        }
        cx.notify();
    }

    pub(super) fn load_completion_for_document(&mut self, cx: &mut Context<Self>) {
        let result = self
            .local_store
            .as_ref()
            .map(|store| store.load_purchase_completion_state(self.document_id));
        match result {
            Some(Ok(Some(state))) => {
                let pricing = self
                    .local_store
                    .as_ref()
                    .unwrap()
                    .load_purchase_revision(self.document_id, state.completed_revision)
                    .ok()
                    .flatten()
                    .map(|saved| pricing_fingerprint(&saved.capture));
                self.frozen_calculation = Some(state.snapshot.clone());
                self.frozen_pricing_fingerprint = pricing;
                self.completed_revision = Some(state.completed_revision);
                self.frozen_completion = Some(FrozenCompletionSummary {
                    revision: self.typed_revision,
                    completed_revision: state.completed_revision,
                    payable: state.payable,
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

    pub(super) fn frozen_for_current(&self, cx: &App) -> Option<&CalculationSnapshot> {
        let capture = capture_from_ui_snapshot(self.document_id, &self.build_snapshot(cx)).ok()?;
        if self.frozen_pricing_fingerprint.as_ref()? == &pricing_fingerprint(&capture) {
            self.frozen_calculation.as_ref()
        } else {
            None
        }
    }

    pub(super) fn frozen_bill_preview(&self, snapshot: &CalculationSnapshot) -> BillPreview {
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
                self.refresh_saved_search(cx);
                self.refresh_party_matches(cx);
                self.refresh_item_matches(cx);
                let _ = self.refresh_sync_cached();
                self.status = format!(
                    "Local inventory database connected at {}. Offline catalog searches and purchase saves are available; no remote server is required.",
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
                    "database retry failed: {error} path={}",
                    self.database_path.display()
                ));
                self.status_kind = StatusKind::Error;
            }
        }
        cx.notify();
    }

    pub(super) fn refresh_history(&mut self) {
        match self
            .local_store
            .as_ref()
            .map(|store| store.purchase_history(self.document_id))
        {
            Some(Ok(history)) => self.history = history,
            _ => self.history.clear(),
        }
    }

    pub(super) fn render_completion_confirm(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (_, warnings) = self.pending_duplicate_complete.as_ref()?;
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
                .child("Duplicate invoice — complete a separate bill?")
                .child(warnings.join(" "))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.view_button(
                            "Cancel",
                            None,
                            self.duplicate_cancel_focus.clone(),
                            ButtonAction::CancelDuplicateCompletion,
                            ButtonStyle::Secondary,
                            cx,
                        ))
                        .child(self.view_button(
                            "Complete anyway",
                            None,
                            self.duplicate_confirm_focus.clone(),
                            ButtonAction::ConfirmDuplicateCompletion,
                            ButtonStyle::Primary,
                            cx,
                        )),
                ),
        )
    }

    pub(super) fn render_history(&self) -> Option<gpui::Stateful<Div>> {
        if !self.show_history {
            return None;
        }
        let mut panel = div()
            .id("purchase-history")
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .max_h(px(260.))
            .overflow_y_scroll()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .child("Purchase revision history · full accounting pending");
        if self.history.is_empty() {
            panel = panel.child("No saved revisions for this bill yet.");
        }
        for operation in self.history.iter().rev() {
            let actor = operation
                .attribution
                .user_display_name
                .as_deref()
                .unwrap_or("No signed-in user");
            let device = operation
                .attribution
                .device_display_name
                .as_deref()
                .unwrap_or("Unknown device");
            let mut group = div()
                .flex()
                .flex_col()
                .gap_1()
                .text_size(px(10.5))
                .child(format!(
                    "Revision {} · {} · {} · {device} · {actor}",
                    operation.revision,
                    operation.operation,
                    audit_timestamp(operation.occurred_at_ms)
                ));
            for change in &operation.changes {
                group = group.child(format!(
                    "{}: {} → {}",
                    change.field,
                    change.before.as_deref().unwrap_or("—"),
                    change.after.as_deref().unwrap_or("—")
                ));
            }
            panel = panel.child(group);
        }
        Some(panel)
    }
}

fn pricing_fingerprint(capture: &jainam_inventory::purchase_document::PurchaseCapture) -> String {
    let lines = capture
        .lines
        .iter()
        .map(|line| {
            (
                &line.line_id,
                &line.item_id,
                &line.quantity,
                &line.vendor_rate,
                &line.item_discount_mode,
                &line.item_discount_value,
                &line.gst_mode,
                &line.sgst,
                &line.cgst,
                &line.igst,
            )
        })
        .collect::<Vec<_>>();
    serde_json::to_string(&(lines, &capture.adjustment)).expect("serializable purchase pricing")
}

fn saved_number(value: &str) -> Result<rust_decimal::Decimal, PriceError> {
    rust_decimal::Decimal::from_str_exact(value).map_err(|_| PriceError {
        field: "Snapshot",
        message: "saved exact amount is invalid",
    })
}

/// UTC civil timestamp using integer Gregorian arithmetic, with no date library.
fn audit_timestamp(milliseconds: i64) -> String {
    let seconds = milliseconds.div_euclid(1000);
    let days = seconds.div_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    let time = seconds.rem_euclid(86400);
    format!(
        "{day:02}/{month:02}/{year:04} {:02}:{:02}:{:02} UTC",
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audit_times_are_day_first_and_utc() {
        assert_eq!(audit_timestamp(0), "01/01/1970 00:00:00 UTC");
        assert_eq!(audit_timestamp(86400000), "02/01/1970 00:00:00 UTC");
    }

    fn payment(id: Uuid, amount: &str) -> PaymentValue {
        PaymentValue {
            payment_id: id,
            method: PaymentMethod::Cash,
            amount: amount.into(),
            reference: String::new(),
        }
    }

    #[test]
    fn unpaid_credit_is_empty_and_split_payments_are_one_total_set() {
        use rust_decimal::Decimal;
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
    }

    #[test]
    fn invalid_payment_identity_amount_or_overpayment_is_not_completion_ready() {
        use rust_decimal::Decimal;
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
}
