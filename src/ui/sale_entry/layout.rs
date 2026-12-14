//! Compact sale workspace: customer context, line editor, then the bill.
//!
//! Mirrors the purchase page's visual language with sale semantics: the line
//! rate is the GST-inclusive selling price, MRP is a read-only reference, and no
//! GST inputs are rendered anywhere. The shared editor loads an added row on
//! click for an explicit Update/Cancel; the saved row is not replaced until the
//! update is durably staged.

use super::*;

impl SaleEntryView {
    pub(super) fn render_workspace(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        div().size_full().flex().flex_row().min_h_0().child(
            div()
                .id("sale-workspace-main")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(self.workspace_navigation(cx))
                .children(self.render_local_db_banner(cx))
                .child(self.render_sale_page(window, cx)),
        )
    }

    fn render_sale_page(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("sale-workspace-content-scroll")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .px_3()
                    .gap_2()
                    .child(self.workspace_heading(window, cx))
                    .children(self.render_new_bill_confirm(cx))
                    .children(self.render_negative_stock_confirm(cx))
                    .children(self.render_duplicate_number_confirm(cx))
                    .children(
                        self.pending_reopen
                            .as_ref()
                            .map(|_| self.render_reopen_confirm(cx)),
                    )
                    .children(self.show_help.then(|| self.render_help_panel()))
                    .child(self.workspace_customer(window, cx))
                    .children(
                        self.pending_duplicate_customer
                            .is_some()
                            .then(|| self.render_duplicate_customer_warning(cx))
                            .flatten(),
                    )
                    .child(self.workspace_editor(window, cx))
                    .child(self.workspace_table(cx))
                    .child(self.workspace_totals(cx))
                    .child(self.workspace_payments(cx)),
            )
            .child(self.workspace_actions(cx))
    }

    fn workspace_navigation(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(44.))
            .px_4()
            .bg(theme::sidebar())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::BOLD)
                            .child("Jainam Book House"),
                    )
                    .child(
                        div()
                            .text_color(theme::accent())
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Sales"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if self.local_store.is_some() {
                                theme::accent()
                            } else {
                                theme::warning()
                            })
                            .child(local_inventory_db_label(self.local_store.is_some())),
                    )
                    .child(self.view_button(
                        "Keyboard",
                        None,
                        self.help_focus.clone(),
                        ButtonAction::ToggleHelp,
                        ButtonStyle::Secondary,
                        cx,
                    )),
            )
    }

    fn render_local_db_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.local_store.is_some() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .px_4()
                .py_2()
                .bg(theme::warning_soft())
                .border_b_1()
                .border_color(theme::warning())
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::warning())
                        .child(LOCAL_DB_UNAVAILABLE_TITLE),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::ink_soft())
                        .child(local_inventory_db_unavailable_detail(&self.build_note)),
                )
                .child(self.view_button(
                    "Retry local database",
                    None,
                    self.retry_database_focus.clone(),
                    ButtonAction::RetryDatabase,
                    ButtonStyle::Primary,
                    cx,
                )),
        )
    }

    fn render_new_bill_confirm(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.pending_new_bill {
            return None;
        }
        Some(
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
                                .child("Start a new sale?"),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(theme::ink_soft())
                                .child("This replaces the current working values and raw session snapshot. No saved draft document is overwritten."),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.view_button(
                            "Keep current",
                            None,
                            self.new_bill_cancel_focus.clone(),
                            ButtonAction::CancelNewBill,
                            ButtonStyle::Secondary,
                            cx,
                        ))
                        .child(self.view_button(
                            "Start new sale",
                            None,
                            self.new_bill_confirm_focus.clone(),
                            ButtonAction::ConfirmNewBill,
                            ButtonStyle::Primary,
                            cx,
                        )),
                ),
        )
    }

    fn render_reopen_confirm(&self, cx: &mut Context<Self>) -> Div {
        let label = self
            .pending_reopen
            .as_ref()
            .map(|document| sale_result_label(document))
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
                            .child(format!("Open saved sale \"{label}\"?")),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(theme::ink_soft())
                            .child("This replaces the current working draft."),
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

    fn workspace_heading(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(48.))
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .child("Sale entry"),
                    )
                    .child(chip(
                        if self.completed_revision.is_some() {
                            "Completed locally · editable"
                        } else {
                            "Draft · not posted"
                        },
                        theme::accent(),
                        theme::accent_soft(),
                    )),
            )
            .child(
                div()
                    .w(px(360.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                    this.search_popup_clicked = true;
                                    this.reopen_search_popup(cx);
                                }),
                            )
                            .child(self.search.clone())
                            .children(
                                self.search_popup_visible(window, cx)
                                    .then(|| self.render_search_results(cx))
                                    .flatten()
                                    .map(search_popup),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(theme::ink_muted())
                            .child("Ctrl F"),
                    ),
            )
    }

    pub(super) fn search_popup_visible(&self, window: &Window, cx: &App) -> bool {
        self.search_checked
            && (self.search.read(cx).handle().is_focused(window)
                || self.search_from.read(cx).handle().is_focused(window)
                || self.search_to.read(cx).handle().is_focused(window)
                || self.search_apply_focus.is_focused(window)
                || self.search_today_focus.is_focused(window)
                || self.search_all_dates_focus.is_focused(window)
                || self.search_load_more_focus.is_focused(window)
                || self
                    .result_focuses
                    .iter()
                    .any(|handle| handle.is_focused(window)))
    }

    fn workspace_customer(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let customer_name_ready =
            catalog_party_name(&self.customer.customer_name.read(cx).content().to_string())
                .is_some();
        let catalog_available = self.local_store.is_some();
        let can_save_customer = customer_name_ready && catalog_available;
        let customer_saved_now = self.customer_saved.is_some();
        panel()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_end()
                    .child(
                        compact_field("Customer / walk-in", self.customer.customer_name.clone())
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .children(
                                self.customer
                                    .customer_name
                                    .read(cx)
                                    .handle()
                                    .is_focused(window)
                                    .then(|| self.render_customer_suggestions(cx))
                                    .flatten()
                                    .map(|list| input_dropdown(list, "customer-popup")),
                            ),
                    )
                    .child(
                        compact_field("Sale number", self.customer.sale_number.clone()).w(px(150.)),
                    )
                    .child(compact_field("Bill date", self.customer.bill_date.clone()).w(px(142.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w(px(156.))
                            .child(label("Payment"))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(self.view_button(
                                        "Cash",
                                        None,
                                        self.payment_cash_focus.clone(),
                                        ButtonAction::SetPayment(PaymentMode::Cash),
                                        if self.payment_mode == PaymentMode::Cash {
                                            ButtonStyle::Active
                                        } else {
                                            ButtonStyle::Secondary
                                        },
                                        cx,
                                    ))
                                    .child(self.view_button(
                                        "Credit",
                                        None,
                                        self.payment_credit_focus.clone(),
                                        ButtonAction::SetPayment(PaymentMode::Credit),
                                        if self.payment_mode == PaymentMode::Credit {
                                            ButtonStyle::Active
                                        } else {
                                            ButtonStyle::Secondary
                                        },
                                        cx,
                                    )),
                            ),
                    )
                    .child(self.view_button(
                        if self.show_customer_details {
                            "Hide contact"
                        } else {
                            "Contact details"
                        },
                        None,
                        self.customer_details_focus.clone(),
                        ButtonAction::ToggleCustomerDetails,
                        ButtonStyle::Secondary,
                        cx,
                    )),
            )
            .child(self.render_sale_number_hint())
            .children(self.show_customer_details.then(|| {
                div()
                    .flex()
                    .gap_3()
                    .pt_2()
                    .child(
                        compact_field("Phone · optional", self.customer.contact.clone())
                            .w(px(160.)),
                    )
                    .child(
                        compact_field("GSTIN · optional", self.customer.gstin.clone()).w(px(230.)),
                    )
                    .child(
                        compact_field("Email · optional", self.customer.email.clone()).w(px(240.)),
                    )
                    .child(
                        compact_field("Address · optional", self.customer.address.clone())
                            .flex_1()
                            .min_w_0(),
                    )
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pt_2()
                    .child(self.view_button(
                        if catalog_available {
                            "Save customer now · optional"
                        } else {
                            "Save customer unavailable"
                        },
                        Some(if !catalog_available {
                            "Inventory DB missing"
                        } else if customer_name_ready {
                            "Walk-in stays unlinked if skipped"
                        } else {
                            "Enter customer name"
                        }),
                        self.customer_create_focus.clone(),
                        ButtonAction::CreateCustomer,
                        if customer_saved_now {
                            ButtonStyle::Success
                        } else if can_save_customer {
                            ButtonStyle::Secondary
                        } else {
                            ButtonStyle::Disabled
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(9.5))
                            .text_color(if catalog_available {
                                theme::ink_muted()
                            } else {
                                theme::warning()
                            })
                            .child(if catalog_available {
                                "A walk-in records no party. Select a suggestion to reuse a customer, or save a new one here."
                            } else {
                                "Customer catalog unavailable: the inventory database is not open in this session."
                            }),
                    ),
            )
    }

    /// Fixed-height muted hint under the customer row. The height is reserved
    /// even when no preview is available, so the form never jumps as the user
    /// types the sale number or changes the bill date. The text is read-only and
    /// never written into the sale-number input.
    fn render_sale_number_hint(&self) -> Div {
        let text = self
            .sale_number_preview
            .as_deref()
            .map(|number| format!("Next invoice: {number}"))
            .unwrap_or_default();
        div()
            .h(px(14.))
            .flex()
            .items_center()
            .text_size(px(9.5))
            .text_color(theme::ink_muted())
            .child(text)
    }

    fn render_customer_suggestions(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.customer_matches.is_empty() && self.customer_error.is_none() {
            return None;
        }
        let mut list = div().flex().flex_col().gap_1().p_1();
        if let Some(error) = &self.customer_error {
            list = list.child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::warning())
                    .child(format!("Customer search failed: {error}")),
            );
        }
        list = list.children(
            self.customer_matches
                .iter()
                .take(SUGGESTION_LIMIT)
                .enumerate()
                .map(|(index, party)| {
                    let highlighted = index == self.customer_highlight;
                    div()
                        .id(SharedString::from(format!(
                            "sale-customer-suggestion-{index}"
                        )))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .when(highlighted, |this| this.bg(theme::accent_soft()))
                        .hover(|this| this.bg(theme::accent_soft()))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.select_customer(index, window, cx)
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .truncate()
                                        .child(party.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .text_color(theme::ink_muted())
                                        .truncate()
                                        .child(party.detail()),
                                ),
                        )
                }),
        );
        Some(list)
    }

    fn render_duplicate_customer_warning(&self, cx: &mut Context<Self>) -> Option<Div> {
        let existing_name = self.pending_duplicate_customer.as_ref()?;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .mt_2()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(theme::warning())
                .bg(theme::warning_soft())
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::warning())
                        .child("Duplicate customer with the same details"),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(theme::ink_soft())
                        .child(format!(
                            "Customer \"{existing_name}\" already exists in the catalog with the same contact details. Saving again creates a separate, unmerged record. Nothing was saved yet."
                        )),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .pt_1()
                        .child(self.view_button(
                            "Save duplicate anyway",
                            None,
                            self.customer_duplicate_confirm_focus.clone(),
                            ButtonAction::ConfirmDuplicateCustomer,
                            ButtonStyle::Secondary,
                            cx,
                        ))
                        .child(self.view_button(
                            "Don't save",
                            None,
                            self.customer_duplicate_cancel_focus.clone(),
                            ButtonAction::CancelDuplicateCustomer,
                            ButtonStyle::Secondary,
                            cx,
                        )),
                ),
        )
    }

    fn workspace_editor(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let editing = self.edit_seq;
        let editor_dirty = editing.is_some() || editor_has_content(&self.build_snapshot(cx));
        let commit_available = self.commit_block_reason().is_none();
        let heading = if let Some(seq) = editing {
            format!("Editing line #{seq}")
        } else {
            "Item entry".to_string()
        };
        panel()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .mb_2()
                    .child(section_title(heading))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::ink_muted())
                            .child("Tab to move · scanner Enter moves to item name · Ctrl Enter to add/update"),
                    ),
            )
            .children(self.render_commit_pause())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap_2()
                    .child(
                        compact_field("Barcode / ISBN", self.line_form.barcode.clone())
                            .w(px(172.))
                            .relative()
                            .children(
                                self.line_form
                                    .barcode
                                    .read(cx)
                                    .handle()
                                    .is_focused(window)
                                    .then(|| self.render_item_suggestions(cx))
                                    .flatten()
                                    .map(|list| input_dropdown(list, "sale-barcode-popup")),
                            ),
                    )
                    .child(
                        compact_field("Item name", self.line_form.item_name.clone())
                            .relative()
                            .flex_1()
                            .min_w(px(320.))
                            .children(
                                self.line_form
                                    .item_name
                                    .read(cx)
                                    .handle()
                                    .is_focused(window)
                                    .then(|| self.render_item_suggestions(cx))
                                    .flatten()
                                    .map(|list| input_dropdown(list, "sale-item-popup")),
                            ),
                    )
                    .child(compact_field("Quantity", self.line_form.qty.clone()).w(px(80.)))
                    .child(
                        compact_field("Selling price ₹", self.line_form.rate.clone()).w(px(124.)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w(px(196.))
                            .child(label("Item discount"))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(self.view_button(
                                        item_discount_label(self.item_discount_mode),
                                        None,
                                        self.item_discount_mode_focus.clone(),
                                        ButtonAction::CycleItemDiscount,
                                        ButtonStyle::Secondary,
                                        cx,
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(self.line_form.discount_value.clone()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w(px(96.))
                            .child(label("MRP ₹ · reference"))
                            .child(if self.line_form.mrp.trim().is_empty() {
                                div()
                                    .h(px(28.))
                                    .flex()
                                    .items_center()
                                    .text_size(px(10.5))
                                    .text_color(theme::ink_muted())
                                    .child("—")
                            } else {
                                div()
                                    .h(px(28.))
                                    .flex()
                                    .items_center()
                                    .child(chip(
                                        self.line_form.mrp.clone(),
                                        theme::ink_muted(),
                                        theme::panel_alt(),
                                    ))
                            }),
                    )
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap_2()
                    .mt_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_end()
                            .gap_2()
                            .child(self.view_button(
                                if editing.is_some() {
                                    "Update row"
                                } else {
                                    "Add item"
                                },
                                Some(if commit_available {
                                    "Ctrl Enter"
                                } else {
                                    "Local draft save paused"
                                }),
                                self.add_item_focus.clone(),
                                ButtonAction::AddItem,
                                if commit_available {
                                    ButtonStyle::Primary
                                } else {
                                    ButtonStyle::Disabled
                                },
                                cx,
                            ))
                            .children(editing.is_some().then(|| {
                                self.view_button(
                                    "Cancel edit",
                                    None,
                                    self.cancel_edit_focus.clone(),
                                    ButtonAction::CancelEdit,
                                    ButtonStyle::Secondary,
                                    cx,
                                )
                            }))
                            .children((editing.is_none() && editor_dirty).then(|| {
                                self.view_button(
                                    "Clear entry",
                                    None,
                                    self.clear_entry_focus.clone(),
                                    ButtonAction::ClearEntry,
                                    ButtonStyle::Secondary,
                                    cx,
                                )
                            })),
                    ),
            )
            .child(self.workspace_preview(cx))
    }

    fn render_commit_pause(&self) -> Option<Div> {
        let reason = self.commit_block_reason()?;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .mb_2()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(theme::warning())
                .bg(theme::warning_soft())
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::warning())
                        .child("Item Add/Update paused"),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(theme::ink_soft())
                        .child(reason),
                ),
        )
    }

    fn render_item_suggestions(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.item_matches.is_empty() && self.item_error.is_none() {
            return None;
        }
        let mut list = div().flex().flex_col().gap_1().p_1();
        if let Some(error) = &self.item_error {
            list = list.child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::warning())
                    .child(format!("Item search failed: {error}")),
            );
        }
        list = list.children(
            self.item_matches
                .iter()
                .take(SUGGESTION_LIMIT)
                .enumerate()
                .map(|(index, item)| {
                    let highlighted = index == self.item_highlight;
                    div()
                        .id(SharedString::from(format!("sale-item-suggestion-{index}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .when(highlighted, |this| this.bg(theme::accent_soft()))
                        .hover(|this| this.bg(theme::accent_soft()))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.select_item(index, window, cx)
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .whitespace_normal()
                                        .child(item.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .text_color(theme::ink_muted())
                                        .truncate()
                                        .child(item.detail()),
                                ),
                        )
                        .child(chip(
                            if item.selling_price.trim().is_empty() {
                                "no default price"
                            } else {
                                "selling price default"
                            },
                            theme::ink_muted(),
                            theme::panel(),
                        ))
                }),
        );
        Some(list)
    }

    fn workspace_preview(&self, cx: &mut Context<Self>) -> Div {
        let row = div().flex().items_center().gap_4().mt_2();
        let row = match self.form_preview(cx) {
            PreviewAmounts::Incomplete => row.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::ink_muted())
                    .child("Enter Selling Price and quantity to preview the per-unit price and line total."),
            ),
            PreviewAmounts::Invalid(error) => row
                .child(derived_note("Unit after discount", "—"))
                .child(derived_note("Unit incl. GST", "—"))
                .child(derived_note("Line total", "—"))
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::warning())
                        .child(format!("Not priced: {error}")),
                ),
            PreviewAmounts::Ready(amounts) => row
                .child(derived_note(
                    "Unit after discount",
                    pricing::currency(amounts.unit_after_discount),
                ))
                .child(derived_note(
                    "Unit incl. GST",
                    pricing::currency(amounts.unit_including_gst),
                ))
                .child(derived_note("Line total", pricing::currency(amounts.total))),
        };
        row.children(self.form_error.as_ref().map(|error| {
            div()
                .text_color(theme::danger())
                .text_size(px(11.))
                .child(error.clone())
        }))
    }

    fn workspace_table(&self, cx: &mut Context<Self>) -> Div {
        const REMOVE_WIDTH: f32 = 38.;
        const SEQ_WIDTH: f32 = 38.;
        const BARCODE_WIDTH: f32 = 145.;
        const ITEM_WIDTH: f32 = 420.;
        const GROUP_WIDTH: f32 = 100.;
        const QTY_WIDTH: f32 = 60.;
        const RATE_WIDTH: f32 = 95.;
        const DISC_WIDTH: f32 = 80.;
        const UNIT_DISC_WIDTH: f32 = 110.;
        const TOTAL_WIDTH: f32 = 115.;
        const MRP_WIDTH: f32 = 95.;
        const ROW_HEIGHT: f32 = 31.;

        let width: f32 = REMOVE_WIDTH
            + SEQ_WIDTH
            + BARCODE_WIDTH
            + ITEM_WIDTH
            + GROUP_WIDTH
            + QTY_WIDTH
            + RATE_WIDTH
            + DISC_WIDTH
            + UNIT_DISC_WIDTH
            + TOTAL_WIDTH
            + MRP_WIDTH;
        let body_width = scrollable_table_body_width(width, REMOVE_WIDTH);

        let header = div()
            .flex()
            .h(px(ROW_HEIGHT))
            .items_center()
            .bg(theme::panel_alt())
            .border_b_1()
            .border_color(theme::border())
            .child(table_cell("#", SEQ_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(
                table_cell("Barcode / ISBN", BARCODE_WIDTH, false)
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(table_cell("Item", ITEM_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("Group", GROUP_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("Qty", QTY_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("Selling ₹", RATE_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("Disc.", DISC_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(
                table_cell("Unit after disc.", UNIT_DISC_WIDTH, false)
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(table_cell("Line total ₹", TOTAL_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("MRP ₹", MRP_WIDTH, false).font_weight(FontWeight::SEMIBOLD));

        let remove_rail = div()
            .w(px(REMOVE_WIDTH))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(ROW_HEIGHT))
                    .bg(theme::panel_alt())
                    .border_b_1()
                    .border_color(theme::border()),
            )
            .children(self.lines.iter().rev().map(|line| {
                div()
                    .h(px(ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(self.icon_button(
                        "✕",
                        line.remove_focus.clone(),
                        ButtonAction::RemoveLine(line.seq),
                        cx,
                    ))
            }));

        let body_rows = div()
            .w(px(body_width))
            .flex()
            .flex_col()
            .child(header)
            .children(
                self.lines
                    .iter()
                    .rev()
                    .enumerate()
                    .map(|(row_index, line)| {
                        let editing = self.edit_seq == Some(line.seq);
                        div()
                            .flex()
                            .h(px(ROW_HEIGHT))
                            .items_center()
                            .border_b_1()
                            .border_color(theme::border())
                            .when(editing, |this| this.bg(theme::accent_soft_2()))
                            .child(self.clickable_cell(
                                line.seq,
                                "seq",
                                EditField::Name,
                                (row_index + 1).to_string(),
                                SEQ_WIDTH,
                                false,
                                cx,
                            ))
                            .child(self.clickable_cell(
                                line.seq,
                                "barcode",
                                EditField::Barcode,
                                line.barcode.clone(),
                                BARCODE_WIDTH,
                                true,
                                cx,
                            ))
                            .child(self.clickable_cell(
                                line.seq,
                                "item",
                                EditField::Name,
                                line.item_name.clone(),
                                ITEM_WIDTH,
                                true,
                                cx,
                            ))
                            .child(self.clickable_cell(
                                line.seq,
                                "group",
                                EditField::Name,
                                line.group.clone(),
                                GROUP_WIDTH,
                                false,
                                cx,
                            ))
                            .child(self.clickable_cell(
                                line.seq,
                                "qty",
                                EditField::Qty,
                                line.qty.clone(),
                                QTY_WIDTH,
                                false,
                                cx,
                            ))
                            .child(self.clickable_cell(
                                line.seq,
                                "rate",
                                EditField::Rate,
                                line.rate.clone(),
                                RATE_WIDTH,
                                false,
                                cx,
                            ))
                            .child(self.clickable_cell(
                                line.seq,
                                "disc",
                                EditField::Discount,
                                format!(
                                    "{}{}",
                                    line.discount_value,
                                    discount_suffix(line.discount_mode)
                                ),
                                DISC_WIDTH,
                                false,
                                cx,
                            ))
                            .children(self.clickable_amount_cells(line, cx))
                            .child(self.clickable_cell(
                                line.seq,
                                "mrp",
                                EditField::Rate,
                                line.mrp.clone(),
                                MRP_WIDTH,
                                false,
                                cx,
                            ))
                    }),
            )
            .when(self.lines.is_empty(), |this| {
                this.child(
                    div()
                        .h(px(80.))
                        .w(px(700.))
                        .flex()
                        .items_center()
                        .px_4()
                        .text_color(theme::ink_muted())
                        .child("Your sale items will appear here. Enter an item above to begin."),
                )
            });

        // Mirror the purchase workspace: the page-level content scroll is the
        // ONLY vertical scroll container. The sale table grows with its rows
        // and keeps only horizontal scrolling, so one wheel event is handled by
        // one vertical ancestor.
        div()
            .flex_none()
            .min_h(px(96.))
            .min_w_0()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .rounded_md()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Sale items · {}", self.lines.len())),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::ink_muted())
                            .child("Remove stays pinned at left · click a cell to edit that line · newest first on screen"),
                    ),
            )
            .child(
                div()
                    .id("sale-workspace-table-scroll")
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .child(remove_rail)
                            .child(
                                div()
                                    .id("sale-workspace-table-body-scroll")
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_x_scroll()
                                    .child(body_rows),
                            ),
                    ),
            )
    }

    fn clickable_cell(
        &self,
        seq: u64,
        column: &'static str,
        field: EditField,
        text: impl Into<SharedString>,
        width: f32,
        ellipsis: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let text: SharedString = text.into();
        let text = if text.is_empty() {
            SharedString::from("—")
        } else {
            text
        };
        let mut cell = div()
            .id(SharedString::from(format!("sale-cell-{seq}-{column}")))
            .w(px(width))
            .px_2()
            .py_2()
            .text_size(px(10.5))
            .text_color(theme::ink_soft())
            .overflow_hidden()
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(|this| this.bg(theme::accent_soft()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.begin_edit(seq, field, window, cx)
            }))
            .child(text);
        if ellipsis {
            cell = cell.text_ellipsis();
        }
        cell
    }

    /// Derived amount cells route to the rate input so clicking them starts the
    /// row edit on the field that drives them.
    fn clickable_amount_cells(
        &self,
        line: &DraftLine,
        cx: &mut Context<Self>,
    ) -> [gpui::Stateful<Div>; 2] {
        match self.displayed_line_amounts(line, cx) {
            Ok(amounts) => [
                self.clickable_cell(
                    line.seq,
                    "unit-disc",
                    EditField::Rate,
                    pricing::currency(amounts.unit_after_discount),
                    110.,
                    false,
                    cx,
                ),
                self.clickable_cell(
                    line.seq,
                    "line-total",
                    EditField::Rate,
                    pricing::currency(amounts.total),
                    115.,
                    false,
                    cx,
                ),
            ],
            Err(_) => [
                self.clickable_cell(
                    line.seq,
                    "unit-disc",
                    EditField::Rate,
                    "Incomplete",
                    110.,
                    false,
                    cx,
                ),
                self.clickable_cell(
                    line.seq,
                    "line-total",
                    EditField::Rate,
                    "—",
                    115.,
                    false,
                    cx,
                ),
            ],
        }
    }

    fn workspace_totals(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .gap_4()
            .py_2()
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::ink_muted())
                            .child("Bill adjustments · do not alter individual item prices"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .items_end()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .w(px(146.))
                                    .child(label("Bill discount in"))
                                    .child(self.view_button(
                                        bill_discount_label(self.bill_discount_mode),
                                        None,
                                        self.bill_discount_mode_focus.clone(),
                                        ButtonAction::CycleBillDiscount,
                                        ButtonStyle::Secondary,
                                        cx,
                                    )),
                            )
                            .child(
                                compact_field("Bill discount", self.bill_discount_value.clone())
                                    .w(px(130.)),
                            )
                            .child(
                                compact_field("Freight ₹ · + / −", self.freight.clone())
                                    .w(px(140.)),
                            )
                            .child(
                                compact_field("Round-off ₹ · auto if blank", self.roundoff.clone())
                                    .w(px(170.)),
                            ),
                    ),
            )
            .child(
                div()
                    .w(px(340.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .border_l_1()
                    .border_color(theme::border())
                    .child(self.workspace_summary(cx)),
            )
    }

    fn workspace_summary(&self, cx: &mut Context<Self>) -> Div {
        let container = div().flex().flex_col().gap_1();
        if let Some(prompt) = empty_bill_prompt(self.lines.len()) {
            return container.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::ink_muted())
                    .child(prompt),
            );
        }
        match self.bill_preview(cx) {
            BillPreview::Ready(bill) => {
                let roundoff_label = if self.roundoff_is_auto(cx) {
                    "Round-off · auto"
                } else {
                    "Round-off · manual"
                };
                let mut summary = container
                    .child(summary_row(
                        "Items (GST inclusive)",
                        pricing::currency(bill.items_total),
                    ))
                    .child(summary_row(
                        "Bill discount",
                        pricing::currency(bill.bill_discount),
                    ))
                    .child(summary_row("Freight", pricing::currency(bill.freight)))
                    .child(summary_row(
                        roundoff_label,
                        pricing::currency(bill.roundoff),
                    ));
                if bill.precision_adjustment != rust_decimal::Decimal::ZERO {
                    summary = summary.child(summary_row(
                        "Sub-paise residual",
                        pricing::currency(bill.precision_adjustment),
                    ));
                }
                summary
                    .child(div().h(px(1.)).w_full().bg(theme::border()))
                    .child(summary_row_strong(
                        if self.frozen_for_current(cx).is_some() {
                            "Bill total · frozen"
                        } else {
                            "Bill total · preview"
                        },
                        pricing::currency(bill.payable),
                    ))
            }
            BillPreview::Invalid(error) => container.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::warning())
                    .child(format!("No total yet: {error}")),
            ),
        }
    }

    fn workspace_payments(&self, cx: &mut Context<Self>) -> Div {
        let completed = self.completed_revision.is_some();
        let validation = self.validate_current_payments(cx);
        let total = self.current_total(cx);
        let mut panel = panel().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .mb_1()
                .child(section_title(if completed {
                    "Recorded payments / Total paid"
                } else {
                    "Payments · prepared only"
                }))
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(theme::ink_muted())
                        .child("Full current set · no money is charged here"),
                ),
        );

        if let Some(frozen) = &self.frozen_completion {
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::panel_alt())
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::ink_soft())
                            .child("Frozen completed totals"),
                    )
                    .child(summary_row(
                        "Completed revision",
                        frozen.completed_revision.to_string(),
                    ))
                    .child(summary_row("Total", frozen.total.clone()))
                    .child(summary_row("Total paid", frozen.paid.clone()))
                    .child(summary_row("Outstanding", frozen.balance.clone()))
                    .child(summary_row(
                        "Accounting status",
                        frozen.accounting_status.clone(),
                    ))
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(theme::ink_muted())
                            .child("These frozen values are the last completed facts; current edits do not silently rewrite them."),
                    ),
            );
        } else if completed {
            panel = panel.child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::warning())
                    .child("Completed revision is recorded, but its frozen summary is not available in this build; recorded payment rows are shown without recomputing history."),
            );
        }

        panel = panel.children(self.payments.iter().map(|payment| {
            div()
                .flex()
                .flex_wrap()
                .items_end()
                .gap_2()
                .py_1()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .w(px(96.))
                        .child(label("Method"))
                        .child(self.view_button(
                            payment.method.label(),
                            Some("↻"),
                            payment.method_focus.clone(),
                            ButtonAction::CyclePaymentMethod(payment.payment_id),
                            ButtonStyle::Secondary,
                            cx,
                        )),
                )
                .child(compact_field("Amount ₹", payment.amount.clone()).w(px(124.)))
                .child(compact_field("Reference", payment.reference.clone()).w(px(230.)))
                .child(self.icon_button(
                    "✕",
                    payment.remove_focus.clone(),
                    ButtonAction::RemovePayment(payment.payment_id),
                    cx,
                ))
        }));

        panel = panel
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pt_1()
                    .child(self.view_button(
                        "Add payment source",
                        None,
                        self.add_payment_focus.clone(),
                        ButtonAction::AddPayment,
                        ButtonStyle::Secondary,
                        cx,
                    ))
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(theme::ink_muted())
                            .child("Zero-paid/credit is an empty payment set."),
                    ),
            )
            .child(match &validation {
                PaymentSetValidation::Empty => div()
                    .text_size(px(10.5))
                    .text_color(theme::ink_muted())
                    .child("No payment rows — zero paid / credit."),
                PaymentSetValidation::Invalid { message } => div()
                    .text_size(px(10.5))
                    .text_color(theme::warning())
                    .child(format!("Payment set not ready: {message}")),
                PaymentSetValidation::Valid { total: paid } => {
                    let mut summary = div().flex().flex_col().gap_1().pt_1().child(summary_row(
                        "Current payment set total",
                        pricing::currency(*paid),
                    ));
                    if let Some(bill_total) = total {
                        let outstanding = bill_total - *paid;
                        summary = summary.child(summary_row(
                            "Outstanding · preview",
                            pricing::currency(outstanding),
                        ));
                    }
                    summary
                }
            })
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(match &self.pending_complete {
                        Some(pending) => format!(
                            "Completion retry command {} is saved locally. Identical retries cannot duplicate stock or payments.",
                            &pending.command_id.to_string()[..8]
                        ),
                        None => "Completion saves stock deduction and payments locally; no money has been charged.".to_string(),
                    }),
            );
        panel
    }

    fn workspace_actions(&self, cx: &mut Context<Self>) -> Div {
        let text = if let Some(error) = &self.autosave_error {
            format!("Not saved: {error}")
        } else {
            self.autosave_note.clone()
        };
        div()
            .h(px(52.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(if self.autosave_error.is_some() {
                                theme::danger()
                            } else {
                                theme::accent()
                            })
                            .child(text),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(theme::ink_muted())
                            .truncate()
                            .child(self.status.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.view_button(
                        "New sale",
                        None,
                        self.new_bill_focus.clone(),
                        ButtonAction::NewBill,
                        ButtonStyle::Secondary,
                        cx,
                    ))
                    .child(self.view_button(
                        if self.completed_revision.is_some() {
                            "Complete changes"
                        } else {
                            "Complete sale"
                        },
                        Some("Deduct stock + record payments"),
                        self.final_save_focus.clone(),
                        ButtonAction::FinalSave,
                        if self.local_store.is_some()
                            && self.autosave_enabled
                            && self.draft_store.is_some()
                            && self.save_conflict.is_none()
                        {
                            ButtonStyle::Primary
                        } else {
                            ButtonStyle::Disabled
                        },
                        cx,
                    )),
            )
    }

    pub(super) fn render_toast(&self) -> Option<Div> {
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
                        "applied {applied_from}–{applied_to} · {} shown of {} (max {BILL_SEARCH_POOL_LIMIT})",
                        self.search_results.len(),
                        self.search_pool.len()
                    )),
            );

        let body = if let Some(error) = self.search_error.as_ref() {
            div()
                .px_1()
                .py_2()
                .text_size(px(10.))
                .text_color(theme::warning())
                .child(format!("Saved-sale search unavailable: {error}"))
        } else if self.search_results.is_empty() {
            div()
                .px_1()
                .py_2()
                .text_size(px(10.))
                .text_color(theme::ink_muted())
                .child("No saved sale matches this fragment in the selected date range.")
        } else {
            let list = div()
                .id("sale-search-popup-list")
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
        result: &SaleSearchResult,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let document_id = result.document_id;
        let for_click = result.clone();
        let label = sale_result_label(result);
        let payment = payment_mode_label(
            PaymentMode::from_key(&result.payment_mode).unwrap_or(PaymentMode::Cash),
        );
        let (payment_fg, payment_bg) = if result.payment_mode.eq_ignore_ascii_case("credit") {
            (theme::warning(), theme::warning_soft())
        } else {
            (theme::accent(), theme::accent_soft())
        };
        let status = result.status.clone();
        let mut row = div()
            .id(SharedString::from(format!("sale-open-draft-{document_id}")))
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
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(theme::ink_soft())
                    .child(
                        result
                            .customer_name
                            .clone()
                            .filter(|name| !name.trim().is_empty())
                            .unwrap_or_else(|| "Walk-in".to_string()),
                    ),
            )
            .child(
                div()
                    .max_w(px(180.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::ink())
                    .truncate()
                    .child(label),
            )
            .child(chip(status, theme::ink_muted(), theme::panel()));
        if let Some(focus) = self.result_focuses.get(index).cloned() {
            row = row
                .track_focus(&focus)
                .tab_stop(true)
                .focus(|this| this.border_1().border_color(theme::accent()));
        }
        row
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
                "Up / Down",
                "Move the highlight in an open customer/item suggestion list.",
            ))
            .child(help_line(
                "Ctrl+Enter",
                "Add the current item, or Update row while a row is being edited.",
            ))
            .child(help_line(
                "Ctrl+F",
                "Focus the saved-sale search. It shows up to 100 matches; From/To plus Apply changes the range.",
            ))
            .child(help_line(
                "Escape",
                "Close suggestions/a panel, cancel a confirmation, or clear a validation message. Never deletes entered data.",
            ))
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::ink_muted())
                    .child("Sale rates are GST-inclusive; there is no GST input on a sale. Round-off rounds only the bill total to a whole rupee unless you type a signed manual value. Selling below zero stock requires an explicit \"Sell anyway\" confirmation."),
            )
            .child(
                div()
                    .mt_1()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(self.build_note.clone()),
            )
    }

    pub(super) fn view_button(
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

fn sale_result_label(result: &SaleSearchResult) -> String {
    if result.sale_number.trim().is_empty() {
        "(no number)".to_string()
    } else {
        result.sale_number.clone()
    }
}

fn panel() -> Div {
    div()
        .flex()
        .flex_col()
        .p_3()
        .rounded_md()
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border())
}

fn input_dropdown(content: Div, id: &'static str) -> gpui::Deferred {
    gpui::deferred(
        div()
            .absolute()
            .top_full()
            .left_0()
            .w_full()
            .mt_1()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .rounded_md()
            .shadow_lg()
            .occlude()
            .child(
                div()
                    .id(id)
                    .w_full()
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .child(content),
            ),
    )
    .with_priority(100)
}

fn search_popup(content: Div) -> gpui::Deferred {
    gpui::deferred(
        div()
            .absolute()
            .top_full()
            .right_0()
            .w(px(620.))
            .mt_1()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .rounded_md()
            .shadow_lg()
            .occlude()
            .child(content),
    )
    .with_priority(100)
}

fn label(text: &'static str) -> Div {
    div()
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::ink_soft())
        .child(text)
}

fn compact_field(text: &'static str, input: Entity<TextInput>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(label(text))
        .child(input)
}

fn scrollable_table_body_width(total_width: f32, remove_width: f32) -> f32 {
    (total_width - remove_width).max(0.)
}

fn empty_bill_prompt(line_count: usize) -> Option<&'static str> {
    (line_count == 0).then_some("Add at least one item to calculate the sale total.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_remove_column_is_excluded_from_the_scroll_body() {
        assert_eq!(scrollable_table_body_width(1000., 38.), 962.);
        assert_eq!(scrollable_table_body_width(20., 38.), 0.);
    }

    #[test]
    fn empty_bill_prompt_only_appears_without_items() {
        assert_eq!(
            empty_bill_prompt(0),
            Some("Add at least one item to calculate the sale total.")
        );
        assert_eq!(empty_bill_prompt(1), None);
    }
}
