//! Compact desktop workspace: document context, line editor, then the bill.
//!
//! The line editor is a single shared editor. Clicking any cell of an added row
//! loads that row into it for an explicit Update/Cancel; the saved row is not
//! replaced until the update is durably staged. Derived-amount columns route to
//! the rate input and mode columns route to their toggle, never to fake free
//! text. The remove action is a fixed rail outside the horizontally scrolling
//! table body, so it stays reachable at every horizontal scroll position.

use super::*;
use jainam_inventory::supplier_validation::{GstinProgress, gstin_progress, phone_feedback};

impl PurchaseEntryView {
    pub(super) fn render_workspace(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        div()
            .size_full()
            .flex()
            .flex_row()
            .min_h_0()
            .children(self.render_sidebar(cx))
            .child(
                div()
                    .id("workspace-main")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.workspace_navigation(cx))
                    .children(self.render_local_db_banner(cx))
                    .child(self.render_page_content(window, cx)),
            )
    }

    /// The main content area shows exactly one page. Purchases keeps the
    /// scrolling workspace; Sync and Server are separate pages so their forms
    /// never push the bill editor down.
    fn render_page_content(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        match self.nav_page {
            NavPage::Purchases => self.render_purchases_page(window, cx),
            NavPage::Sync => self.render_sync_page(cx),
            NavPage::Server => self.render_server_page(cx),
        }
    }

    fn render_purchases_page(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("workspace-content-scroll")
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
                    .children(self.render_completion_confirm(cx))
                    .children(self.render_history())
                    .children(
                        self.pending_reopen
                            .as_ref()
                            .map(|_| self.render_reopen_confirm(cx)),
                    )
                    .children(self.show_help.then(|| self.render_help_panel()))
                    .child(self.workspace_supplier(window, cx))
                    .children(self.pending_duplicate_supplier.is_some().then(|| {
                        self.render_duplicate_supplier_warning(cx)
                    }).flatten())
                    .child(self.workspace_editor(window, cx))
                    .child(self.workspace_table(cx))
                    .child(self.workspace_totals(cx))
                    .child(self.workspace_payments(cx)),
            )
            .child(self.workspace_actions(cx))
    }

    fn render_sync_page(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .children(self.render_sync_panel(cx))
    }

    fn render_server_page(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .children(self.render_server_panel(cx))
    }

    /// Left navigation rail. It slides in when the cursor reaches the window's
    /// left edge (see `on_mouse_move`) or stays pinned open via the ☰ button.
    /// It lists the pages so sync and server controls live off the workspace.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<Div>> {
        if !self.sidebar_open {
            return None;
        }
        let server_running = self.server_panel.is_running();
        div()
            .id("sidebar")
            .w(px(232.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_3()
            .bg(theme::sidebar())
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::ink_muted())
                    .child("PAGES"),
            )
            .child(self.sidebar_item(
                "Purchases",
                "Enter and search bills",
                self.purchases_nav_focus.clone(),
                ButtonAction::NavPurchases,
                self.nav_page == NavPage::Purchases,
                cx,
            ))
            .child(self.sidebar_item(
                "Sync",
                "Connect to a sync server",
                self.sync_toggle_focus.clone(),
                ButtonAction::ToggleSync,
                self.nav_page == NavPage::Sync,
                cx,
            ))
            .child(self.sidebar_item(
                "Server",
                if server_running {
                    "Running on this device"
                } else {
                    "Host a sync server"
                },
                self.server_toggle_focus.clone(),
                ButtonAction::ToggleServer,
                self.nav_page == NavPage::Server,
                cx,
            ))
            .into()
    }

    /// Full-width sidebar row: label plus a one-line subtitle. Clicking routes
    /// through the same ButtonAction dispatch as every other button.
    fn sidebar_item(
        &self,
        label: &'static str,
        subtitle: &str,
        focus: FocusHandle,
        action: ButtonAction,
        active: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id(button_element_id(action))
            .w_full()
            .flex()
            .flex_col()
            .gap_0p5()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(if active {
                theme::accent()
            } else {
                theme::border()
            })
            .bg(if active {
                theme::accent_soft()
            } else {
                theme::panel()
            })
            .text_color(if active {
                theme::accent()
            } else {
                theme::ink_soft()
            })
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .track_focus(&focus)
            .tab_stop(true)
            .focus(|this| this.border_2().border_color(theme::warning()))
            .cursor_pointer()
            .hover(|this| this.bg(theme::accent_soft()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.handle_button(action, window, cx);
            }))
            .child(label)
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(if active {
                        theme::accent()
                    } else {
                        theme::ink_muted()
                    })
                    .child(subtitle.to_string()),
            )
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
                            .child("Purchases"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(self.view_button(
                        "☰",
                        if self.sidebar_pinned {
                            Some("pinned")
                        } else {
                            None
                        },
                        self.sidebar_toggle_focus.clone(),
                        ButtonAction::ToggleSidebar,
                        if self.sidebar_pinned {
                            ButtonStyle::Active
                        } else {
                            ButtonStyle::Secondary
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_end()
                            .gap_1()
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
                            .child(
                                div()
                                    .max_w(px(360.))
                                    .truncate()
                                    .text_size(px(9.5))
                                    .text_color(theme::ink_muted())
                                    .child(self.sync_nav_subtitle()),
                            ),
                    )
                    .child(self.view_button(
                        "History",
                        None,
                        self.history_focus.clone(),
                        ButtonAction::ToggleHistory,
                        ButtonStyle::Secondary,
                        cx,
                    ))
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

    /// Prominent, always-visible explanation when the local inventory database
    /// could not be opened. `build_note` comes from main.rs and carries the exact
    /// database error/path; it is shown verbatim rather than hidden in help.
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

    /// Explicit confirmation before replacing an unsaved working draft with a
    /// brand-new local bill. Nothing is discarded until Start new bill.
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
                                .child("Start a new bill?"),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(theme::ink_soft())
                                .child("This replaces the current working values and raw session snapshot. Save bill draft first if you want a typed saved copy. No saved draft document is overwritten."),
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
                            "Start new bill",
                            None,
                            self.new_bill_confirm_focus.clone(),
                            ButtonAction::ConfirmNewBill,
                            ButtonStyle::Primary,
                            cx,
                        )),
                ),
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
                            .child("Purchase entry"),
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
                            // Clicking the search field re-opens the popup for
                            // the cached results after a dismissal, and marks
                            // the click as "inside the search" so the global
                            // outside-click dismissal does not immediately
                            // re-close it.
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                    this.search_popup_clicked = true;
                                    this.reopen_search_popup(cx);
                                }),
                            )
                            .child(self.search.clone())
                            .children(self.search_popup_visible(window, cx)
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

    /// `true` while the saved-bill search popup should be visible: the search
    /// field, a range filter, a popup button, or any result row has focus.
    /// Shared by the popup renderer, the Escape handler, and the outside-click
    /// dismissal so all three agree on when the popup is open.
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

    fn workspace_supplier(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let supplier_name_ready =
            catalog_supplier_name(&self.supplier.supplier_name.read(cx).content().to_string())
                .is_some();
        let catalog_available = self.local_store.is_some();
        let can_save_supplier = supplier_name_ready && catalog_available;
        let gstin_text = self.supplier.gstin.read(cx).content().to_string();
        let (gstin_note, gstin_color) = match gstin_progress(&gstin_text) {
            GstinProgress::Empty => (
                "Optional · example 27ABCDE1234F1Z5".to_string(),
                theme::ink_muted(),
            ),
            GstinProgress::Incomplete { length } => {
                (format!("{length}/15 characters"), theme::ink_muted())
            }
            GstinProgress::Invalid => (
                "Invalid pattern: 2 digits, 5 letters, 4 digits, letter, entity, Z, check digit"
                    .to_string(),
                theme::danger(),
            ),
            GstinProgress::Valid => ("Valid GSTIN format".to_string(), theme::accent()),
        };
        panel()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_end()
                    .child(
                        compact_field("Supplier / party", self.supplier.supplier_name.clone())
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .children(self.supplier.supplier_name.read(cx).handle().is_focused(window)
                                .then(||self.render_party_suggestions(cx)).flatten().map(|list|input_dropdown(list,"supplier-popup"))),
                    )
                    .child(
                        compact_field(
                            "Supplier invoice number",
                            self.supplier.invoice_number.clone(),
                        )
                        .w(px(205.))
                        .relative()
                        .children(self.supplier.invoice_number.read(cx).handle().is_focused(window)
                            .then(||self.render_invoice_suggestions(cx)).flatten().map(|list|input_dropdown(list,"invoice-popup"))),
                    )
                    .child(compact_field("Bill date", self.supplier.bill_date.clone()).w(px(142.)))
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
                        if self.show_supplier_details {
                            "Hide contact"
                        } else {
                            "Contact details"
                        },
                        None,
                        self.supplier_details_focus.clone(),
                        ButtonAction::ToggleSupplierDetails,
                        ButtonStyle::Secondary,
                        cx,
                    )),
            )
            .children(self.show_supplier_details.then(|| {
                // Live phone feedback mirrors the GSTIN note: blank stays
                // quiet (optional), typed digits get progress or an error so
                // the rule is visible before Save/Complete.
                let phone_text = self.supplier.contact.read(cx).content().to_string();
                let (phone_note, phone_color) = match phone_feedback(&phone_text) {
                    Ok(()) => ("Valid 10-digit mobile", theme::accent()),
                    Err(message) => (message, theme::danger()),
                };
                let show_phone_note = !phone_text.trim().is_empty();
                div()
                    .flex()
                    .gap_3()
                    .pt_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w(px(160.))
                            .child(label("Phone · optional"))
                            .child(self.supplier.contact.clone())
                            .children(show_phone_note.then(|| {
                                div()
                                    .text_size(px(9.0))
                                    .text_color(phone_color)
                                    .child(phone_note)
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w(px(230.))
                            .child(label("GSTIN · optional"))
                            .child(self.supplier.gstin.clone())
                            .child(
                                div()
                                    .text_size(px(9.0))
                                    .text_color(gstin_color)
                                    .child(gstin_note),
                            ),
                    )
                    .child(
                        compact_field("Email · optional", self.supplier.email.clone()).w(px(240.)),
                    )
                    .child(
                        compact_field("Address · optional", self.supplier.address.clone())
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
                            "Save supplier now · optional"
                        } else {
                            "Save supplier unavailable"
                        },
                        Some(if !catalog_available {
                            "Inventory DB missing"
                        } else if supplier_name_ready {
                            "Or save automatically on Complete bill"
                        } else {
                            "Enter supplier name"
                        }),
                        self.supplier_create_focus.clone(),
                        ButtonAction::CreateSupplier,
                        if can_save_supplier {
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
                                "New suppliers are saved automatically on Complete bill. Select a suggestion to reuse an existing supplier."
                            } else {
                                "Supplier catalog unavailable: the inventory database is not open in this session."
                            }),
                    ),
            )
    }

    /// Supplier autocomplete dropdown. Selecting a suggestion records the
    /// party id atomically; free typing clears a stale link.
    fn render_party_suggestions(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.party_matches.is_empty() && self.party_error.is_none() {
            return None;
        }
        let mut list = div().flex().flex_col().gap_1().p_1();
        if let Some(error) = &self.party_error {
            list = list.child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::warning())
                    .child(format!("Supplier search failed: {error}")),
            );
        }
        list = list.children(
            self.party_matches
                .iter()
                .take(SUGGESTION_LIMIT)
                .enumerate()
                .map(|(index, party)| {
                    let highlighted = index == self.party_highlight;
                    div()
                        .id(SharedString::from(format!("party-suggestion-{index}")))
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
                            this.select_party(index, window, cx)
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

    fn workspace_editor(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let editing = self.edit_seq;
        let editor_dirty = editing.is_some() || edit::editor_has_content(&self.build_snapshot(cx));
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
                    .child(compact_field("Barcode / ISBN", self.line_form.barcode.clone())
                        .w(px(172.))
                        .relative()
                        .children(self.line_form.barcode.read(cx).handle().is_focused(window)
                            .then(||self.render_item_suggestions(cx)).flatten().map(|list|input_dropdown(list,"barcode-popup"))))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w(px(128.))
                            .child(label("Group"))
                            .child(self.view_button(
                                self.item_group.label(),
                                Some("↻"),
                                self.group_focus.clone(),
                                ButtonAction::CycleGroup,
                                ButtonStyle::Secondary,
                                cx,
                            )),
                    )
                    .children(
                        (self.item_group == ItemGroup::Custom)
                            .then(|| compact_field("Group name", self.line_form.custom_group.clone()).w(px(130.))),
                    )
                    .child(compact_field("Item name", self.line_form.item_name.clone()).relative().w(px(240.))
                        .children(self.line_form.item_name.read(cx).handle().is_focused(window)
                            .then(||self.render_item_suggestions(cx)).flatten().map(|list|input_dropdown(list,"item-popup"))))
                    .child(compact_field("HSN · optional", self.line_form.hsn.clone()).w(px(104.)))
                    .child(compact_field("Quantity", self.line_form.qty.clone()).w(px(72.)))
                    .child(compact_field("Stickers", self.line_form.stickers.clone()).w(px(74.))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap_2()
                    .mt_2()
                    .child(compact_field("Purchase Rate ₹", self.line_form.rate.clone()).w(px(116.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w(px(188.))
                            .child(label("Item discount"))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(self.view_button(
                                        self.item_discount_mode.label(),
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
                            .w(px(132.))
                            .child(label("GST type"))
                            .child(self.view_button(
                                self.tax_mode.label(),
                                None,
                                self.tax_mode_focus.clone(),
                                ButtonAction::CycleTax,
                                ButtonStyle::Secondary,
                                cx,
                            )),
                    )
                    .children(match self.tax_mode {
                        TaxMode::SgstCgst => vec![
                            compact_field("SGST %", self.line_form.sgst.clone()).w(px(68.)),
                            compact_field("CGST %", self.line_form.cgst.clone()).w(px(68.)),
                        ],
                        TaxMode::Igst => {
                            vec![compact_field("IGST %", self.line_form.igst.clone()).w(px(144.))]
                        }
                    })
                    .child(compact_field("MRP ₹", self.line_form.mrp.clone()).w(px(100.)))
                    .child(
                        compact_field("Selling price ₹", self.line_form.selling_price.clone())
                            .w(px(112.)),
                    )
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
                            .children(
                                (editing.is_none() && editor_dirty).then(|| {
                                    self.view_button(
                                        "Clear entry",
                                        None,
                                        self.clear_entry_focus.clone(),
                                        ButtonAction::ClearEntry,
                                        ButtonStyle::Secondary,
                                        cx,
                                    )
                                }),
                            ),
                    ),
            )
            .children(self.render_duplicate_warning(cx))
            .child(self.workspace_preview(cx))
    }

    /// Add/Update is paused when the raw session draft is not durable or a save
    /// conflict is unresolved. The message is prominent and actionable.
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

    /// Pre-create duplicate-supplier confirmation. "Save supplier now" pauses
    /// here when an existing catalog party already carries the same name and
    /// the same contact details; storage is not called until the user
    /// explicitly chooses Save duplicate.
    fn render_duplicate_supplier_warning(&self, cx: &mut Context<Self>) -> Option<Div> {
        let existing_name = self.pending_duplicate_supplier.as_ref()?;
        let panel = div()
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
                    .child("Duplicate supplier with the same details"),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::ink_soft())
                    .child(format!(
                        "Supplier \"{existing_name}\" already exists in the catalog with the same contact details. Saving again creates a separate, unmerged record. Nothing was saved yet."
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
                        self.supplier_duplicate_confirm_focus.clone(),
                        ButtonAction::ConfirmDuplicateSupplier,
                        ButtonStyle::Secondary,
                        cx,
                    ))
                    .child(self.view_button(
                        "Don't save",
                        None,
                        self.supplier_duplicate_cancel_focus.clone(),
                        ButtonAction::CancelDuplicateSupplier,
                        ButtonStyle::Secondary,
                        cx,
                    )),
            );
        Some(panel)
    }

    /// Pre-create duplicate-name confirmation. Add is paused here and storage
    /// is not called until the user explicitly chooses Continue Add.
    fn render_duplicate_warning(&self, cx: &mut Context<Self>) -> Option<Div> {
        let prompt = self.pending_duplicate_add.as_ref()?;
        let commit_available = self.commit_block_reason().is_none();
        let mut panel = div()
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
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::warning())
                    .child("Possible existing item with this name"),
            );
        if let Some(error) = prompt.search_error.as_ref() {
            panel = panel.child(div().text_size(px(10.)).text_color(theme::warning()).child(
                format!("Could not verify the catalog ({error}). Nothing has been created yet."),
            ));
        }
        if prompt.matches.is_empty() && prompt.search_error.is_none() {
            panel = panel.child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::ink_soft())
                    .child("A matching name was reported. Nothing has been created yet."),
            );
        }
        panel = panel.children(prompt.matches.iter().take(4).map(|matched| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .text_size(px(10.))
                .text_color(theme::ink_soft())
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(matched.name.clone()),
                )
                .child(chip(
                    if matched.barcode.trim().is_empty() {
                        "no barcode".to_string()
                    } else {
                        format!("barcode {}", matched.barcode)
                    },
                    theme::ink_muted(),
                    theme::panel(),
                ))
                .child(chip(
                    if matched.group.trim().is_empty() {
                        "no group".to_string()
                    } else {
                        matched.group.clone()
                    },
                    theme::ink_muted(),
                    theme::panel(),
                ))
        }));
        panel = panel
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::ink_soft())
                    .child("Continue Add creates a separate item master; Cancel creates nothing. Entered values are kept either way."),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(self.view_button(
                        "Continue Add",
                        Some(if commit_available {
                            "Creates a separate item"
                        } else {
                            "Local draft save paused"
                        }),
                        self.duplicate_confirm_focus.clone(),
                        ButtonAction::ConfirmDuplicateAdd,
                        if commit_available {
                            ButtonStyle::Primary
                        } else {
                            ButtonStyle::Disabled
                        },
                        cx,
                    ))
                    .child(self.view_button(
                        "Cancel",
                        None,
                        self.duplicate_cancel_focus.clone(),
                        ButtonAction::CancelDuplicateAdd,
                        ButtonStyle::Secondary,
                        cx,
                    )),
            );
        Some(panel)
    }

    /// Saved-bill dropdown for the invoice-number field. Rows show the
    /// invoice, party, bill date and payment mode; clicking one prefills the
    /// supplier identity and invoice number from that bill.
    fn render_invoice_suggestions(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.invoice_matches.is_empty() && self.invoice_error.is_none() {
            return None;
        }
        let mut list = div().flex().flex_col().gap_1().p_1();
        if let Some(error) = &self.invoice_error {
            list = list.child(
                div()
                    .text_size(px(10.))
                    .text_color(theme::warning())
                    .child(format!("Invoice search failed: {error}")),
            );
        }
        list = list.children(
            self.invoice_matches
                .iter()
                .take(SUGGESTION_LIMIT)
                .enumerate()
                .map(|(index, bill)| {
                    let highlighted = index == self.invoice_highlight;
                    let payment = payment_mode_label(&bill.payment_mode);
                    div()
                        .id(SharedString::from(format!(
                            "invoice-suggestion-{}",
                            bill.document_id
                        )))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .when(highlighted, |this| this.bg(theme::accent_soft()))
                        .hover(|this| this.bg(theme::accent_soft()))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.select_invoice(index, cx)
                        }))
                        .child(chip(
                            payment,
                            theme::ink_muted(),
                            theme::panel_alt(),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(10.5))
                                .text_color(theme::ink_soft())
                                .child(bill.supplier_name.clone().unwrap_or_else(|| {
                                    "(no party)".to_string()
                                })),
                        )
                        .child(
                            div()
                                .max_w(px(160.))
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::ink())
                                .truncate()
                                .child(bill.supplier_invoice_number.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(9.5))
                                .text_color(theme::ink_muted())
                                .child(date::display_for_raw(&bill.bill_date)),
                        )
                }),
        );
        Some(list)
    }

    /// Item autocomplete dropdown. Catalog suggestions carry an item id; rows
    /// already added this session are offered without any catalog id.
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
                        .id(SharedString::from(format!("item-suggestion-{index}")))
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
                                        .truncate()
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
                            if item.from_session {
                                "this bill"
                            } else {
                                "catalog"
                            },
                            theme::ink_muted(),
                            theme::panel(),
                        ))
                }),
        );
        Some(list)
    }

    /// Live, read-only item amounts before Add. The three outputs stay visibly
    /// separate: the after-discount unit, the after-GST unit, and the extended
    /// line total. Missing/invalid input is named instead of shown as a number.
    fn workspace_preview(&self, cx: &mut Context<Self>) -> Div {
        let row = div().flex().items_center().gap_4().mt_2();
        let row = match self.form_preview(cx) {
            PreviewAmounts::Incomplete => row.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::ink_muted())
                    .child("Enter Purchase Rate and quantity to preview unit cost and line total."),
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
        const ITEM_WIDTH: f32 = 240.;
        const GROUP_WIDTH: f32 = 100.;
        const QTY_WIDTH: f32 = 60.;
        const RATE_WIDTH: f32 = 95.;
        const DISC_WIDTH: f32 = 80.;
        const GST_WIDTH: f32 = 140.;
        const UNIT_DISC_WIDTH: f32 = 110.;
        const UNIT_GST_WIDTH: f32 = 110.;
        const TOTAL_WIDTH: f32 = 115.;
        const MRP_WIDTH: f32 = 95.;
        const SELLING_WIDTH: f32 = 95.;
        const HSN_WIDTH: f32 = 80.;
        const LABELS_WIDTH: f32 = 65.;
        const ROW_HEIGHT: f32 = 31.;

        let width: f32 = REMOVE_WIDTH
            + SEQ_WIDTH
            + BARCODE_WIDTH
            + ITEM_WIDTH
            + GROUP_WIDTH
            + QTY_WIDTH
            + RATE_WIDTH
            + DISC_WIDTH
            + GST_WIDTH
            + UNIT_DISC_WIDTH
            + UNIT_GST_WIDTH
            + TOTAL_WIDTH
            + MRP_WIDTH
            + SELLING_WIDTH
            + HSN_WIDTH
            + LABELS_WIDTH;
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
            .child(table_cell("Rate ₹", RATE_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("Disc.", DISC_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("GST", GST_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(
                table_cell("Unit after disc.", UNIT_DISC_WIDTH, false)
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                table_cell("Unit incl. GST", UNIT_GST_WIDTH, false)
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(table_cell("Line total ₹", TOTAL_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("MRP ₹", MRP_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("Selling ₹", SELLING_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("HSN", HSN_WIDTH, false).font_weight(FontWeight::SEMIBOLD))
            .child(table_cell("Labels", LABELS_WIDTH, false).font_weight(FontWeight::SEMIBOLD));

        // The remove column lives outside the horizontally scrolling body so it
        // stays reachable when the wide table is scrolled to the right.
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
            .children(self.lines.iter().rev().map(|line| {
                let tax = match line.tax_mode {
                    TaxMode::SgstCgst => {
                        format!("{}% + {}%", line.sgst, line.cgst)
                    }
                    TaxMode::Igst => format!("{}% IGST", line.igst),
                };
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
                        line.seq.to_string(),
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
                        EditField::Group,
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
                        format!("{}{}", line.discount_value, line.discount_mode.suffix()),
                        DISC_WIDTH,
                        false,
                        cx,
                    ))
                    .child(self.clickable_cell(
                        line.seq,
                        "tax",
                        EditField::Tax,
                        tax,
                        GST_WIDTH,
                        false,
                        cx,
                    ))
                    .children(self.clickable_amount_cells(line, cx))
                    .child(self.clickable_cell(
                        line.seq,
                        "mrp",
                        EditField::Mrp,
                        line.mrp.clone(),
                        MRP_WIDTH,
                        false,
                        cx,
                    ))
                    .child(self.clickable_cell(
                        line.seq,
                        "selling",
                        EditField::Selling,
                        line.selling_price.clone(),
                        SELLING_WIDTH,
                        false,
                        cx,
                    ))
                    .child(self.clickable_cell(
                        line.seq,
                        "hsn",
                        EditField::Hsn,
                        line.hsn.clone(),
                        HSN_WIDTH,
                        false,
                        cx,
                    ))
                    .child(self.clickable_cell(
                        line.seq,
                        "labels",
                        EditField::Stickers,
                        line.stickers.clone(),
                        LABELS_WIDTH,
                        false,
                        cx,
                    ))
            }))
            .when(self.lines.is_empty(), |this| {
                this.child(
                    div()
                        .h(px(80.))
                        .w(px(700.))
                        .flex()
                        .items_center()
                        .px_4()
                        .text_color(theme::ink_muted())
                        .child("Your bill items will appear here. Enter an item above to begin."),
                )
            });

        div()
            .flex_1()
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
                            .child(format!("Bill items · {}", self.lines.len())),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::ink_muted())
                            .child("Remove stays pinned at left · click a cell to edit that line · newest first on screen, original order for future printing"),
                    ),
            )
            .child(
                div()
                    .id("workspace-table-scroll")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .child(remove_rail)
                            .child(
                                div()
                                    .id("workspace-table-body-scroll")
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
            .id(SharedString::from(format!("cell-{seq}-{column}")))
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

    /// Derived amount cells are clickable too; they route to the rate input so
    /// clicking them starts editing the row with the field that drives them.
    fn clickable_amount_cells(
        &self,
        line: &DraftLine,
        cx: &mut Context<Self>,
    ) -> [gpui::Stateful<Div>; 3] {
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
                    "unit-gst",
                    EditField::Rate,
                    pricing::currency(amounts.unit_including_gst),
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
                self.clickable_cell(line.seq, "unit-gst", EditField::Rate, "—", 110., false, cx),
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
                            .child("Bill adjustments · do not alter individual item rates"),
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
                                        bill_discount_mode_label(self.bill_discount_mode),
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

    /// Bill totals from every saved line and the current adjustments. Shows the
    /// item after-discount base and GST separately from the bill adjustments and
    /// payable. Never replaces a blocked total with an invented number.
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
                let base = bill.items_total - bill.item_gst;
                let roundoff_label = if self.roundoff_is_auto(cx) {
                    "Round-off · auto"
                } else {
                    "Round-off · manual"
                };
                let mut summary = container
                    .child(summary_row("Items after discount", pricing::currency(base)))
                    .child(summary_row(
                        "Input GST (recoverable)",
                        pricing::currency(bill.item_gst),
                    ))
                    .child(summary_row(
                        "Items incl. GST",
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
                // A manual round-off can leave a sub-paise residual. Show it so
                // the displayed adjustment, residual, and payable reconcile
                // instead of appearing off by a paisa.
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
                            "Bill payable · frozen"
                        } else {
                            "Bill payable · preview"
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

    /// Payment facts saved on explicit completion; no bank transaction is sent.
    fn workspace_payments(&self, cx: &mut Context<Self>) -> Div {
        let completed = self.completed_revision.is_some();
        let validation = self.validate_current_payments(cx);
        let payable = self.current_payable(cx);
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
            panel = panel
                .child(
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
                        .child(summary_row("Payable", frozen.payable.clone()))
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
                PaymentSetValidation::Valid { total } => {
                    let mut summary = div().flex().flex_col().gap_1().pt_1().child(summary_row(
                        "Current payment set total",
                        pricing::currency(*total),
                    ));
                    if let Some(payable) = payable {
                        let outstanding = payable - *total;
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
                        None => "Completion stays disabled until the backend completion API is wired. No money has been charged.".to_string(),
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
                        "New bill",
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
                            "Complete bill"
                        },
                        Some("Local stock + supplier facts"),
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
}

/// Bill-level discount labels are deliberately different from the item
/// discount label (`Rupees / unit`): a rupee bill discount is a flat amount off
/// the whole bill, never a per-unit amount.
fn bill_discount_mode_label(mode: DiscountMode) -> &'static str {
    match mode {
        DiscountMode::Percent => "Percent of items",
        DiscountMode::Rupees => "Flat ₹ off bill",
    }
}

/// Width of the horizontally scrolling body after the pinned remove column is
/// excluded. Kept pure so the pinned-column contract can be unit tested.
fn scrollable_table_body_width(total_width: f32, remove_width: f32) -> f32 {
    (total_width - remove_width).max(0.)
}

/// An empty bill has no payable preview; do not show a false ₹0.00 total.
fn empty_bill_prompt(line_count: usize) -> Option<&'static str> {
    (line_count == 0).then_some("Add at least one item to calculate payable.")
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

/// The containing field is relative; this popup inherits exactly that field's
/// width and is painted above later rows without changing the form's layout.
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

/// Saved-bill search popup. It is wider than the search field so the date range
/// controls and one-line bill rows stay readable; the inner list owns scrolling
/// and pagination, so this frame deliberately adds none.
fn search_popup(content: Div) -> gpui::Deferred {
    gpui::deferred(
        div()
            .absolute()
            .top_full()
            .right_0()
            .w(px(600.))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bill_discount_labels_describe_the_whole_bill_not_a_unit() {
        assert_eq!(
            bill_discount_mode_label(DiscountMode::Percent),
            "Percent of items"
        );
        assert_eq!(
            bill_discount_mode_label(DiscountMode::Rupees),
            "Flat ₹ off bill"
        );
        assert_eq!(DiscountMode::Rupees.label(), "Rupees / unit");
        assert!(!bill_discount_mode_label(DiscountMode::Rupees).contains("unit"));
    }

    #[test]
    fn pinned_remove_column_is_excluded_from_the_scroll_body() {
        assert_eq!(scrollable_table_body_width(1000., 38.), 962.);
        assert_eq!(scrollable_table_body_width(20., 38.), 0.);
    }

    #[test]
    fn empty_bill_prompt_only_appears_without_items() {
        assert_eq!(
            empty_bill_prompt(0),
            Some("Add at least one item to calculate payable.")
        );
        assert_eq!(empty_bill_prompt(1), None);
        assert_eq!(empty_bill_prompt(5), None);
    }
}
