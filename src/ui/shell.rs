//! Top-level application shell hosting the book's pages.
//!
//! The shell owns the four top-level tabs — "Purchase entry", "Sale entry",
//! "History", "Stock" — and renders exactly one page at a time. The purchase
//! page is the real [`PurchaseEntryView`], constructed with the same `::new`
//! arguments as in v1.0.0 (`build_note`, `database_path`, `local_store`,
//! `draft_store`) and kept alive across tab switches so its draft session
//! survives. Sale, History and Stock render placeholder panels until their
//! phases land; they are not wired to any store yet.
//!
//! The tab strip is deliberately mouse-only: it registers no key bindings and
//! no focus stops, so it can never shadow the purchase key map or take focus
//! from a purchase field. The window title names the active page.

use std::path::PathBuf;

use gpui::{
    AnyElement, ClickEvent, Context, Div, Entity, FontWeight, Render, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use jainam_inventory::storage::LocalStore;
use jainam_inventory::ui_drafts::DraftStore;

use super::purchase_entry::PurchaseEntryView;
use super::theme;

/// The four top-level pages of the book, in tab-strip order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellPage {
    PurchaseEntry,
    SaleEntry,
    History,
    Stock,
}

impl ShellPage {
    /// Every page in tab-strip order.
    const ALL: [ShellPage; 4] = [
        ShellPage::PurchaseEntry,
        ShellPage::SaleEntry,
        ShellPage::History,
        ShellPage::Stock,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::PurchaseEntry => "Purchase entry",
            Self::SaleEntry => "Sale entry",
            Self::History => "History",
            Self::Stock => "Stock",
        }
    }

    /// Stable element id for the tab button.
    fn element_id(self) -> &'static str {
        match self {
            Self::PurchaseEntry => "shell-tab-purchase",
            Self::SaleEntry => "shell-tab-sale",
            Self::History => "shell-tab-history",
            Self::Stock => "shell-tab-stock",
        }
    }

    /// Window title naming the active page.
    fn window_title(self) -> &'static str {
        match self {
            Self::PurchaseEntry => "Jainam Book House — Purchase entry",
            Self::SaleEntry => "Jainam Book House — Sale entry",
            Self::History => "Jainam Book House — History",
            Self::Stock => "Jainam Book House — Stock",
        }
    }
}

/// Root view hosting the top-level page tabs and the active page.
pub struct AppShell {
    /// Page currently filling the content area below the tab strip. The
    /// purchase page is the default so a plain start behaves as in v1.0.0.
    active_page: ShellPage,
    /// The purchase page entity. Built with the same arguments as v1.0.0 and
    /// never rebuilt, so drafts, revisions and device identity persist.
    purchase: Entity<PurchaseEntryView>,
    /// Whether `PurchaseEntryView::install` has run. It must run exactly once.
    purchase_installed: bool,
}

impl AppShell {
    pub fn new(
        build_note: String,
        database_path: PathBuf,
        local_store: Option<LocalStore>,
        draft_store: Option<DraftStore>,
        cx: &mut Context<Self>,
    ) -> Self {
        let purchase = cx.new(|cx| {
            PurchaseEntryView::new(build_note, database_path, local_store, draft_store, cx)
        });
        Self {
            active_page: ShellPage::PurchaseEntry,
            purchase,
            purchase_installed: false,
        }
    }

    /// Run the purchase page's one-time install (draft restore + observers).
    /// Called from `main` after the window opens; later calls are no-ops.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        if self.purchase_installed {
            return;
        }
        self.purchase_installed = true;
        self.purchase.update(cx, |view, cx| view.install(cx));
    }

    /// Focus the active page's first field. The purchase page forwards to
    /// `PurchaseEntryView::focus_initial`; placeholder pages own no fields.
    /// Called on startup and whenever the purchase tab is activated.
    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_page == ShellPage::PurchaseEntry {
            self.purchase
                .update(cx, |view, cx| view.focus_initial(window, cx));
        }
    }

    /// Switch the rendered page. Returning to the purchase page re-focuses its
    /// first field; leaving it blurs whatever held focus so no keystrokes land
    /// in a page that is no longer mounted. Placeholder pages cannot take
    /// focus themselves.
    fn activate_page(&mut self, page: ShellPage, window: &mut Window, cx: &mut Context<Self>) {
        if page == self.active_page {
            return;
        }
        self.active_page = page;
        window.set_window_title(page.window_title());
        if page == ShellPage::PurchaseEntry {
            self.purchase
                .update(cx, |view, cx| view.focus_initial(window, cx));
        } else {
            window.blur();
        }
        cx.notify();
    }

    /// Mouse-only page tabs: no focus stops and no key bindings, so the strip
    /// can never take focus from a purchase field or shadow the bill-entry key
    /// map.
    fn render_tab_strip(&self, cx: &mut Context<Self>) -> Div {
        let active = self.active_page;
        let mut strip = div()
            .flex_none()
            .h(px(34.))
            .flex()
            .flex_row()
            .gap_1()
            .px_2()
            .bg(theme::sidebar())
            .border_b_1()
            .border_color(theme::border());
        for page in ShellPage::ALL {
            strip = strip.child(self.render_tab(page, page == active, cx));
        }
        strip
    }

    fn render_tab(&self, page: ShellPage, active: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id(SharedString::from(page.element_id()))
            .mt_1()
            .mb(px(2.))
            .flex()
            .items_center()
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
            .text_size(px(12.))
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
            .child(page.label())
    }

    /// The single page filling the content area. Only the active page is
    /// rendered; the purchase entity stays alive but unmounted on other tabs.
    fn render_active_page(&mut self) -> AnyElement {
        match self.active_page {
            ShellPage::PurchaseEntry => self.purchase.clone().into_any_element(),
            ShellPage::SaleEntry => Self::render_placeholder(
                "Sale entry",
                "Sale bills, customer payments and stock deduction arrive in a later phase. Nothing here posts stock or accounting yet.",
            ),
            ShellPage::History => Self::render_placeholder(
                "History",
                "Combined purchase and sale history with user-defined filter tabs arrives in a later phase.",
            ),
            ShellPage::Stock => Self::render_placeholder(
                "Stock",
                "Per-item quantity and valuation at the purchase rate arrives in a later phase.",
            ),
        }
    }

    /// Placeholder panel for pages whose phases have not landed yet. It is a
    /// static panel — no inputs and no focus stops — so it can never steal
    /// focus from the purchase page's fields.
    fn render_placeholder(title: &'static str, note: &'static str) -> AnyElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::app_bg())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .max_w(px(460.))
                    .px_5()
                    .py_4()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::panel())
                    .text_color(theme::ink())
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::ink_soft())
                            .child(note),
                    ),
            )
            .into_any_element()
    }
}

impl Render for AppShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::app_bg())
            .text_color(theme::ink())
            .text_size(px(12.))
            .child(self.render_tab_strip(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.render_active_page()),
            )
    }
}
