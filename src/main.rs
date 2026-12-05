//! Jainam Book House — native desktop entry point.
//!
//! The window hosts the purchase-entry page. Raw UI input is persisted to a
//! standalone UI-draft SQLite database. Completion posts local purchase/stock
//! facts atomically; full accounting and remote synchronization remain deferred.

mod local_startup;
mod ui;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use local_startup::{drafts_path_for, local_database_path, open_draft_store, open_local_store};

use crate::ui::purchase_entry::PurchaseEntryView;

fn main() {
    let database_path = match local_database_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Cannot determine a persistent local inventory path: {error}");
            return;
        }
    };
    let (local_store, database_status) = match open_local_store(&database_path) {
        Ok(store) => (
            Some(store),
            format!("inventory DB ready: {}", database_path.display()),
        ),
        Err(error) => {
            let detail = format!(
                "inventory DB could not be opened: {error} ({})",
                database_path.display()
            );
            eprintln!("{detail}");
            (None, detail)
        }
    };

    let drafts_path = drafts_path_for(&database_path);
    let (draft_store, drafts_status) = open_draft_store(&drafts_path);

    let build_note = format!(
        "Native GPUI 0.2.2 build. {database_status}. Local UI draft store: {drafts_status}. \
         Purchase completion saves locally with stock, supplier payment/balance and input GST. \
         Full accounting is pending; printing, login and remote sync are deferred."
    );

    Application::new().run(move |cx: &mut App| {
        ui::bind_keys(cx);

        let bounds = Bounds::centered(None, size(px(1366.), px(738.)), cx);
        let window = cx
            .open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions {
                        title: Some("Jainam Book House — Purchase entry".into()),
                        ..Default::default()
                    }),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(1024.), px(650.))),
                    focus: true,
                    show: true,
                    ..Default::default()
                },
                move |_, cx| {
                    cx.new(move |cx| {
                        PurchaseEntryView::new(
                            build_note.clone(),
                            database_path.clone(),
                            local_store,
                            draft_store,
                            cx,
                        )
                    })
                },
            )
            .expect("failed to open the Jainam inventory window");

        window
            .update(cx, |view, window, cx| {
                view.install(cx);
                view.focus_initial(window, cx);
                cx.activate(true);
            })
            .expect("failed to install the purchase-entry view");
    });
}
