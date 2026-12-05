//! Sticker print setup, validation and explicit send flow.
//!
//! This child module owns only the purchase-entry print UI seam. It builds the
//! immutable batch through `jainam_inventory::printing`, saves settings with the
//! atomic helper, writes the audit attempt on the UI/session thread and sends
//! only cloned bytes plus a cloned target on GPUI's background executor.
//!
//! Nothing here completes a bill, changes stock, changes a Stickers count,
//! retries a job, or claims that spool/socket acceptance is a physical print.

use super::*;

use std::time::{SystemTime, UNIX_EPOCH};

use jainam_inventory::printing::{format_mm, LabelGeometry};

/// One fully validated/renderable print request. It is held only long enough to
/// insert the audit attempt and hand immutable bytes to the background send.
pub(super) struct PendingStickerPrint {
    pub(super) job: LabelJob,
    pub(super) settings: StickerSettings,
    pub(super) target: PrinterTarget,
    pub(super) target_snapshot: String,
    pub(super) settings_snapshot: String,
    pub(super) lines: Vec<StickerLineSnapshot>,
}

/// Editable text state for the setup panel. Values are read and validated only
/// when the operator saves or explicitly prints; typing never sends anything.
pub(super) struct StickerSetupForm {
    width_mm: Entity<TextInput>,
    height_mm: Entity<TextInput>,
    gap_mm: Entity<TextInput>,
    dpi_x: Entity<TextInput>,
    dpi_y: Entity<TextInput>,
    direction: Entity<TextInput>,
    offset_mm: Entity<TextInput>,
    name_x: Entity<TextInput>,
    name_y: Entity<TextInput>,
    price_x: Entity<TextInput>,
    price_y: Entity<TextInput>,
    barcode_x: Entity<TextInput>,
    barcode_y: Entity<TextInput>,
    code_x: Entity<TextInput>,
    code_y: Entity<TextInput>,
    date_x: Entity<TextInput>,
    date_y: Entity<TextInput>,
    size_x1: Entity<TextInput>,
    size_y1: Entity<TextInput>,
    size_x2: Entity<TextInput>,
    size_y2: Entity<TextInput>,
    currency: Entity<TextInput>,
    copies_override: Entity<TextInput>,
    target_name: Entity<TextInput>,
    os_queue: Entity<TextInput>,
    lan_host: Entity<TextInput>,
    lan_port: Entity<TextInput>,
    price_source: PriceSource,
    date_source: DateSource,
}

impl StickerSetupForm {
    pub(super) fn new(cx: &mut Context<PurchaseEntryView>, settings: &StickerSettings) -> Self {
        let mut form = Self {
            width_mm: text_input(cx, "50"),
            height_mm: text_input(cx, "25"),
            gap_mm: text_input(cx, "3"),
            dpi_x: text_input(cx, "203"),
            dpi_y: text_input(cx, "203"),
            direction: text_input(cx, "0 or 1"),
            offset_mm: text_input(cx, "0"),
            name_x: text_input(cx, "mm"),
            name_y: text_input(cx, "mm"),
            price_x: text_input(cx, "mm"),
            price_y: text_input(cx, "mm"),
            barcode_x: text_input(cx, "mm"),
            barcode_y: text_input(cx, "mm"),
            code_x: text_input(cx, "mm"),
            code_y: text_input(cx, "mm"),
            date_x: text_input(cx, "mm"),
            date_y: text_input(cx, "mm"),
            size_x1: text_input(cx, "mm"),
            size_y1: text_input(cx, "mm"),
            size_x2: text_input(cx, "mm"),
            size_y2: text_input(cx, "mm"),
            currency: text_input(cx, "Rs."),
            copies_override: text_input(cx, "Blank Stickers count fallback"),
            target_name: text_input(cx, "Name, e.g. Counter TE244"),
            os_queue: text_input(cx, "Installed OS queue name"),
            lan_host: text_input(cx, "LAN host or IP"),
            lan_port: text_input(cx, "9100"),
            price_source: settings.price_source,
            date_source: settings.date_source,
        };
        form.load(settings, cx);
        form
    }

    /// Fill the editor from persisted settings. This never writes the file.
    pub(super) fn load(&mut self, settings: &StickerSettings, cx: &mut Context<PurchaseEntryView>) {
        let layout = &settings.layout;
        set_text(&self.width_mm, format_mm(layout.label_width_mm), cx);
        set_text(&self.height_mm, format_mm(layout.label_height_mm), cx);
        set_text(&self.gap_mm, format_mm(layout.gap_mm), cx);
        set_text(&self.dpi_x, layout.dpi_x.to_string(), cx);
        set_text(&self.dpi_y, layout.dpi_y.to_string(), cx);
        set_text(&self.direction, layout.direction.to_string(), cx);
        set_text(&self.offset_mm, format_mm(layout.offset_mm), cx);

        set_text(&self.name_x, format_mm(layout.name.x_mm), cx);
        set_text(&self.name_y, format_mm(layout.name.y_mm), cx);
        set_text(&self.price_x, format_mm(layout.price.x_mm), cx);
        set_text(&self.price_y, format_mm(layout.price.y_mm), cx);
        set_text(&self.barcode_x, format_mm(layout.barcode.x_mm), cx);
        set_text(&self.barcode_y, format_mm(layout.barcode.y_mm), cx);
        set_text(&self.code_x, format_mm(layout.code_text.x_mm), cx);
        set_text(&self.code_y, format_mm(layout.code_text.y_mm), cx);
        set_text(&self.date_x, format_mm(layout.date.x_mm), cx);
        set_text(&self.date_y, format_mm(layout.date.y_mm), cx);
        set_text(&self.size_x1, format_mm(layout.size_box.x1_mm), cx);
        set_text(&self.size_y1, format_mm(layout.size_box.y1_mm), cx);
        set_text(&self.size_x2, format_mm(layout.size_box.x2_mm), cx);
        set_text(&self.size_y2, format_mm(layout.size_box.y2_mm), cx);
        set_text(&self.currency, settings.currency_mark.clone(), cx);
        self.price_source = settings.price_source;
        self.date_source = settings.date_source;
    }

    fn read(&self, entity: &Entity<TextInput>, cx: &App) -> String {
        entity.read(cx).content().trim().to_string()
    }

    fn number(&self, entity: &Entity<TextInput>, field: &'static str, cx: &App) -> Result<f64, LabelIssue> {
        let text = self.read(entity, cx);
        let value = text.parse::<f64>().map_err(|_| LabelIssue {
            seq: None,
            field,
            message: "enter a number in millimetres".to_string(),
        })?;
        if !value.is_finite() || value < 0.0 {
            return Err(LabelIssue {
                seq: None,
                field,
                message: "must be a finite, non-negative number".to_string(),
            });
        }
        Ok(value)
    }

    fn integer(&self, entity: &Entity<TextInput>, field: &'static str, cx: &App) -> Result<u32, LabelIssue> {
        let text = self.read(entity, cx);
        text.parse::<u32>().map_err(|_| LabelIssue {
            seq: None,
            field,
            message: "enter a whole number".to_string(),
        })
    }

    /// Build layout/source/settings from the visible text. The model's
    /// `geometry()` validates every position and rejects clipping.
    pub(super) fn build_settings(
        &self,
        base: &StickerSettings,
        cx: &App,
    ) -> Result<StickerSettings, LabelIssue> {
        let mut layout = base.layout.clone();
        layout.label_width_mm = self.number(&self.width_mm, "Label width", cx)?;
        layout.label_height_mm = self.number(&self.height_mm, "Label height", cx)?;
        layout.gap_mm = self.number(&self.gap_mm, "Gap", cx)?;
        layout.dpi_x = self.integer(&self.dpi_x, "DPI X", cx)?;
        layout.dpi_y = self.integer(&self.dpi_y, "DPI Y", cx)?;
        layout.direction = self
            .read(&self.direction, cx)
            .parse::<u8>()
            .map_err(|_| LabelIssue {
                seq: None,
                field: "Direction",
                message: "enter 0 or 1".to_string(),
            })?;
        layout.offset_mm = self.number(&self.offset_mm, "Offset", cx)?;

        layout.name.x_mm = self.number(&self.name_x, "Item name", cx)?;
        layout.name.y_mm = self.number(&self.name_y, "Item name", cx)?;
        layout.price.x_mm = self.number(&self.price_x, "Price", cx)?;
        layout.price.y_mm = self.number(&self.price_y, "Price", cx)?;
        layout.barcode.x_mm = self.number(&self.barcode_x, "Barcode", cx)?;
        layout.barcode.y_mm = self.number(&self.barcode_y, "Barcode", cx)?;
        layout.code_text.x_mm = self.number(&self.code_x, "Code text", cx)?;
        layout.code_text.y_mm = self.number(&self.code_y, "Code text", cx)?;
        layout.date.x_mm = self.number(&self.date_x, "Date", cx)?;
        layout.date.y_mm = self.number(&self.date_y, "Date", cx)?;
        layout.size_box.x1_mm = self.number(&self.size_x1, "Size box", cx)?;
        layout.size_box.y1_mm = self.number(&self.size_y1, "Size box", cx)?;
        layout.size_box.x2_mm = self.number(&self.size_x2, "Size box", cx)?;
        layout.size_box.y2_mm = self.number(&self.size_y2, "Size box", cx)?;

        if let Err(error) = layout.geometry() {
            return Err(LabelIssue {
                seq: None,
                field: error.field,
                message: error.message,
            });
        }

        Ok(StickerSettings {
            layout,
            targets: base.targets.clone(),
            selected_target_id: base.selected_target_id.clone(),
            price_source: self.price_source,
            date_source: self.date_source,
            currency_mark: self.read(&self.currency, cx),
        })
    }

    pub(super) fn copies_override(&self, cx: &App) -> Result<Option<u32>, LabelIssue> {
        let text = self.read(&self.copies_override, cx);
        if text.is_empty() {
            return Ok(None);
        }
        let count = text.parse::<u32>().map_err(|_| LabelIssue {
            seq: None,
            field: "Copies override",
            message: "enter a non-negative whole number, or leave it blank".to_string(),
        })?;
        Ok(Some(count))
    }

    pub(super) fn target_draft_text(&self, cx: &App) -> (String, String, String, String) {
        (
            self.read(&self.target_name, cx),
            self.read(&self.os_queue, cx),
            self.read(&self.lan_host, cx),
            self.read(&self.lan_port, cx),
        )
    }

    pub(super) fn set_os_queue(&self, queue: String, cx: &mut Context<PurchaseEntryView>) {
        set_text(&self.os_queue, queue, cx);
    }

    pub(super) fn clear_target_name(&self, cx: &mut Context<PurchaseEntryView>) {
        self.target_name.update(cx, |input, cx| input.clear(cx));
    }
}

impl PurchaseEntryView {
    /// Wire the per-user settings file and separate print-history database.
    ///
    /// The parent owns these paths. Until this setter is called, the print
    /// action stays blocked; no global path or database is invented here.
    pub fn set_print_paths(&mut self, settings_path: PathBuf, history_path: PathBuf) {
        self.print_settings_path = Some(settings_path);
        self.print_history_path = Some(history_path);
        self.print_settings_loaded = false;
    }

    pub(super) fn open_sticker_panel(&mut self, cx: &mut Context<Self>) {
        self.show_sticker_panel = true;
        self.ensure_print_settings_loaded(cx);
        self.sticker_print_error = None;
        self.status = "Sticker setup opened. TSPL only; nothing is sent until you press Print selected stickers. Row checkboxes select the batch and never change the Stickers count.".to_string();
        self.status_kind = StatusKind::Info;
        cx.notify();
    }

    pub(super) fn close_sticker_panel(&mut self, cx: &mut Context<Self>) {
        self.show_sticker_panel = false;
        self.sticker_confirm_total = None;
        self.status = "Closed sticker setup. No job was sent.".to_string();
        self.status_kind = StatusKind::Info;
        cx.notify();
    }

    fn ensure_print_settings_loaded(&mut self, cx: &mut Context<Self>) {
        if self.print_settings_loaded {
            return;
        }
        let Some(path) = self.print_settings_path.clone() else {
            self.sticker_setup.load(&self.sticker_settings, cx);
            self.print_settings_loaded = true;
            return;
        };
        match load_settings(&path) {
            Ok(Some(settings)) => {
                self.sticker_settings = settings;
                self.sticker_setup.load(&self.sticker_settings, cx);
                self.sticker_print_error = None;
            }
            Ok(None) => {
                self.sticker_setup.load(&self.sticker_settings, cx);
            }
            Err(error) => {
                // Keep the last good in-memory defaults and show the failure;
                // saving is what will atomically replace the file.
                self.sticker_setup.load(&self.sticker_settings, cx);
                self.sticker_print_error =
                    Some(format!("Could not load sticker settings: {error}. Using current in-memory settings; a save will replace the unreadable file atomically."));
            }
        }
        self.print_settings_loaded = true;
    }

    pub(super) fn persist_print_settings(&mut self, cx: &App) -> Result<(), String> {
        let Some(path) = self.print_settings_path.clone() else {
            return Err("sticker settings path has not been provided by the parent window".to_string());
        };
        let settings = self
            .sticker_setup
            .build_settings(&self.sticker_settings, cx)
            .map_err(|issue| issue.to_string())?;
        save_settings(&path, &settings).map_err(|error| error.to_string())?;
        self.sticker_settings = settings;
        self.print_settings_loaded = true;
        Ok(())
    }

    pub(super) fn save_print_settings_from_ui(&mut self, cx: &mut Context<Self>) {
        match self.persist_print_settings(cx) {
            Ok(()) => {
                self.sticker_print_error = None;
                self.status = "Sticker settings saved atomically. No label was sent to any printer.".to_string();
                self.status_kind = StatusKind::Info;
            }
            Err(message) => {
                self.sticker_print_error = Some(message.clone());
                self.status = format!("Sticker settings were not saved: {message}. The previous settings were preserved.");
                self.status_kind = StatusKind::Error;
            }
        }
        cx.notify();
    }

    pub(super) fn add_os_target(&mut self, cx: &mut Context<Self>) {
        let (name, queue, _, _) = self.sticker_setup.target_draft_text(cx);
        if name.is_empty() {
            self.sticker_print_error = Some("Give the printer target a name.".to_string());
        } else if queue.is_empty() {
            self.sticker_print_error =
                Some("Enter an installed OS queue name (or use List OS queues).".to_string());
        } else {
            let id = Uuid::new_v4().to_string();
            self.sticker_settings.targets.push(NamedPrinterTarget {
                id: id.clone(),
                name,
                target: PrinterTarget::OsQueue(queue),
            });
            self.sticker_settings.selected_target_id = Some(id);
            self.sticker_setup.clear_target_name(cx);
            self.sticker_print_error = None;
            self.sticker_confirm_total = None;
            self.status = "Added an installed-OS-queue sticker target. Save setup or Print selected stickers to persist it; nothing was sent.".to_string();
            self.status_kind = StatusKind::Info;
        }
        cx.notify();
    }

    pub(super) fn add_lan_target(&mut self, cx: &mut Context<Self>) {
        let (name, _, host, port) = self.sticker_setup.target_draft_text(cx);
        let parsed_port = port.parse::<u16>().ok().filter(|port| *port > 0);
        if name.is_empty() {
            self.sticker_print_error = Some("Give the printer target a name.".to_string());
        } else if host.is_empty() {
            self.sticker_print_error = Some("Enter the LAN printer host or IP address.".to_string());
        } else if parsed_port.is_none() {
            self.sticker_print_error =
                Some("Enter a LAN port between 1 and 65535 (normally 9100).".to_string());
        } else {
            let id = Uuid::new_v4().to_string();
            self.sticker_settings.targets.push(NamedPrinterTarget {
                id: id.clone(),
                name,
                target: PrinterTarget::RawTcp {
                    host,
                    port: parsed_port.unwrap_or(9100),
                },
            });
            self.sticker_settings.selected_target_id = Some(id);
            self.sticker_setup.clear_target_name(cx);
            self.sticker_print_error = None;
            self.sticker_confirm_total = None;
            self.status = "Added a raw LAN sticker target. Save setup or Print selected stickers to persist it; nothing was sent.".to_string();
            self.status_kind = StatusKind::Info;
        }
        cx.notify();
    }

    pub(super) fn select_print_target(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(target) = self.sticker_settings.targets.get(index) {
            self.sticker_settings.selected_target_id = Some(target.id.clone());
            self.sticker_confirm_total = None;
            self.status = format!("Selected sticker target {}. Nothing was sent.", target.name);
            self.status_kind = StatusKind::Info;
        }
        cx.notify();
    }

    pub(super) fn remove_print_target(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.sticker_settings.targets.len() {
            return;
        }
        let removed = self.sticker_settings.targets.remove(index);
        if self.sticker_settings.selected_target_id.as_deref() == Some(removed.id.as_str()) {
            // Do not silently fall back to a different printer.
            self.sticker_settings.selected_target_id = None;
        }
        self.sticker_confirm_total = None;
        self.status = format!("Removed sticker target {}. No job was sent.", removed.name);
        self.status_kind = StatusKind::Info;
        cx.notify();
    }

    pub(super) fn list_sticker_queues(&mut self, cx: &mut Context<Self>) {
        if self.sticker_queue_loading {
            return;
        }
        self.sticker_queue_loading = true;
        self.sticker_queue_error = None;
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { list_os_queues(Duration::from_secs(8)) });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            weak.update(cx, |this, cx| {
                this.sticker_queue_loading = false;
                match result {
                    Ok(queues) => {
                        this.sticker_queues = queues;
                        this.sticker_queue_error = None;
                    }
                    Err(error) => {
                        this.sticker_queues.clear();
                        this.sticker_queue_error =
                            Some(format!("{}: {}", error.kind.label(), error.message));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn use_os_queue(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(queue) = self.sticker_queues.get(index).cloned() {
            self.sticker_setup.set_os_queue(queue, cx);
            self.status = "Filled the OS queue field. Add it as a named target when ready.".to_string();
            self.status_kind = StatusKind::Info;
        }
        cx.notify();
    }

    pub(super) fn cycle_price_source(&mut self, cx: &mut Context<Self>) {
        self.sticker_setup.price_source = match self.sticker_setup.price_source {
            PriceSource::SellingPrice => PriceSource::Mrp,
            PriceSource::Mrp => PriceSource::Hidden,
            PriceSource::Hidden => PriceSource::SellingPrice,
        };
        self.sticker_confirm_total = None;
        cx.notify();
    }

    pub(super) fn cycle_date_source(&mut self, cx: &mut Context<Self>) {
        self.sticker_setup.date_source = match self.sticker_setup.date_source {
            DateSource::PurchaseBillDate => DateSource::Today,
            DateSource::Today => DateSource::Hidden,
            DateSource::Hidden => DateSource::PurchaseBillDate,
        };
        self.sticker_confirm_total = None;
        cx.notify();
    }

    /// Capture one consistent current-line snapshot per selected row. The item
    /// master, stock and catalog prices are never consulted.
    fn selected_sticker_lines(&self, cx: &App) -> Vec<StickerLineSnapshot> {
        let bill_date = self.supplier.bill_date.read(cx).content().to_string();
        self.lines
            .iter()
            .filter(|line| self.sticker_selected.contains(&line.seq))
            .map(|line| StickerLineSnapshot {
                seq: line.seq,
                item_name: line.item_name.clone(),
                group: line.group.clone(),
                custom_group: line.custom_group.clone(),
                barcode: line.barcode.clone(),
                selling_price: line.selling_price.clone(),
                mrp: line.mrp.clone(),
                bill_date: bill_date.clone(),
                stickers: sticker_count(&line.stickers),
            })
            .collect()
    }

    fn prepare_sticker_print(&mut self, cx: &mut Context<Self>) -> Result<PendingStickerPrint, Vec<LabelIssue>> {
        if self.active_print_job.is_some() || self.print_history.is_some() {
            return Err(vec![LabelIssue {
                seq: None,
                field: "Print",
                message: "a previous sticker job is still awaiting its stored outcome".to_string(),
            }]);
        }
        if self.print_settings_path.is_none() {
            return Err(vec![LabelIssue {
                seq: None,
                field: "Settings",
                message: "sticker settings path has not been provided by the parent window".to_string(),
            }]);
        }
        if self.print_history_path.is_none() {
            return Err(vec![LabelIssue {
                seq: None,
                field: "Print history",
                message: "print-history path has not been provided by the parent window".to_string(),
            }]);
        }

        let settings = self
            .sticker_setup
            .build_settings(&self.sticker_settings, cx)
            .map_err(|issue| vec![issue])?;
        let Some(target) = settings.selected_target().cloned() else {
            return Err(vec![LabelIssue {
                seq: None,
                field: "Target",
                message: "select or add a named printer target first".to_string(),
            }]);
        };
        let copies_override = self
            .sticker_setup
            .copies_override(cx)
            .map_err(|issue| vec![issue])?;
        let lines = self.selected_sticker_lines(cx);
        if lines.is_empty() {
            return Err(vec![LabelIssue {
                seq: None,
                field: "Selection",
                message: "select at least one row with a positive Stickers count".to_string(),
            }]);
        }

        let input = StickerBatchInput {
            lines: lines.clone(),
            copies_override,
            today_date: Some(today_day_first()),
        };
        let job = build_label_job(&settings, &input)?;
        if job.label_count == 0 {
            return Err(vec![LabelIssue {
                seq: None,
                field: "Stickers",
                message: "the selected rows produce no labels; enter a positive sticker count"
                    .to_string(),
            }]);
        }

        // Render and validate first, then save the exact settings snapshot. The
        // audit insert happens only after this succeeds.
        if let Some(path) = self.print_settings_path.clone() {
            save_settings(&path, &settings).map_err(|error| {
                vec![LabelIssue {
                    seq: None,
                    field: "Settings",
                    message: format!("could not save settings atomically: {error}"),
                }]
            })?;
        }
        self.sticker_settings = settings.clone();

        let target_snapshot =
            serde_json::to_string(&target).unwrap_or_else(|_| "unserializable target".to_string());
        let settings_snapshot =
            serde_json::to_string(&settings).unwrap_or_else(|_| "unserializable settings".to_string());

        Ok(PendingStickerPrint {
            job,
            settings,
            target,
            target_snapshot,
            settings_snapshot,
            lines,
        })
    }

    pub(super) fn request_send_stickers(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        let pending = match self.prepare_sticker_print(cx) {
            Ok(pending) => pending,
            Err(issues) => {
                let message = issues
                    .iter()
                    .map(|issue| issue.to_string())
                    .collect::<Vec<_>>()
                    .join("; ");
                self.sticker_print_error = Some(message.clone());
                self.status = format!("Sticker batch not sent: {message}. Nothing was printed and no audit row was written.");
                self.status_kind = StatusKind::Error;
                cx.notify();
                return;
            }
        };

        if pending.job.label_count > 100 && !confirmed {
            self.sticker_confirm_total = Some(pending.job.label_count);
            self.sticker_print_error = None;
            self.status = format!(
                "{} labels requested. More than 100 needs a second confirmation. Review the preview and press Confirm print; nothing has been sent.",
                pending.job.label_count
            );
            self.status_kind = StatusKind::Warning;
            cx.notify();
            return;
        }

        self.sticker_confirm_total = None;
        self.dispatch_sticker_print(pending, cx);
    }

    fn dispatch_sticker_print(&mut self, pending: PendingStickerPrint, cx: &mut Context<Self>) {
        let Some(path) = self.print_history_path.clone() else {
            self.sticker_print_error =
                Some("Print-history path has not been provided by the parent window.".to_string());
            self.status = "Sticker batch not sent: no print-history path. Nothing was printed and no audit row was written.".to_string();
            self.status_kind = StatusKind::Error;
            cx.notify();
            return;
        };

        // Explicit print action is the only place this separate local database
        // is opened. The connection stays on the UI/session thread.
        let mut store = match PrintHistoryStore::open(&path) {
            Ok(store) => store,
            Err(error) => {
                self.sticker_print_error = Some(error.to_string());
                self.status = format!("Sticker batch not sent: could not open print history ({error}). Nothing was printed and no audit row was written.");
                self.status_kind = StatusKind::Error;
                cx.notify();
                return;
            }
        };

        let job_id = Uuid::new_v4();
        let attempt = PrintJobAttempt {
            job_id,
            working_document_id: self.document_id,
            saved_revision: (self.typed_revision > 0).then_some(self.typed_revision),
            target_snapshot: pending.target_snapshot.clone(),
            settings_snapshot: pending.settings_snapshot.clone(),
            command_bytes: pending.job.tspl.clone(),
            lines: audit_lines(&pending),
        };

        // Audit begin is synchronous on the UI/session owner and must succeed
        // before any bytes can leave the process.
        if let Err(error) = store.begin_job(attempt) {
            self.sticker_print_error = Some(error.to_string());
            self.status = format!("Sticker batch not sent: print-history insert failed ({error}). Nothing was printed.");
            self.status_kind = StatusKind::Error;
            cx.notify();
            return;
        }

        let job_name = format!("Jainam stickers {}", &job_id.to_string()[..8]);
        let target = pending.target.clone();
        let bytes = pending.job.tspl.clone();
        let label_count = pending.job.label_count;
        let transport_task = cx.background_executor().spawn(async move {
            submit_tspl(&target, &job_name, &bytes, Duration::from_secs(20))
        });

        self.print_history = Some(store);
        self.active_print_job = Some(job_id);
        self.sticker_print_error = None;
        self.status = format!(
            "Validated and rendered {label_count} label(s); audit attempt stored as {job_id}. Sending immutable TSPL bytes off the UI thread. Acceptance will mean spool/socket submission, not a physical print."
        );
        self.status_kind = StatusKind::Info;

        cx.spawn(async move |weak, cx| {
            let result = transport_task.await;
            weak.update(cx, |this, cx| {
                this.finish_sticker_print(job_id, result, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish_sticker_print(
        &mut self,
        job_id: Uuid,
        result: Result<SubmissionReceipt, PrintError>,
        cx: &mut Context<Self>,
    ) {
        if self.active_print_job != Some(job_id) {
            return;
        }
        self.active_print_job = None;
        let short_id = &job_id.to_string()[..8];

        let (outcome, status, kind) = match result {
            Ok(receipt) => (
                PrintJobOutcome::Submitted {
                    transport_job_id: Some(receipt.job_name.clone()),
                },
                format!(
                    "Submitted {}/{} byte(s) to {}. Print history {short_id} is recorded as submitted. Spool/socket acceptance is not proof of a physical print.",
                    receipt.accepted_bytes, receipt.byte_count, receipt.target
                ),
                StatusKind::Info,
            ),
            Err(error) => (
                PrintJobOutcome::Failed {
                    message: truncate_message(&format!("{}: {}", error.kind.label(), error.message)),
                },
                format!(
                    "Sticker job failed: {error}. Print history {short_id} records a failed attempt. If bytes had already reached the spool/socket the physical outcome is unknown. It was not retried automatically."
                ),
                StatusKind::Error,
            ),
        };

        if let Some(mut store) = self.print_history.take() {
            if let Err(error) = store.finish_job(job_id, outcome) {
                self.sticker_print_error = Some(error.to_string());
                self.status = format!(
                    "The sticker job finished but its history could not be updated ({error}). The stored attempt remains outcome unknown; do not assume the label printed. There is no automatic retry."
                );
                self.status_kind = StatusKind::Error;
                cx.notify();
                return;
            }
        } else {
            self.status = format!(
                "The sticker job finished but the print-history connection was unavailable. Job {short_id} remains outcome unknown; it was not retried."
            );
            self.status_kind = StatusKind::Error;
            cx.notify();
            return;
        }

        self.status = status;
        self.status_kind = kind;
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Setup / preview rendering
    // -----------------------------------------------------------------------

    fn panel_button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        action: ButtonAction,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let (bg, fg, border) = if primary {
            (theme::accent(), theme::white(), theme::accent())
        } else {
            (theme::panel(), theme::ink_soft(), theme::border())
        };
        div()
            .id(id.into())
            .h(px(24.))
            .px_2()
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_size(px(10.))
            .cursor_pointer()
            .hover(|this| this.opacity(0.88))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.handle_button(action, window, cx);
            }))
            .child(label)
    }

    pub(super) fn render_sticker_panel(&self, cx: &mut Context<Self>) -> Div {
        let selected_name = self
            .sticker_settings
            .selected_target_id
            .as_deref()
            .and_then(|id| self.sticker_settings.target_by_id(id))
            .map(|target| target.name.clone())
            .unwrap_or_else(|| "No target selected".to_string());
        let selected_labels = self
            .sticker_selected
            .iter()
            .filter_map(|seq| self.lines.iter().find(|line| line.seq == *seq))
            .filter_map(|line| sticker_count(&line.stickers))
            .sum::<u32>();

        let mut targets = div().flex().flex_col().gap_1();
        for (index, target) in self.sticker_settings.targets.iter().enumerate() {
            let selected = self.sticker_settings.selected_target_id.as_deref() == Some(target.id.as_str());
            let description = match &target.target {
                PrinterTarget::OsQueue(queue) => format!("OS queue · {queue}"),
                PrinterTarget::RawTcp { host, port } => format!("Raw TCP · {host}:{port}"),
            };
            targets = targets.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if selected { theme::accent_soft() } else { theme::panel_alt() })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(target.name.clone()))
                            .child(div().text_size(px(9.5)).text_color(theme::ink_muted()).child(description)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(self.panel_button(
                                format!("use-target-{index}"),
                                if selected { "Selected" } else { "Use" },
                                ButtonAction::SelectTarget(index),
                                false,
                                cx,
                            ))
                            .child(self.panel_button(
                                format!("remove-target-{index}"),
                                "Remove",
                                ButtonAction::RemoveTarget(index),
                                false,
                                cx,
                            )),
                    ),
            );
        }

        let mut queues = div().flex().flex_col().gap_1();
        if self.sticker_queue_loading {
            queues = queues.child(text_note("Listing installed OS queues…"));
        } else if let Some(error) = &self.sticker_queue_error {
            queues = queues.child(text_note(format!("Queue listing unavailable: {error}").as_str()));
        } else if self.sticker_queues.is_empty() {
            queues = queues.child(text_note("No queue list loaded yet; enter a queue name manually."));
        } else {
            for (index, queue) in self.sticker_queues.iter().enumerate() {
                queues = queues.child(
                    div()
                        .id(SharedString::from(format!("queue-{index}")))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(theme::panel_alt())
                        .cursor_pointer()
                        .hover(|this| this.bg(theme::accent_soft()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.use_os_queue(index, cx);
                        }))
                        .child(queue.clone()),
                );
            }
        }

        let target_section = setup_panel()
            .child(section_heading("Printer targets · TSPL only"))
            .child(text_note(format!(
                "Selected: {selected_name}. TSC TE244 normally uses an installed OS queue (Windows RAW / Linux CUPS raw); a remote LAN printer uses raw host + port. Nothing is sent by setup."
            )))
            .child(targets)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(setup_field("Target name", self.sticker_setup.target_name.clone(), 150.))
                    .child(setup_field("OS queue · manual fallback", self.sticker_setup.os_queue.clone(), 190.))
                    .child(setup_field("LAN host / IP", self.sticker_setup.lan_host.clone(), 150.))
                    .child(setup_field("LAN port", self.sticker_setup.lan_port.clone(), 70.))
                    .child(self.panel_button("add-os-target", "Add OS queue target", ButtonAction::AddOsTarget, false, cx))
                    .child(self.panel_button("add-lan-target", "Add LAN target", ButtonAction::AddLanTarget, false, cx))
                    .child(self.panel_button("list-queues", if self.sticker_queue_loading { "Listing…" } else { "List OS queues" }, ButtonAction::ListQueues, false, cx)),
            )
            .child(queues);

        let layout_section = setup_panel()
            .child(section_heading("Stock & element layout · millimetres / dots"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(setup_field("Stock width mm", self.sticker_setup.width_mm.clone(), 90.))
                    .child(setup_field("Stock height mm", self.sticker_setup.height_mm.clone(), 90.))
                    .child(setup_field("Gap mm", self.sticker_setup.gap_mm.clone(), 70.))
                    .child(setup_field("DPI X", self.sticker_setup.dpi_x.clone(), 70.))
                    .child(setup_field("DPI Y", self.sticker_setup.dpi_y.clone(), 70.))
                    .child(setup_field("Direction", self.sticker_setup.direction.clone(), 70.))
                    .child(setup_field("Offset mm", self.sticker_setup.offset_mm.clone(), 70.)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(setup_field("Name X", self.sticker_setup.name_x.clone(), 70.))
                    .child(setup_field("Name Y", self.sticker_setup.name_y.clone(), 70.))
                    .child(setup_field("Price X", self.sticker_setup.price_x.clone(), 70.))
                    .child(setup_field("Price Y", self.sticker_setup.price_y.clone(), 70.))
                    .child(setup_field("Barcode X", self.sticker_setup.barcode_x.clone(), 70.))
                    .child(setup_field("Barcode Y", self.sticker_setup.barcode_y.clone(), 70.))
                    .child(setup_field("Code X", self.sticker_setup.code_x.clone(), 70.))
                    .child(setup_field("Code Y", self.sticker_setup.code_y.clone(), 70.))
                    .child(setup_field("Date X", self.sticker_setup.date_x.clone(), 70.))
                    .child(setup_field("Date Y", self.sticker_setup.date_y.clone(), 70.))
                    .child(setup_field("Size box X1", self.sticker_setup.size_x1.clone(), 80.))
                    .child(setup_field("Size box Y1", self.sticker_setup.size_y1.clone(), 80.))
                    .child(setup_field("Size box X2", self.sticker_setup.size_x2.clone(), 80.))
                    .child(setup_field("Size box Y2", self.sticker_setup.size_y2.clone(), 80.)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap_2()
                    .child(setup_field("Currency mark", self.sticker_setup.currency.clone(), 90.))
                    .child(setup_field("Blank Stickers fallback", self.sticker_setup.copies_override.clone(), 120.))
                    .child(self.panel_button(
                        "cycle-price-source",
                        format!("Price: {}", price_source_label(self.sticker_setup.price_source)),
                        ButtonAction::CyclePriceSource,
                        false,
                        cx,
                    ))
                    .child(self.panel_button(
                        "cycle-date-source",
                        format!("Date: {}", date_source_label(self.sticker_setup.date_source)),
                        ButtonAction::CycleDateSource,
                        false,
                        cx,
                    )),
            );

        let preview = self.render_sticker_preview(cx);
        let error = self.sticker_print_error.as_ref().map(|message| {
            div()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme::danger_soft())
                .text_size(px(10.))
                .text_color(theme::danger())
                .child(message.clone())
        });
        let confirm = self.sticker_confirm_total.map(|total| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(theme::warning_soft())
                .text_color(theme::warning())
                .text_size(px(10.5))
                .child(format!(
                    "{total} labels exceed 100. This second confirmation is required; the batch will be validated again before audit and send."
                ))
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(self.panel_button(
                            "confirm-sticker-print",
                            "Confirm print",
                            ButtonAction::ConfirmStickerPrint,
                            true,
                            cx,
                        ))
                        .child(self.panel_button(
                            "cancel-sticker-confirm",
                            "Cancel",
                            ButtonAction::CancelStickerConfirm,
                            false,
                            cx,
                        )),
                )
        });

        let sending = self.active_print_job.is_some();
        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::ink_muted())
                    .child(format!(
                        "Selected rows: {} · raw selected label total: {selected_labels} · hard cap 500 per job. No Stickers text is changed.",
                        self.sticker_selected.len()
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.panel_button(
                        "save-print-settings",
                        "Save setup",
                        ButtonAction::SavePrintSettings,
                        false,
                        cx,
                    ))
                    .child(self.panel_button(
                        "send-stickers",
                        if sending { "Sending…" } else { "Print selected stickers" },
                        ButtonAction::SendStickers,
                        true,
                        cx,
                    ))
                    .child(self.panel_button(
                        "close-print-settings",
                        "Close",
                        ButtonAction::CloseStickerPanel,
                        false,
                        cx,
                    )),
            );

        setup_panel()
            .h(px(420.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(section_heading("Print stickers"))
                            .child(chip("Explicit only · never auto-sends", theme::accent(), theme::accent_soft())),
                    )
                    .child(text_note("Price is printed exactly as entered; no GST math. Audit is local-only.")),
            )
            .children(error)
            .children(confirm)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(target_section)
                    .child(layout_section)
                    .child(preview),
            )
            .child(footer)
    }

    fn render_sticker_preview(&self, cx: &App) -> Div {
        let settings = match self
            .sticker_setup
            .build_settings(&self.sticker_settings, cx)
        {
            Ok(settings) => settings,
            Err(issue) => {
                return setup_panel()
                    .child(section_heading("Mock preview"))
                    .child(text_note(format!("Preview unavailable: {issue}").as_str()));
            }
        };
        let layout = &settings.layout;
        let sample = self.preview_sample(cx);
        let (printed_name, size) =
            split_uniform_size(&sample.item_name, &sample.group, &sample.custom_group);
        let price = match settings.price_source {
            PriceSource::Hidden => None,
            PriceSource::SellingPrice => preview_price(&sample.selling_price, &settings.currency_mark),
            PriceSource::Mrp => preview_price(&sample.mrp, &settings.currency_mark),
        };
        let date = match settings.date_source {
            DateSource::Hidden => None,
            DateSource::PurchaseBillDate => {
                (!sample.bill_date.trim().is_empty()).then(|| sample.bill_date.clone())
            }
            DateSource::Today => Some(today_day_first()),
        };

        let width_mm = layout.label_width_mm.max(1.0);
        let height_mm = layout.label_height_mm.max(1.0);
        let preview_width = 340.0_f32;
        let preview_height = ((preview_width as f64 * height_mm / width_mm) as f32).clamp(80.0, 230.0);
        let sx = preview_width as f64 / width_mm;
        let sy = preview_height as f64 / height_mm;

        let mut label = div()
            .relative()
            .w(px(preview_width))
            .h(px(preview_height))
            .bg(theme::white())
            .border_1()
            .border_color(theme::border())
            .overflow_hidden();
        label = label.child(
            div()
                .absolute()
                .left(px((layout.name.x_mm * sx) as f32))
                .top(px((layout.name.y_mm * sy) as f32))
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::ink())
                .child(printed_name),
        );
        if let Some(price) = price {
            label = label.child(
                div()
                    .absolute()
                    .left(px((layout.price.x_mm * sx) as f32))
                    .top(px((layout.price.y_mm * sy) as f32))
                    .text_size(px(10.))
                    .text_color(theme::ink())
                    .child(price),
            );
        }
        label = label.child(
            div()
                .absolute()
                .left(px((layout.barcode.x_mm * sx) as f32))
                .top(px((layout.barcode.y_mm * sy) as f32))
                .text_size(px(12.))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::ink())
                .child("▌▌▌▌▌▌▌▌▌▌▌▌▌▌▌▌▌▌"),
        );
        label = label.child(
            div()
                .absolute()
                .left(px((layout.code_text.x_mm * sx) as f32))
                .top(px((layout.code_text.y_mm * sy) as f32))
                .text_size(px(9.))
                .text_color(theme::ink_soft())
                .child(if sample.barcode.trim().is_empty() {
                    "Barcode missing".to_string()
                } else {
                    sample.barcode.clone()
                }),
        );
        if let Some(date) = date {
            label = label.child(
                div()
                    .absolute()
                    .left(px((layout.date.x_mm * sx) as f32))
                    .top(px((layout.date.y_mm * sy) as f32))
                    .text_size(px(8.5))
                    .text_color(theme::ink_muted())
                    .child(date),
            );
        }
        if !size.is_empty() {
            let box_width = ((layout.size_box.x2_mm - layout.size_box.x1_mm).max(0.0) * sx) as f32;
            let box_height = ((layout.size_box.y2_mm - layout.size_box.y1_mm).max(0.0) * sy) as f32;
            label = label.child(
                div()
                    .absolute()
                    .left(px((layout.size_box.x1_mm * sx) as f32))
                    .top(px((layout.size_box.y1_mm * sy) as f32))
                    .w(px(box_width))
                    .h(px(box_height))
                    .border_1()
                    .border_color(theme::ink())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.))
                    .font_weight(FontWeight::BOLD)
                    .child(size),
            );
        }

        setup_panel()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(section_heading("Mock preview · sample only"))
                    .child(text_note(format!(
                        "{} x {} mm · {} x {} dots · not a printer proof",
                        format_mm(layout.label_width_mm),
                        format_mm(layout.label_height_mm),
                        label_preview_dots(layout, true),
                        label_preview_dots(layout, false),
                    ))),
            )
            .child(label)
    }

    fn preview_sample(&self, cx: &App) -> StickerLineSnapshot {
        let bill_date = self.supplier.bill_date.read(cx).content().to_string();
        self.lines
            .iter()
            .find(|line| self.sticker_selected.contains(&line.seq))
            .or_else(|| self.lines.first())
            .map(|line| StickerLineSnapshot {
                seq: line.seq,
                item_name: line.item_name.clone(),
                group: line.group.clone(),
                custom_group: line.custom_group.clone(),
                barcode: line.barcode.clone(),
                selling_price: line.selling_price.clone(),
                mrp: line.mrp.clone(),
                bill_date: bill_date.clone(),
                stickers: sticker_count(&line.stickers),
            })
            .unwrap_or_else(|| StickerLineSnapshot {
                seq: 0,
                item_name: "Sample Uniform 32".to_string(),
                group: "Uniforms".to_string(),
                custom_group: String::new(),
                barcode: "J100000".to_string(),
                selling_price: "199.00".to_string(),
                mrp: "249.00".to_string(),
                bill_date: "01/01/2026".to_string(),
                stickers: Some(1),
            })
    }
}

fn setup_panel() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border())
}

fn section_heading(text: impl Into<SharedString>) -> Div {
    let text: SharedString = text.into();
    div()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::ink())
        .child(text)
}

fn text_note(text: &str) -> Div {
    div()
        .text_size(px(9.5))
        .text_color(theme::ink_muted())
        .child(text.to_string())
}

fn setup_field(label: &'static str, input: Entity<TextInput>, width: f32) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .w(px(width))
        .child(
            div()
                .text_size(px(9.))
                .text_color(theme::ink_muted())
                .child(label),
        )
        .child(input)
}

fn price_source_label(source: PriceSource) -> &'static str {
    match source {
        PriceSource::SellingPrice => "Selling price",
        PriceSource::Mrp => "MRP",
        PriceSource::Hidden => "Hidden",
    }
}

fn price_source_key(source: PriceSource) -> &'static str {
    match source {
        PriceSource::SellingPrice => "selling_price",
        PriceSource::Mrp => "mrp",
        PriceSource::Hidden => "hidden",
    }
}

fn date_source_label(source: DateSource) -> &'static str {
    match source {
        DateSource::PurchaseBillDate => "Purchase bill date",
        DateSource::Today => "Today",
        DateSource::Hidden => "Hidden",
    }
}

fn preview_price(text: &str, currency: &str) -> Option<String> {
    if text.trim().is_empty() {
        return Some(format!("{currency}—"));
    }
    match validate_price_text(text) {
        Ok(_) => Some(format!("{currency}{}", text.trim())),
        Err(_) => Some(format!("{currency}invalid")),
    }
}

fn audit_lines(pending: &PendingStickerPrint) -> Vec<PrintJobLineSnapshot> {
    pending
        .job
        .labels
        .iter()
        .map(|label| {
            let snapshot = pending.lines.iter().find(|line| line.seq == label.seq);
            PrintJobLineSnapshot {
                sequence: label.seq.min(u64::from(u32::MAX)) as u32,
                item_name: label.item_name.clone(),
                group_name: snapshot.map(|line| line.group.clone()).unwrap_or_default(),
                barcode: label.barcode.clone(),
                price_source: price_source_key(pending.settings.price_source).to_string(),
                price_text: label.price.clone().unwrap_or_default(),
                date_text: label.date.clone(),
                copies: label.copies,
            }
        })
        .collect()
}

fn truncate_message(message: &str) -> String {
    const LIMIT: usize = 500;
    if message.chars().count() <= LIMIT {
        return message.to_string();
    }
    let mut truncated: String = message.chars().take(LIMIT).collect();
    truncated.push('…');
    truncated
}

fn label_preview_dots(layout: &jainam_inventory::printing::StickerLayout, horizontal: bool) -> u32 {
    let (mm, dpi) = if horizontal {
        (layout.label_width_mm, layout.dpi_x)
    } else {
        (layout.label_height_mm, layout.dpi_y)
    };
    ((mm * f64::from(dpi) / 25.4).round() as u32).max(0)
}

// The preview uses the same geometry path as the model, so it is intentionally
// a plain helper and not a second printer renderer.
#[allow(dead_code)]
fn _preview_geometry(layout: &jainam_inventory::printing::StickerLayout) -> Option<LabelGeometry> {
    layout.geometry().ok()
}

/// Day-first local date text for `DateSource::Today`. Uses the system clock and
/// a civil-from-Unix-days conversion; no locale or timezone library is added.
fn today_day_first() -> String {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| (duration.as_secs() / 86_400) as i64)
        .unwrap_or(0);
    let (year, month, day) = civil_from_days(days);
    format!("{day:02}/{month:02}/{year:04}")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_source_cycle_and_keys_are_stable() {
        assert_eq!(price_source_key(PriceSource::SellingPrice), "selling_price");
        assert_eq!(price_source_key(PriceSource::Mrp), "mrp");
        assert_eq!(price_source_key(PriceSource::Hidden), "hidden");
        assert_eq!(price_source_label(PriceSource::SellingPrice), "Selling price");
    }

    #[test]
    fn date_source_labels_are_explicit() {
        assert_eq!(date_source_label(DateSource::PurchaseBillDate), "Purchase bill date");
        assert_eq!(date_source_label(DateSource::Today), "Today");
        assert_eq!(date_source_label(DateSource::Hidden), "Hidden");
    }

    #[test]
    fn preview_price_keeps_entered_text_and_marks_invalid() {
        assert_eq!(
            preview_price("005.00", "Rs."),
            Some("Rs.005.00".to_string())
        );
        assert_eq!(preview_price("", "Rs."), Some("Rs.—".to_string()));
        assert_eq!(preview_price("1.2.3", "Rs."), Some("Rs.invalid".to_string()));
    }

    #[test]
    fn civil_date_conversion_matches_known_epochs() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
    }

    #[test]
    fn failure_message_is_bounded() {
        let long = "x".repeat(2_000);
        let truncated = truncate_message(&long);
        assert_eq!(truncated.chars().count(), 501);
        assert!(truncated.ends_with('…'));
    }
}
