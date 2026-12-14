//! Compact native layout; editable fields are existing TextInput entities and
//! frozen/unknown values are ordinary read-only text, never imitation inputs.

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, SharedString, Stateful, div, prelude::*, px,
};

use super::super::{text_input::TextInput, theme};
use super::draft::{DRAFT_ONLY_NOTICE, DraftKind};
use super::{DraftAction, ReturnEntryView};

impl ReturnEntryView {
    pub(super) fn render_page(&mut self, cx: &mut Context<Self>) -> Div {
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::app_bg())
            .text_color(theme::ink())
            .text_size(px(12.))
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_focus_prev))
            .on_action(cx.listener(Self::on_next_field))
            .on_action(cx.listener(Self::on_add_item))
            .on_action(cx.listener(Self::on_focus_search))
            .on_action(cx.listener(Self::on_dismiss))
            .child(
                div()
                    .flex_none()
                    .px_4()
                    .py_2()
                    .bg(theme::panel())
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .child(self.raw.kind.title()),
                    )
                    .child(
                        div()
                            .mt_1()
                            .bg(theme::warning_soft())
                            .rounded_md()
                            .px_2()
                            .py_1()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::warning())
                            .child(DRAFT_ONLY_NOTICE),
                    ),
            );
        if let Some(error) = self.journal.paused.clone() {
            root = root.child(warning(format!("AUTOSAVE PAUSED · {error}"), true));
        }
        if let Some(pending) = &self.pending {
            let explanation = pending.change.explanation();
            let keep = self.button(
                "keep-draft",
                "Keep draft",
                DraftAction::KeepDraft,
                false,
                cx,
            );
            let confirm = self.button(
                "confirm-change",
                "Confirm replacement",
                DraftAction::ConfirmChange,
                false,
                cx,
            );
            root = root.child(
                div()
                    .flex_none()
                    .px_4()
                    .py_2()
                    .bg(theme::warning_soft())
                    .border_b_1()
                    .border_color(theme::border())
                    .child(note(explanation))
                    .child(row().mt_2().child(keep).child(confirm)),
            );
        }
        let mut body = div()
            .id("raw-return-workspace")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_3();
        if self.raw.kind != DraftKind::CustomerCredit {
            body = body.child(self.render_source_search(cx));
        }
        body = body.child(self.render_details(cx));
        if self.raw.kind != DraftKind::CustomerCredit || self.raw.credit_itemized {
            if self.raw.source.is_some() {
                body = body.child(self.render_source_lines(cx));
            }
            body = body
                .child(self.render_line_editor(cx))
                .child(self.render_staged_lines(cx));
        }
        if self.raw.kind == DraftKind::CustomerCredit {
            body = body.child(self.render_credit_charges(cx));
        }
        body = body.child(self.render_unavailable());
        let new = self.button(
            "new-raw-draft",
            "New empty draft",
            DraftAction::New,
            false,
            cx,
        );
        root.child(body).child(
            div()
                .flex_none()
                .px_4()
                .py_2()
                .bg(theme::panel())
                .border_t_1()
                .border_color(theme::border())
                .child(
                    row()
                        .justify_between()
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
                                        .text_color(if self.status_error {
                                            theme::danger()
                                        } else {
                                            theme::ink_soft()
                                        })
                                        .child(self.status.clone()),
                                )
                                .child(note(self.journal.note.clone())),
                        )
                        .child(new),
                ),
        )
    }

    fn render_source_search(&mut self, cx: &mut Context<Self>) -> Div {
        let search = self.button(
            "search-sources",
            "Search completed sources",
            DraftAction::SearchSources,
            true,
            cx,
        );
        let number_label = if self.raw.kind == DraftKind::PurchaseReturn {
            "Supplier invoice number"
        } else {
            "App sale number"
        };
        let mut panel = section("Optional source bill · read-only lookup")
            .child(row().items_end()
                .child(field(number_label, self.inputs.source_query.clone(), 300.))
                .child(search))
            .child(note("Lookup uses the bill number only. Supplier invoice numbers and app sale numbers use separate searches; party and date distinguish duplicates."))
            .child(note(self.source_search_note.clone()));
        let results = self
            .source_results
            .as_ref()
            .map(|batch| (batch.rows.clone(), batch.stamp.clone()));
        if let Some((rows, stamp)) = results {
            if rows.is_empty() {
                panel = panel.child(note(
                    "No completed source found within this limited search. Nothing was selected.",
                ));
            }
            for result in rows {
                let pin = &result.facts.pin;
                let label = format!(
                    "{} · {} · captured {} · contact {} · completed r{} · original total ₹{}",
                    shown(&pin.number),
                    shown(&pin.bill_date),
                    shown(&pin.party_name),
                    shown(&pin.contact),
                    pin.completed_revision,
                    shown(&result.facts.original_total)
                );
                let current = if result.search_party != pin.party_name {
                    format!(
                        "Search matched party display: {} (may be live / newer edited capture; not the frozen owner above).",
                        shown(&result.search_party)
                    )
                } else {
                    "Current due / previous returns / sync conflicts: unavailable.".into()
                };
                let id = format!("source-{}", pin.document_id);
                let select = self.button(
                    id,
                    "Select completed source",
                    DraftAction::SelectSource(result.clone(), stamp.clone()),
                    false,
                    cx,
                );
                panel = panel.child(
                    div()
                        .py_2()
                        .border_t_1()
                        .border_color(theme::border())
                        .child(note(label))
                        .child(note(current))
                        .child(row().mt_1().child(select)),
                );
            }
        }
        if let Some(pin) = self.raw.source.clone() {
            let unlink = self.button(
                "without-source",
                "Without source bill",
                DraftAction::WithoutSource,
                false,
                cx,
            );
            let refresh = self.button(
                "recheck-source",
                "Recheck pinned source",
                DraftAction::RefreshSource,
                false,
                cx,
            );
            panel = panel.child(div().p_2().bg(theme::accent_soft()).rounded_md()
                .child(note(format!("Pinned immutable completed revision · {} · r{} · {}", shown(&pin.number), pin.completed_revision, pin.document_id)))
                .child(note(format!("Frozen owner: {} · contact {} · durable party {}", shown(&pin.party_name), shown(&pin.contact), pin.party_id.map_or_else(|| "unresolved".into(), |id| id.to_string()))))
                .child(note("Only this return draft is linked. Neither original bill editor is opened or overwritten."))
                .child(row().mt_2().child(refresh).child(unlink)));
        } else {
            panel = panel.child(note("Mode: Without source bill. Manual raw lines are allowed; this does not establish catalog identity or validate valuation/GST."));
        }
        if let Some(error) = &self.source_error {
            panel = panel.child(warning(error.clone(), true));
        }
        panel
    }

    fn render_details(&mut self, cx: &mut Context<Self>) -> Div {
        let credit = self.raw.kind == DraftKind::CustomerCredit;
        let mut details = section(if credit {
            if self.raw.credit_itemized {
                "Commercial customer credit · itemized raw draft"
            } else {
                "Commercial customer credit · amount-only raw draft"
            }
        } else {
            "Return details · entered text"
        });
        if credit {
            details = details.child(note(if self.raw.credit_itemized { "Commercial credit note · itemized goods may affect stock only after a future validated issuance. This draft posts nothing." } else { "Commercial credit note · not a statutory GST credit document. Amount-only mode · no stock effect. This draft posts nothing." }));
            let mode = self.button(
                "credit-mode-toggle",
                if self.raw.credit_itemized {
                    "Switch to amount-only"
                } else {
                    "Switch to itemized"
                },
                DraftAction::ToggleCreditMode(!self.raw.credit_itemized),
                false,
                cx,
            );
            details = details.child(row().child(mode));
        }
        let date_label = if credit {
            "Note date · entered"
        } else {
            "Return date · entered"
        };
        let mut fields =
            row()
                .items_end()
                .flex_wrap()
                .child(field(date_label, self.inputs.date.clone(), 170.));
        if self.raw.source.is_none() {
            fields = fields
                .child(field(
                    self.raw.kind.party_label(),
                    self.inputs.party_name.clone(),
                    265.,
                ))
                .child(field(
                    "Phone · entered text",
                    self.inputs.phone.clone(),
                    170.,
                ));
        }
        if self.raw.kind == DraftKind::PurchaseReturn {
            fields = fields.child(field(
                "Supplier credit-note reference · optional",
                self.inputs.supplier_reference.clone(),
                280.,
            ));
        }
        if credit && !self.raw.credit_itemized {
            fields = fields.child(field(
                "Entered credit amount ₹",
                self.inputs.credit_amount.clone(),
                190.,
            ));
        }
        details = details.child(fields);
        if let Some(pin) = &self.raw.source {
            details = details.child(note(format!(
                "Source party is frozen: {} · {}. Editing a return reason/date cannot reassign it.",
                shown(&pin.party_name),
                shown(&pin.contact)
            )));
            if !self.raw.party_name.is_empty() || !self.raw.phone.is_empty() {
                details = details.child(note(format!(
                    "Previous unlinked party text retained (not source ownership): {} · {}",
                    shown(&self.raw.party_name),
                    shown(&self.raw.phone)
                )));
            }
        } else {
            let search = self.button(
                "search-parties",
                "Find existing party",
                DraftAction::SearchParties,
                false,
                cx,
            );
            let mut selection = row().child(search);
            if let Some(party) = &self.raw.party {
                selection = selection.child(note(format!(
                    "Selected durable party: {} · {}",
                    party.name, party.id
                )));
                let clear = self.button(
                    "clear-party",
                    "Clear selection",
                    DraftAction::ClearParty,
                    false,
                    cx,
                );
                selection = selection.child(clear);
            } else {
                selection =
                    selection.child(note("Typed name / phone only — no durable party selected."));
            }
            details = details.child(selection)
                .child(note("Shared party catalog: name/phone terms; role eligibility is unchecked. Selection is explicit, no party is created. Editing name/phone removes a selected link."));
            let batch = self
                .party_results
                .as_ref()
                .map(|batch| (batch.rows.clone(), batch.stamp.clone()));
            if let Some((rows, stamp)) = batch {
                if rows.is_empty() {
                    details = details.child(note(
                        "No existing party matches. Raw entered text stays unlinked.",
                    ));
                }
                for party in rows {
                    let label = format!(
                        "Select {} · phone {} · {}",
                        shown(&party.name),
                        shown(&party.phone),
                        party.party_id
                    );
                    let select = self.button(
                        format!("party-{}", party.party_id),
                        label,
                        DraftAction::SelectParty(party, stamp.clone()),
                        false,
                        cx,
                    );
                    details = details.child(row().child(select));
                }
            }
        }
        details.child(field("Reason · entered text, required for later issuance", self.inputs.reason.clone(), 700.))
            .child(note("Date, amounts and business eligibility are not validated in UI-1. Blank/invalid values remain raw and editable; autosave does not make them valid."))
    }

    fn render_credit_charges(&mut self, cx: &mut Context<Self>) -> Div {
        let mut panel = section("Charge deductions · entered manually")
            .child(note("Charges reduce customer credit. No charge or GST is inferred; optional GST is a separate editable raw amount."));
        let add = self.button(
            "add-credit-charge",
            "Add charge deduction",
            DraftAction::AddCreditCharge,
            false,
            cx,
        );
        panel = panel.child(
            row()
                .flex_wrap()
                .child(field(
                    "Description",
                    self.inputs.charge_description.clone(),
                    250.,
                ))
                .child(field(
                    "Deduction ₹",
                    self.inputs.charge_amount.clone(),
                    150.,
                ))
                .child(field(
                    "Optional GST ₹",
                    self.inputs.charge_gst.clone(),
                    150.,
                ))
                .child(add),
        );
        for charge in self.raw.credit_charges.clone() {
            let edit = self.button(
                format!("edit-charge-{}", charge.id),
                "Edit",
                DraftAction::EditCreditCharge(charge.id),
                false,
                cx,
            );
            let remove = self.button(
                format!("remove-charge-{}", charge.id),
                "Remove",
                DraftAction::RemoveCreditCharge(charge.id),
                false,
                cx,
            );
            panel = panel.child(
                row()
                    .justify_between()
                    .child(note(format!(
                        "{} · deduction ₹{} · optional GST ₹{}",
                        shown(&charge.description),
                        shown(&charge.amount),
                        shown(&charge.gst)
                    )))
                    .child(row().child(edit).child(remove)),
            );
        }
        panel
    }

    fn render_source_lines(&mut self, cx: &mut Context<Self>) -> Div {
        let mut panel = section("Selected bill · frozen lines")
            .child(note("Imported source facts stay pinned; editable values are draft overrides. Remaining return quantity is unavailable."));
        let Some(source) = self.source.clone() else {
            return panel.child(note("Source is not verified. New source-line selection and staging are blocked; existing raw lines stay intact."));
        };
        panel = panel.child(note(format!(
            "Original completed total ₹{} · current due unavailable",
            shown(&source.original_total)
        )));
        let rate = if self.raw.kind == DraftKind::PurchaseReturn {
            "original supplier rate"
        } else {
            "original entered selling price"
        };
        for line in source.lines {
            let select = self.button(
                format!("source-line-{}", line.line_id),
                "Choose source line",
                DraftAction::SelectSourceLine(line.line_id),
                false,
                cx,
            );
            panel = panel.child(
                div()
                    .py_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(note(format!(
                        "{} · barcode {} · line {}",
                        shown(&line.name),
                        shown(&line.barcode),
                        line.line_id
                    )))
                    .child(note(format!("Original qty {} · {rate} ₹{} · item discount {} {} · GST {} / {} / {} · bill discount {} {} (captured)", shown(&line.original_quantity), shown(&line.original_entered_rate), shown(&line.original.discount_mode), shown(&line.original.discount_value), shown(&line.original.cgst), shown(&line.original.sgst), shown(&line.original.igst), shown(&line.original.bill_discount_mode), shown(&line.original.bill_discount_value))))
                    .child(note(line.original.allocated_bill_discount.as_ref().map_or_else(|| if line.original.bill_discount_share_unavailable.is_empty() { "Allocated original bill-discount share unavailable.".to_owned() } else { line.original.bill_discount_share_unavailable.clone() }, |share| format!("Original bill-discount share allocated by the pure frozen-source basis: ₹{share} (not a return total)."))))
                    .child(row().mt_1().child(select)),
            );
        }
        panel
    }

    fn render_line_editor(&mut self, cx: &mut Context<Self>) -> Div {
        let mut panel = section(if self.raw.editing_line.is_some() {
            "Edit staged raw line · staged row changes only on Update"
        } else {
            "Raw return line · no inventory effect"
        });
        if self.raw.source.is_none() {
            panel = panel.child(
                row()
                    .items_end()
                    .flex_wrap()
                    .child(field(
                        "Item name / raw description",
                        self.inputs.name.clone(),
                        260.,
                    ))
                    .child(field(
                        "Barcode · entered text",
                        self.inputs.barcode.clone(),
                        180.,
                    ))
                    .child(field(
                        "Entered rate ₹ / unit",
                        self.inputs.rate.clone(),
                        185.,
                    ))
                    .child(field(
                        "Discount type",
                        self.inputs.discount_mode.clone(),
                        145.,
                    ))
                    .child(field(
                        "Item discount",
                        self.inputs.discount_value.clone(),
                        135.,
                    ))
                    .child(field("GST mode", self.inputs.gst_mode.clone(), 135.))
                    .child(field("CGST", self.inputs.cgst.clone(), 100.))
                    .child(field("SGST", self.inputs.sgst.clone(), 100.))
                    .child(field("IGST", self.inputs.igst.clone(), 100.)),
            );
            let search = self.button(
                "search-items",
                "Find existing item",
                DraftAction::SearchItems,
                false,
                cx,
            );
            let link = self.raw.editor.item.as_ref().map_or_else(
                || "No durable item selected; a description is not an item master.".into(),
                |item| format!("Selected item {} · {}", item.name, item.id),
            );
            panel = panel.child(row().child(search).child(note(link)))
                .child(note("Lookup uses barcode when entered, otherwise item name. No catalog selling price/MRP is copied. Enter rate explicitly; unknown purchase-return tax/valuation remains pending."));
            let batch = self
                .item_results
                .as_ref()
                .map(|batch| (batch.rows.clone(), batch.stamp.clone()));
            if let Some((rows, stamp)) = batch {
                if rows.is_empty() {
                    panel = panel.child(note(
                        "No existing item matches. No catalog item is created.",
                    ));
                }
                for item in rows {
                    let label = format!(
                        "Select {} · {} · {}",
                        shown(&item.name),
                        shown(&item.barcode),
                        item.item_id
                    );
                    let select = self.button(
                        format!("item-{}", item.item_id),
                        label,
                        DraftAction::SelectItem(item, stamp.clone()),
                        false,
                        cx,
                    );
                    panel = panel.child(row().child(select));
                }
            }
        } else if let Some(pin) = &self.raw.editor.source {
            panel = panel.child(note(format!("Source line {} · immutable identity {} / revision {} · original rate/discount/GST are shown above; edits below are overrides.", pin.line_id, pin.document_id, pin.completed_revision)))
                .child(row().flex_wrap().items_end()
                    .child(field("Editable item name", self.inputs.name.clone(), 240.))
                    .child(field("Entered rate ₹ / unit", self.inputs.rate.clone(), 160.))
                    .child(field("Discount type", self.inputs.discount_mode.clone(), 140.))
                    .child(field("Item discount", self.inputs.discount_value.clone(), 130.))
                    .child(field(if self.raw.kind == DraftKind::SalesReturn { "GST mode · manual" } else { "GST mode override" }, self.inputs.gst_mode.clone(), 140.))
                    .child(field("CGST", self.inputs.cgst.clone(), 90.))
                    .child(field("SGST", self.inputs.sgst.clone(), 90.))
                    .child(field("IGST", self.inputs.igst.clone(), 90.)))
                .child(note(if self.raw.kind == DraftKind::SalesReturn { "Captured sale rate is GST-inclusive; its GST split is not stored. GST override remains blank/manual." } else { "Source values are starting values only; no proportional return valuation is computed." }));
        } else {
            return panel.child(note(
                "Choose a verified immutable source line above to open the bucket editor.",
            ));
        }
        let sellable_label = if self.raw.kind == DraftKind::SalesReturn {
            "Resellable qty · raw"
        } else {
            "Sellable qty · raw"
        };
        panel = panel.child(
            row()
                .items_end()
                .child(field(sellable_label, self.inputs.sellable.clone(), 180.))
                .child(field(
                    "Damaged qty · raw",
                    self.inputs.damaged.clone(),
                    180.,
                ))
                .child(note(
                    "Combined return quantity · unavailable (raw buckets not validated)",
                )),
        );
        let stage = self.button(
            "stage-line",
            if self.raw.editing_line.is_some() {
                "Update raw staged line"
            } else {
                "Stage raw line"
            },
            DraftAction::StageLine,
            true,
            cx,
        );
        let clear = self.button(
            "clear-line-editor",
            if self.raw.editing_line.is_some() {
                "Cancel line edit"
            } else {
                "Clear line editor"
            },
            DraftAction::ClearEditor,
            false,
            cx,
        );
        panel.child(row().child(stage).child(clear))
            .child(note("Staging preserves even invalid quantity/rate text. Return value · calculated: unavailable. Secondary-Enter only stages raw text; ordinary Enter only advances between text fields."))
    }

    fn render_staged_lines(&mut self, cx: &mut Context<Self>) -> Div {
        let mut panel = section("Adjustment lines · draft")
            .child(note(format!("{} rows · entered rates/discounts/GST are editable; no derived amounts or stock reservation.", self.raw.lines.len())));
        let mut staged = self.raw.lines.clone();
        staged.sort_by_key(|line| {
            line.raw.source.as_ref().map_or_else(
                || {
                    self.raw.party.as_ref().map_or_else(
                        || "manual-unlinked".to_owned(),
                        |party| format!("party:{}", party.id),
                    )
                },
                |pin| {
                    self.raw
                        .sources
                        .iter()
                        .find(|source| {
                            source.document_id == pin.document_id
                                && source.completed_revision == pin.completed_revision
                        })
                        .and_then(|source| source.party_id)
                        .map_or_else(
                            || format!("source:{}", pin.document_id),
                            |party| format!("party:{party}"),
                        )
                },
            )
        });
        let mut last_group = None::<String>;
        for line in staged {
            let (group_key, group_label) = if let Some(pin) = line.raw.source.as_ref() {
                let source = self.raw.sources.iter().find(|source| {
                    source.document_id == pin.document_id
                        && source.completed_revision == pin.completed_revision
                });
                let key = source.and_then(|source| source.party_id).map_or_else(
                    || format!("source:{}", pin.document_id),
                    |party| format!("party:{party}"),
                );
                let label = source.map_or_else(
                    || format!("Unlinked source party · {}", pin.document_id),
                    |source| {
                        source.party_id.map_or_else(
                            || {
                                format!(
                                    "{} · unlinked source {}",
                                    shown(&source.party_name),
                                    source.number
                                )
                            },
                            |party| format!("{} · party {}", shown(&source.party_name), party),
                        )
                    },
                );
                (key, label)
            } else if let Some(party) = self.raw.party.as_ref() {
                (
                    format!("party:{}", party.id),
                    format!("{} · party {}", shown(&party.name), party.id),
                )
            } else {
                (
                    "manual-unlinked".into(),
                    format!("Unlinked party · {}", shown(&self.raw.party_name)),
                )
            };
            if last_group.as_deref() != Some(group_key.as_str()) {
                panel = panel.child(
                    div()
                        .pt_2()
                        .child(note(format!("Party group · {group_label}"))),
                );
                last_group = Some(group_key);
            }
            let origin = line.raw.source.as_ref().map_or_else(
                || "Without source".into(),
                |pin| {
                    let doc = self.raw.sources.iter().find(|source| {
                        source.document_id == pin.document_id
                            && source.completed_revision == pin.completed_revision
                    });
                    format!(
                        "{} · {} · party {} · {} · r{} · line {}",
                        if self.raw.kind == DraftKind::PurchaseReturn {
                            "Original supplier invoice"
                        } else {
                            "Original sale bill"
                        },
                        doc.map_or("unknown", |source| source.number.as_str()),
                        doc.map_or("unresolved", |source| source.party_name.as_str()),
                        doc.and_then(|source| source.party_id)
                            .map_or_else(|| "unlinked".into(), |id| id.to_string()),
                        pin.completed_revision,
                        pin.line_id
                    )
                },
            );
            let price = if line.raw.source.is_some() {
                "Return valuation unavailable (linked source)".into()
            } else {
                format!("Entered rate ₹{} / unit", shown(&line.raw.rate))
            };
            let edit = self.button(
                format!("edit-{}", line.id),
                "Edit raw line",
                DraftAction::EditLine(line.id),
                false,
                cx,
            );
            let remove = self.button(
                format!("remove-{}", line.id),
                "Remove raw line",
                DraftAction::RemoveLine(line.id),
                false,
                cx,
            );
            panel = panel.child(div().py_2().border_t_1().border_color(theme::border())
                .child(note(format!("{} · barcode {} · {origin}", shown(&line.raw.name), shown(&line.raw.barcode))))
                .child(note(format!("Entered sellable/resellable {} · entered damaged {} · {price} · derived return value unavailable", shown(&line.raw.sellable), shown(&line.raw.damaged))))
                .child(row().mt_1().child(edit).child(remove)));
        }
        panel
    }

    fn render_unavailable(&self) -> Div {
        if self.raw.kind == DraftKind::CustomerCredit {
            return section("Financial status · pending, no note issued")
                .child(note("Validated credit amount / available balance / note history: unavailable. Durable party selection is not customer-role validation. This is not a bearer note or a bill-payment operation."));
        }
        section("Review summary")
            .child(note(format!("{} adjustment row(s) · entered rates and deductions only · derived amount: pending", self.raw.lines.len())))
            .child(note("Return quantity allowance, current due, GST reversal, stock buckets and settlement: unavailable."))
            .child(note("No amount, inventory or financial document has been calculated or posted. Issuing unavailable."))
    }

    fn button(
        &mut self,
        key: impl Into<String>,
        label: impl Into<SharedString>,
        action: DraftAction,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = key.into();
        let focus = self
            .button_focus
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        div()
            .id(SharedString::from(format!("{}:{key}", self.raw.kind.key())))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .min_h(px(28.))
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(if primary {
                theme::accent()
            } else {
                theme::border()
            })
            .bg(if primary {
                theme::accent()
            } else {
                theme::panel()
            })
            .text_color(if primary {
                theme::white()
            } else {
                theme::ink_soft()
            })
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .track_focus(&focus)
            .tab_stop(true)
            .focus(|this| {
                this.border_color(theme::accent())
                    .bg(theme::accent_soft_2())
                    .text_color(theme::ink())
            })
            .cursor_pointer()
            .hover(move |this| {
                if primary {
                    this.bg(theme::accent_hover())
                } else {
                    this.bg(theme::panel_alt())
                }
            })
            // GPUI 0.2.2 synthesizes Enter/Space clicks for the focused control.
            // No duplicate key-down handler and no printable-key shortcut.
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.handle_action(action.clone(), window, cx)
            }))
            .child(label.into())
    }
}

fn row() -> Div {
    div().flex().flex_row().items_center().gap_2()
}

fn section(title: &'static str) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border())
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
}

fn note(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(10.5))
        .text_color(theme::ink_soft())
        .child(text.into())
}

fn field(label: &'static str, input: Entity<TextInput>, width: f32) -> Div {
    div()
        .w(px(width))
        .max_w_full()
        .flex_none()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::ink_soft())
                .child(label),
        )
        .child(input)
}

fn warning(text: impl Into<SharedString>, error: bool) -> Div {
    div()
        .flex_none()
        .px_4()
        .py_2()
        .bg(if error {
            theme::danger_soft()
        } else {
            theme::warning_soft()
        })
        .text_color(if error {
            theme::danger()
        } else {
            theme::warning()
        })
        .text_size(px(11.))
        .child(text.into())
}

fn shown(raw: &str) -> String {
    if raw.is_empty() {
        "— (blank)".into()
    } else {
        raw.to_owned()
    }
}
