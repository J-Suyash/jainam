//! Top-level application shell hosting the book's pages.
//!
//! The shell owns the top-level views — "Purchase entry", "Sale entry",
//! "History", "Ledger", "Stock", "Item search" and three draft-only adjustment
//! workspaces — and renders exactly one
//! page at a time. Navigation is
//! available both from the compact top tab strip and the app-level left
//! sidebar; both call the same [`AppShell::activate_page`] path. The sidebar
//! slides in from the left edge (or stays pinned with the ☰ toggle), matching
//! the purchase page's original rail, and carries the purchase-only Sync/Server
//! switches when the Purchase entry page is active.
//!
//! The purchase and sale pages are the real [`PurchaseEntryView`] and
//! [`SaleEntryView`] entities, each built with its own stores and kept alive
//! across view switches so its draft session survives. History and Stock are
//! the real [`HistoryView`] and [`StockView`] read-only entities; activating
//! either refreshes it, and a History row click switches to the owning entry
//! page and asks it to load the document.
//!
//! Both navigation surfaces are deliberately mouse-only: they register no key
//! bindings and no focus stops, so they can never shadow a page key map or take
//! focus from a field. The window title names the active page.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AnyElement, ClickEvent, Context, Div, Entity, FontWeight, MouseMoveEvent, Render, SharedString,
    Stateful, Window, div, prelude::*, px,
};
use jainam_inventory::storage::{HistoryDocumentKind, LocalStore};
use jainam_inventory::ui_drafts::DraftStore;
use uuid::Uuid;

use super::credit_notes::CreditNotesView;
use super::history_view::HistoryView;
use super::icons::icon;
use super::item_search::ItemSearchView;
use super::ledger_view::LedgerView;
use super::purchase_entry::PurchaseEntryView;
use super::return_entry::{DraftKind, LookupReader, ReturnEntryView};
use super::sale_entry::SaleEntryView;
use super::stock_view::StockView;
use super::theme;
use gpui::rgb;

/// The retained top-level pages of the book, in tab-strip order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellPage {
    PurchaseEntry,
    SaleEntry,
    PurchaseReturn,
    SalesReturn,
    CreditNotes,
    History,
    Ledger,
    Stock,
    ItemSearch,
}

impl ShellPage {
    /// Every page in tab-strip order.
    const ALL: [ShellPage; 9] = [
        ShellPage::PurchaseEntry,
        ShellPage::SaleEntry,
        ShellPage::Stock,
        ShellPage::ItemSearch,
        ShellPage::History,
        ShellPage::Ledger,
        ShellPage::PurchaseReturn,
        ShellPage::SalesReturn,
        ShellPage::CreditNotes,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::PurchaseEntry => "Purchases",
            Self::SaleEntry => "Sales POS",
            Self::PurchaseReturn => "Purchase / debit return",
            Self::SalesReturn => "Sales / credit return",
            Self::CreditNotes => "Credit notes",
            Self::History => "History",
            Self::Ledger => "Ledger",
            Self::Stock => "Stock",
            Self::ItemSearch => "Item search",
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::PurchaseEntry => "purchase",
            Self::SaleEntry => "sale",
            Self::Stock => "stock",
            Self::ItemSearch => "search",
            Self::Ledger => "ledger",
            Self::History => "history",
            Self::PurchaseReturn => "send",
            Self::SalesReturn => "return",
            Self::CreditNotes => "credit",
        }
    }

    /// Stable element id for the tab button.
    fn element_id(self) -> &'static str {
        match self {
            Self::PurchaseEntry => "shell-tab-purchase",
            Self::SaleEntry => "shell-tab-sale",
            Self::PurchaseReturn => "shell-tab-purchase-return",
            Self::SalesReturn => "shell-tab-sales-return",
            Self::CreditNotes => "shell-tab-credit-notes",
            Self::History => "shell-tab-history",
            Self::Ledger => "shell-tab-ledger",
            Self::Stock => "shell-tab-stock",
            Self::ItemSearch => "shell-tab-item-search",
        }
    }

    /// Window title naming the active page.
    fn window_title(self) -> &'static str {
        match self {
            Self::PurchaseEntry => "Jainam Book House — Purchase entry",
            Self::SaleEntry => "Jainam Book House — Sale entry",
            Self::PurchaseReturn => {
                "Jainam Book House — Purchase return / supplier debit return (draft)"
            }
            Self::SalesReturn => {
                "Jainam Book House — Sales return / customer credit return (draft)"
            }
            Self::CreditNotes => "Jainam Book House — Credit notes (draft only)",
            Self::History => "Jainam Book House — History",
            Self::Ledger => "Jainam Book House — Ledger",
            Self::Stock => "Jainam Book House — Stock",
            Self::ItemSearch => "Jainam Book House — Item search",
        }
    }
}

/// Root view hosting the top-level page tabs and the active page.
pub struct AppShell {
    /// Page currently filling the content area below the tab strip. The
    /// purchase page is the default so a plain start behaves as in v1.0.0.
    active_page: ShellPage,
    /// The purchase page entity, built once and kept alive across tab switches.
    purchase: Entity<PurchaseEntryView>,
    /// The sale page entity, built once with its own inventory connection and
    /// sale draft store.
    sale: Entity<SaleEntryView>,
    /// Separate retained raw sessions; shared lookup has no editor/command handle.
    purchase_return: Entity<ReturnEntryView>,
    sales_return: Entity<ReturnEntryView>,
    credit_notes: Entity<CreditNotesView>,
    /// Read-only combined history page. It owns its own inventory connection;
    /// the history-tab CRUD needs `&mut LocalStore`, so a private connection is
    /// cleaner than sharing the entry pages' stores.
    history: Entity<HistoryView>,
    /// Read-only combined party ledger with its own inventory connection.
    ledger: Entity<LedgerView>,
    /// Read-only stock page with its own inventory connection.
    stock: Entity<StockView>,
    /// Read-only global item search page with its own inventory connection.
    item_search: Entity<ItemSearchView>,
    /// Whether each page's one-time install has run. Each must run exactly once.
    purchase_installed: bool,
    sale_installed: bool,
    adjustment_drafts_installed: bool,
    history_installed: bool,
    stock_installed: bool,
    item_search_installed: bool,
    /// Whether the shell-owned sliding sidebar is currently rendered. Hover near
    /// the left edge opens it; moving into the content closes it unless pinned.
    sidebar_open: bool,
    /// Explicit pin from the ☰ toggle. When pinned the sidebar stays open
    /// regardless of cursor position.
    sidebar_pinned: bool,
}

impl AppShell {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        build_note: String,
        database_path: PathBuf,
        local_store: Option<LocalStore>,
        draft_store: Option<DraftStore>,
        sale_build_note: String,
        sale_local_store: Option<LocalStore>,
        sale_draft_store: Option<DraftStore>,
        history_local_store: Option<LocalStore>,
        stock_local_store: Option<LocalStore>,
        item_search_local_store: Option<LocalStore>,
        ledger_local_store: Option<LocalStore>,
        adjustment_lookup_store: Option<LocalStore>,
        adjustment_draft_store: Option<DraftStore>,
        adjustment_drafts_status: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let purchase = cx.new(|cx| {
            PurchaseEntryView::new(
                build_note,
                database_path.clone(),
                local_store,
                draft_store,
                cx,
            )
        });
        let sale = cx.new(|cx| {
            SaleEntryView::new(
                sale_build_note,
                database_path,
                sale_local_store,
                sale_draft_store,
                cx,
            )
        });
        let history = cx.new(|cx| HistoryView::new(history_local_store, cx));
        let stock = cx.new(|cx| StockView::new(stock_local_store, cx));
        let item_search = cx.new(|cx| ItemSearchView::new(item_search_local_store, cx));
        let ledger = cx.new(|cx| LedgerView::new(ledger_local_store, cx));
        // Reuse the existing UI-draft file with isolated keys. No existing
        // editor's connection, constructor or raw session is transferred.
        let drafts = adjustment_draft_store.map(|store| Rc::new(RefCell::new(store)));
        let reader = LookupReader::new(adjustment_lookup_store);
        let purchase_return = cx.new(|cx| {
            ReturnEntryView::new(
                DraftKind::PurchaseReturn,
                drafts.clone(),
                adjustment_drafts_status.clone(),
                reader.clone(),
                cx,
            )
        });
        let sales_return = cx.new(|cx| {
            ReturnEntryView::new(
                DraftKind::SalesReturn,
                drafts.clone(),
                adjustment_drafts_status.clone(),
                reader.clone(),
                cx,
            )
        });
        let credit_notes =
            cx.new(|cx| CreditNotesView::new(drafts, adjustment_drafts_status, reader, cx));
        Self {
            active_page: ShellPage::PurchaseEntry,
            purchase,
            sale,
            purchase_return,
            sales_return,
            credit_notes,
            history,
            ledger,
            stock,
            item_search,
            purchase_installed: false,
            sale_installed: false,
            adjustment_drafts_installed: false,
            history_installed: false,
            stock_installed: false,
            item_search_installed: false,
            sidebar_open: false,
            sidebar_pinned: false,
        }
    }

    /// Run each page's one-time install (draft restore + observers). Called from
    /// `main` after the window opens; later calls are no-ops.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        if !self.purchase_installed {
            self.purchase_installed = true;
            self.purchase.update(cx, |view, cx| view.install(cx));
        }
        if !self.sale_installed {
            self.sale_installed = true;
            self.sale.update(cx, |view, cx| view.install(cx));
        }
        if !self.adjustment_drafts_installed {
            self.adjustment_drafts_installed = true;
            self.purchase_return.update(cx, |view, cx| view.install(cx));
            self.sales_return.update(cx, |view, cx| view.install(cx));
            self.credit_notes.update(cx, |view, cx| view.install(cx));
        }
        if !self.history_installed {
            self.history_installed = true;
            self.history.update(cx, |view, cx| view.install(cx));
            // The History page cannot switch shell pages itself; hand it a
            // weak shell handle so a row click can activate the owning page and
            // load the document without creating an entity cycle.
            let shell = cx.weak_entity();
            self.history.update(cx, |view, _cx| {
                view.set_open_document_handler(Rc::new(move |kind, document_id, window, cx| {
                    shell
                        .update(cx, |shell, cx| {
                            shell.open_history_document(kind, document_id, window, cx);
                        })
                        .ok();
                }));
            });
            let shell = cx.weak_entity();
            self.history.update(cx, |view, _cx| {
                view.set_adjustment_handler(Rc::new(
                    move |kind, document_id, completed_revision, window, cx| {
                        shell
                            .update(cx, |shell, cx| {
                                shell.prepare_history_adjustment(
                                    kind,
                                    document_id,
                                    completed_revision,
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    },
                ));
            });
        }
        if !self.stock_installed {
            self.stock_installed = true;
            self.stock.update(cx, |view, cx| view.install(cx));
            // Like History, Stock cannot switch pages itself; a row click opens
            // the document that posted the item's latest stock movement.
            let shell = cx.weak_entity();
            self.stock.update(cx, |view, _cx| {
                view.set_open_document_handler(Rc::new(move |kind, document_id, window, cx| {
                    shell
                        .update(cx, |shell, cx| {
                            shell.open_history_document(kind, document_id, window, cx);
                        })
                        .ok();
                }));
            });
        }
        if !self.item_search_installed {
            self.item_search_installed = true;
            self.item_search.update(cx, |view, cx| view.install(cx));
            let shell = cx.weak_entity();
            self.item_search.update(cx, |view, _cx| {
                view.set_open_document_handler(Rc::new(move |kind, document_id, window, cx| {
                    shell
                        .update(cx, |shell, cx| {
                            shell.open_history_document(kind, document_id, window, cx);
                        })
                        .ok();
                }));
            });
        }
    }

    /// Focus the active page's first field. Called on startup and whenever a
    /// page tab is activated.
    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_page {
            ShellPage::PurchaseEntry => {
                self.purchase
                    .update(cx, |view, cx| view.refresh_today_defaults(cx));
                self.purchase
                    .update(cx, |view, cx| view.show_entry_page(window, cx));
            }
            ShellPage::SaleEntry => {
                self.sale
                    .update(cx, |view, cx| view.refresh_today_defaults(cx));
                self.sale
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::PurchaseReturn => {
                self.purchase_return
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::SalesReturn => {
                self.sales_return
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::CreditNotes => {
                self.credit_notes
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::History => {
                self.history
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::Ledger => {
                self.ledger
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::Stock => {
                self.stock
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::ItemSearch => {
                self.item_search
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
        }
    }

    /// Switch the rendered page. Returning to a page re-focuses its first field;
    /// leaving it blurs whatever held focus so no keystrokes land in a page that
    /// is no longer mounted. History and Stock also re-query on activation, so
    /// newly completed bills and stock movements appear.
    fn activate_page(&mut self, page: ShellPage, window: &mut Window, cx: &mut Context<Self>) {
        if page == self.active_page {
            // Clicking the already-active Purchase tab still returns from the
            // purchase page's Sync/Server panels to the entry workspace, and a
            // repeated activation rolls an untouched auto bill date forward.
            match page {
                ShellPage::PurchaseEntry => {
                    self.purchase
                        .update(cx, |view, cx| view.refresh_today_defaults(cx));
                    self.purchase
                        .update(cx, |view, cx| view.show_entry_page(window, cx));
                }
                ShellPage::SaleEntry => {
                    self.sale
                        .update(cx, |view, cx| view.refresh_today_defaults(cx));
                    self.sale
                        .update(cx, |view, cx| view.focus_initial(window, cx));
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        self.active_page = page;
        window.set_window_title(page.window_title());
        match page {
            ShellPage::PurchaseEntry => {
                self.purchase
                    .update(cx, |view, cx| view.refresh_today_defaults(cx));
                self.purchase
                    .update(cx, |view, cx| view.show_entry_page(window, cx));
            }
            ShellPage::SaleEntry => {
                self.sale
                    .update(cx, |view, cx| view.refresh_today_defaults(cx));
                self.sale
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::PurchaseReturn => {
                self.purchase_return.update(cx, |view, cx| {
                    view.refresh_on_activate(cx);
                    view.focus_initial(window, cx);
                });
            }
            ShellPage::SalesReturn => {
                self.sales_return.update(cx, |view, cx| {
                    view.refresh_on_activate(cx);
                    view.focus_initial(window, cx);
                });
            }
            ShellPage::CreditNotes => {
                self.credit_notes.update(cx, |view, cx| {
                    view.refresh_on_activate(cx);
                    view.focus_initial(window, cx);
                });
            }
            ShellPage::History => {
                self.history
                    .update(cx, |view, cx| view.refresh_on_activate(cx));
                self.history
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::Ledger => {
                self.ledger.update(cx, |view, cx| view.refresh(cx));
                self.ledger
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::Stock => {
                self.stock
                    .update(cx, |view, cx| view.refresh_on_activate(cx));
                self.stock
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
            ShellPage::ItemSearch => {
                self.item_search
                    .update(cx, |view, cx| view.refresh_on_activate(cx));
                self.item_search
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
        }
        cx.notify();
    }

    /// Open a document from the History row click: activate the owning page,
    /// load the document through the page's public helper, then focus it. The
    /// entry pages guard their own unsaved working draft, so this never
    /// silently discards unposted work.
    fn open_history_document(
        &mut self,
        kind: HistoryDocumentKind,
        document_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            HistoryDocumentKind::Purchase => {
                self.active_page = ShellPage::PurchaseEntry;
                window.set_window_title(ShellPage::PurchaseEntry.window_title());
                self.purchase.update(cx, |view, cx| {
                    view.open_document_from_history(document_id, cx);
                });
                self.purchase
                    .update(cx, |view, cx| view.show_entry_page(window, cx));
            }
            HistoryDocumentKind::Sale => {
                self.active_page = ShellPage::SaleEntry;
                window.set_window_title(ShellPage::SaleEntry.window_title());
                self.sale.update(cx, |view, cx| {
                    view.open_document_from_history(document_id, cx);
                });
                self.sale
                    .update(cx, |view, cx| view.focus_initial(window, cx));
            }
        }
        cx.notify();
    }

    fn prepare_history_adjustment(
        &mut self,
        kind: DraftKind,
        document_id: Uuid,
        completed_revision: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = match kind {
            DraftKind::PurchaseReturn => {
                self.purchase_return.update(cx, |view, cx| {
                    view.select_history_source(document_id, completed_revision, cx)
                });
                ShellPage::PurchaseReturn
            }
            DraftKind::SalesReturn => {
                self.sales_return.update(cx, |view, cx| {
                    view.select_history_source(document_id, completed_revision, cx)
                });
                ShellPage::SalesReturn
            }
            DraftKind::CustomerCredit => {
                self.credit_notes.update(cx, |view, cx| {
                    view.prepare_from_history(document_id, completed_revision, cx)
                });
                ShellPage::CreditNotes
            }
        };
        self.activate_page(page, window, cx);
    }

    /// Mouse-only page tabs: no focus stops and no key bindings, so the strip
    /// can never take focus from a purchase field or shadow the bill-entry key
    /// map. The ☰ pin toggle shares the same rules and sits at the right edge.
    fn render_tab_strip(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let compact = window.viewport_size().width < px(1260.);
        let active = self.active_page;
        let mut tabs = div().flex().flex_row().items_center().gap_1();
        for page in ShellPage::ALL {
            tabs = tabs.child(self.render_tab(page, page == active, compact, cx));
        }
        div()
            .flex_none()
            .h(px(52.))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_3()
            .gap_3()
            .bg(rgb(theme::NAV))
            .child(self.render_pin_toggle(cx))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pr_3()
                    .border_r_1()
                    .border_color(rgb(theme::NAV_HOVER))
                    .child(icon("book", 25., rgb(theme::MINT)))
                    .when(!compact, |brand| {
                        brand.child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme::white())
                                .child("Jainam Book House"),
                        )
                    }),
            )
            .child(
                div()
                    .id("shell-page-tabs-scroll")
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .child(tabs),
            )
    }

    fn render_tab(
        &self,
        page: ShellPage,
        active: bool,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let color = if active {
            theme::ink()
        } else {
            rgb(theme::NAV_INK)
        };
        div()
            .id(SharedString::from(page.element_id()))
            .flex_none()
            .whitespace_nowrap()
            .h(px(32.))
            .gap_1()
            .flex()
            .items_center()
            .px_2()
            .rounded_md()
            .bg(rgb(if active { theme::MINT } else { theme::NAV }))
            .text_size(px(13.))
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(color)
            .cursor_pointer()
            .when(!active, |this| this.hover(|s| s.bg(rgb(theme::NAV_HOVER))))
            .on_click(cx.listener(move |shell, _: &ClickEvent, window, cx| {
                shell.activate_page(page, window, cx);
            }))
            .child(icon(page.symbol(), 16., color))
            .child(match page {
                ShellPage::PurchaseReturn if compact => "Debit return",
                ShellPage::SalesReturn if compact => "Credit return",
                _ => page.label(),
            })
    }

    /// Mouse-only ☰ pin toggle. No focus stop and no key binding, matching every
    /// other shell control; clicking pins the sliding sidebar open (or unpins).
    fn render_pin_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let pinned = self.sidebar_pinned;
        div()
            .id("shell-sidebar-toggle")
            .flex_none()
            .h(px(32.))
            .flex()
            .items_center()
            .px_2()
            .rounded_md()
            .when(pinned, |s| s.bg(rgb(theme::NAV_HOVER)))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::NAV_HOVER)))
            .on_click(cx.listener(|shell, _: &ClickEvent, _window, cx| {
                shell.sidebar_pinned = !shell.sidebar_pinned;
                shell.sidebar_open = shell.sidebar_pinned;
                cx.notify();
            }))
            .child(icon("menu", 18., theme::white()))
    }

    /// Slide the sidebar out when the cursor reaches the left edge and hide it
    /// once the cursor travels into the content area. The hysteresis band past
    /// the sidebar width keeps the rail from flickering at the boundary, and an
    /// explicit pin (☰ toggle) overrides hover handling entirely. This mirrors
    /// the purchase page's original rail exactly.
    fn on_mouse_move(&mut self, _: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        const SIDEBAR_EDGE_REVEAL_PX: f32 = 10.0;
        const SIDEBAR_WIDTH_PX: f32 = 232.0;
        const SIDEBAR_HYSTERESIS_PX: f32 = 36.0;

        let x = f32::from(window.mouse_position().x);
        let open = self.sidebar_pinned
            || x <= SIDEBAR_EDGE_REVEAL_PX
            || (self.sidebar_open && x <= SIDEBAR_WIDTH_PX + SIDEBAR_HYSTERESIS_PX);
        if open != self.sidebar_open {
            self.sidebar_open = open;
            cx.notify();
        }
    }

    /// Mouse-only app-level sliding sidebar. It lists the four views and, while
    /// the Purchase entry page is active, the purchase Sync/Server switches.
    /// Like the top tab strip it has no focus stops and no key bindings, so it
    /// can never shadow a page key map or take focus from a field. Returns
    /// `None` while closed so the rail takes no layout space.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.sidebar_open {
            return None;
        }
        let active = self.active_page;
        // Read the purchase page's nav state before the mutable-`cx` item
        // builders, so the immutable entity borrow ends first.
        let (on_sync, on_server, server_running) = {
            let purchase = self.purchase.read(cx);
            (
                purchase.on_sync_page(),
                purchase.on_server_page(),
                purchase.server_is_running(),
            )
        };
        let mut rail = div()
            .id("shell-sidebar")
            .flex_none()
            .absolute()
            .left_0()
            .top(px(52.))
            .bottom_0()
            .occlude()
            .overflow_y_scroll()
            .w(px(232.))
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_3()
            .bg(theme::sidebar())
            .border_r_1()
            .border_color(theme::border())
            .child(sidebar_heading("PAGES"));
        for page in ShellPage::ALL {
            rail = rail.child(self.render_sidebar_item(page, page == active, cx));
        }
        if active == ShellPage::PurchaseEntry {
            rail = rail
                .child(sidebar_heading("PURCHASE"))
                .child(self.render_purchase_sidebar_item(
                    PurchaseSidebarAction::Sync,
                    on_sync,
                    server_running,
                    cx,
                ))
                .child(self.render_purchase_sidebar_item(
                    PurchaseSidebarAction::Server,
                    on_server,
                    server_running,
                    cx,
                ));
        }
        Some(rail)
    }

    fn render_sidebar_item(
        &self,
        page: ShellPage,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(SharedString::from(format!("{}-sidebar", page.element_id())))
            .w_full()
            .flex()
            .items_center()
            .h(px(36.))
            .gap_2()
            .px_3()
            .rounded_md()
            .border_1()
            .border_color(if active {
                theme::border()
            } else {
                theme::sidebar()
            })
            .bg(if active {
                theme::panel()
            } else {
                theme::sidebar()
            })
            .text_size(px(11.5))
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if active {
                theme::accent()
            } else {
                theme::ink_soft()
            })
            .cursor_pointer()
            .hover(|this| this.bg(theme::panel()))
            .on_click(cx.listener(move |shell, _: &ClickEvent, window, cx| {
                shell.activate_page(page, window, cx);
            }))
            .child(icon(page.symbol(), 16., theme::accent()))
            .child(page.label())
    }

    /// Purchase-only Sync/Server rail row. Clicking asks the purchase page to
    /// show that page (never toggles a visible page closed) through its public
    /// `show_*_page` helpers.
    fn render_purchase_sidebar_item(
        &self,
        action: PurchaseSidebarAction,
        active: bool,
        server_running: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (label, subtitle, id) = match action {
            PurchaseSidebarAction::Sync => {
                ("Sync", "Connect to a sync server", "shell-sidebar-sync")
            }
            PurchaseSidebarAction::Server => (
                "Server",
                if server_running {
                    "Running on this device"
                } else {
                    "Host a sync server"
                },
                "shell-sidebar-server",
            ),
        };
        div()
            .id(id)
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
            .cursor_pointer()
            .hover(|this| this.bg(theme::accent_soft()))
            .on_click(cx.listener(move |shell, _: &ClickEvent, window, cx| {
                shell.purchase.update(cx, |view, cx| match action {
                    PurchaseSidebarAction::Sync => view.show_sync_page(window, cx),
                    PurchaseSidebarAction::Server => view.show_server_page(window, cx),
                });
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

    /// The single page filling the content area. Only the active page is
    /// rendered; every real page entity stays alive but unmounted on other tabs.
    fn render_active_page(&mut self) -> AnyElement {
        match self.active_page {
            ShellPage::PurchaseEntry => self.purchase.clone().into_any_element(),
            ShellPage::SaleEntry => self.sale.clone().into_any_element(),
            ShellPage::PurchaseReturn => self.purchase_return.clone().into_any_element(),
            ShellPage::SalesReturn => self.sales_return.clone().into_any_element(),
            ShellPage::CreditNotes => self.credit_notes.clone().into_any_element(),
            ShellPage::History => self.history.clone().into_any_element(),
            ShellPage::Ledger => self.ledger.clone().into_any_element(),
            ShellPage::Stock => self.stock.clone().into_any_element(),
            ShellPage::ItemSearch => self.item_search.clone().into_any_element(),
        }
    }
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(theme::app_bg())
            .text_color(theme::ink())
            .text_size(px(12.))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .relative()
            .font_family("Fira Sans")
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.render_tab_strip(window, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(self.render_active_page()),
                    ),
            )
            .children(self.render_sidebar(cx))
    }
}

/// Purchase-only entries appended to the shell sidebar while the Purchase entry
/// page is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PurchaseSidebarAction {
    Sync,
    Server,
}

/// Small uppercase section label at the top of a sidebar group.
fn sidebar_heading(label: &'static str) -> Div {
    div()
        .px_2()
        .pb_1()
        .text_size(px(9.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::ink_muted())
        .child(label)
}
