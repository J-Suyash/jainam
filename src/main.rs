//! Jainam Book House — native desktop entry point.
//!
//! The window hosts the application shell: purchase entry, sale entry, a
//! read-only combined history and a read-only stock query, all kept alive
//! across view switches so entry drafts survive. Raw UI input is persisted to
//! standalone UI-draft SQLite databases. Completion posts local purchase/sale
//! and stock facts atomically; full accounting and remote synchronization
//! remain deferred.
//!
//! Diagnostics always go to a dated file next to the database (`logs/`). The
//! same binary supports `--version` and `--db-check`, which creates/migrates a
//! database and exits without opening a window. That mode is used by CI and the
//! future updater to validate database handling on Windows without GUI control.

mod local_startup;
mod ui;

use std::env;
use std::path::{Path, PathBuf};

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use jainam_inventory::logging;
use local_startup::{
    drafts_path_for, local_database_path, open_draft_store, open_local_store, sale_drafts_path_for,
};

use crate::ui::shell::AppShell;

#[derive(Clone, Copy)]
enum Mode {
    Gui,
    Version,
    DbCheck,
    Help,
}

struct Args {
    mode: Mode,
    db_path: Option<PathBuf>,
}

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}\nRun with --help for usage.");
            std::process::exit(2);
        }
    };

    match args.mode {
        Mode::Version => {
            println!("Jainam Book House inventory {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Mode::Help => {
            print_help();
            return;
        }
        Mode::Gui | Mode::DbCheck => {}
    }

    let database_path = match args.db_path.clone().or_else(|| local_database_path().ok()) {
        Some(path) => path,
        None => {
            eprintln!("Cannot determine a persistent local inventory path.");
            std::process::exit(1);
        }
    };
    let log_dir = database_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("logs");
    let log_path = logging::init(&log_dir);
    logging::info(format!(
        "starting version={} os={} arch={} mode={} db={}",
        env!("CARGO_PKG_VERSION"),
        env::consts::OS,
        env::consts::ARCH,
        match args.mode {
            Mode::DbCheck => "db-check",
            _ => "gui",
        },
        database_path.display()
    ));

    if let Mode::DbCheck = args.mode {
        std::process::exit(run_db_check(&database_path, log_path.as_deref()));
    }

    let (local_store, database_status) = match open_local_store(&database_path) {
        Ok(store) => {
            let schema = store.schema_version().unwrap_or(-1);
            logging::info(format!(
                "inventory database opened: schema={schema} path={}",
                database_path.display()
            ));
            (
                Some(store),
                format!(
                    "inventory DB ready (schema {schema}): {}",
                    database_path.display()
                ),
            )
        }
        Err(error) => {
            let detail = format!(
                "inventory DB could not be opened: {error} ({})",
                database_path.display()
            );
            logging::error(format!(
                "{detail}; see log {}",
                log_path
                    .as_ref()
                    .map_or_else(|| "unavailable".into(), |path| path.display().to_string())
            ));
            eprintln!("{detail}");
            (None, detail)
        }
    };

    let drafts_path = drafts_path_for(&database_path);
    let (draft_store, drafts_status) = open_draft_store(&drafts_path);
    if draft_store.is_none() {
        logging::warn(format!("draft store unavailable: {drafts_status}"));
    }

    let log_note = log_path.as_ref().map_or_else(
        || "logging unavailable".to_string(),
        |path| format!("Logs: {}", path.display()),
    );
    let build_note = format!(
        "Native GPUI 0.2.2 build. {database_status}. Local UI draft store: {drafts_status}. {log_note}. \
         Purchase completion saves locally with stock, supplier payment/balance and input GST. \
         Full accounting is pending; printing, login and remote sync are deferred."
    );

    // The sale page gets its own inventory connection and its own sale draft
    // file so purchase state is never touched. Multiple connections to the same
    // SQLite file are already used by the sync server.
    let (sale_local_store, sale_database_status) = match open_local_store(&database_path) {
        Ok(store) => (Some(store), database_status.clone()),
        Err(error) => {
            let detail = format!(
                "inventory DB could not be opened for the sale page: {error} ({})",
                database_path.display()
            );
            logging::warn(detail.clone());
            (None, detail)
        }
    };
    let sale_drafts_path = sale_drafts_path_for(&database_path);
    let (sale_draft_store, sale_drafts_status) = open_draft_store(&sale_drafts_path);
    if sale_draft_store.is_none() {
        logging::warn(format!(
            "sale draft store unavailable: {sale_drafts_status}"
        ));
    }
    let sale_build_note = format!(
        "Native GPUI 0.2.2 build. {sale_database_status}. Sale UI draft store: {sale_drafts_status}. {log_note}. \
         Sale completion deducts stock locally and records customer payments; selling prices are GST-inclusive. \
         Full accounting, customer ledgers, printing, login and remote sync are deferred."
    );

    // History and Stock are read-only pages. Each gets its own inventory
    // connection: history-tab CRUD needs `&mut LocalStore`, and this codebase
    // already proves multi-connection access to the same SQLite file (sync
    // server plus the separate sale page connection). No page store is shared
    // or refactored.
    let history_local_store = match open_local_store(&database_path) {
        Ok(store) => Some(store),
        Err(error) => {
            logging::warn(format!(
                "inventory DB could not be opened for the history page: {error} ({})",
                database_path.display()
            ));
            None
        }
    };
    let stock_local_store = match open_local_store(&database_path) {
        Ok(store) => Some(store),
        Err(error) => {
            logging::warn(format!(
                "inventory DB could not be opened for the stock page: {error} ({})",
                database_path.display()
            ));
            None
        }
    };
    let item_search_local_store = match open_local_store(&database_path) {
        Ok(store) => Some(store),
        Err(error) => {
            logging::warn(format!(
                "inventory DB could not be opened for the item search page: {error} ({})",
                database_path.display()
            ));
            None
        }
    };
    let ledger_local_store = match open_local_store(&database_path) {
        Ok(store) => Some(store),
        Err(error) => {
            logging::warn(format!(
                "inventory DB could not be opened for the ledger page: {error} ({})",
                database_path.display()
            ));
            None
        }
    };

    // UI-1 adjustments share one read-only lookup handle and one additional
    // connection to the existing UI-draft file, under three separate raw keys.
    // Existing bill editors keep their stores and constructors unchanged.
    let adjustment_lookup_store = match open_local_store(&database_path) {
        Ok(store) => Some(store),
        Err(error) => {
            logging::warn(format!(
                "inventory lookup unavailable for return/credit drafts: {error} ({})",
                database_path.display()
            ));
            None
        }
    };
    let (adjustment_draft_store, adjustment_drafts_status) = open_draft_store(&drafts_path);
    if adjustment_draft_store.is_none() {
        logging::warn(format!(
            "return/credit raw draft store unavailable: {adjustment_drafts_status}"
        ));
    }

    Application::new()
        .with_assets(ui::icons::Icons)
        .run(move |cx: &mut App| {
            if let Err(error) = cx.text_system().add_fonts(vec![
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../invoice-resources/fonts/FiraSans-Regular.ttf"
                )),
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../invoice-resources/fonts/FiraSans-Bold.ttf"
                )),
            ]) {
                eprintln!("Could not load counter fonts: {error}");
            }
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
                            AppShell::new(
                                build_note.clone(),
                                database_path.clone(),
                                local_store,
                                draft_store,
                                sale_build_note.clone(),
                                sale_local_store,
                                sale_draft_store,
                                history_local_store,
                                stock_local_store,
                                item_search_local_store,
                                ledger_local_store,
                                adjustment_lookup_store,
                                adjustment_draft_store,
                                adjustment_drafts_status,
                                cx,
                            )
                        })
                    },
                )
                .expect("failed to open the Jainam inventory window");

            window
                .update(cx, |shell, window, cx| {
                    shell.install(cx);
                    shell.focus_initial(window, cx);
                    cx.activate(true);
                })
                .expect("failed to install the application shell");
        });
}

fn run_db_check(database_path: &Path, log_path: Option<&Path>) -> i32 {
    println!("Jainam Book House inventory {}", env!("CARGO_PKG_VERSION"));
    println!("OS: {} {}", env::consts::OS, env::consts::ARCH);
    println!("Database: {}", database_path.display());
    if let Some(path) = log_path {
        println!("Log: {}", path.display());
    }

    let store = match open_local_store(database_path) {
        Ok(store) => store,
        Err(error) => {
            logging::error(format!("db-check failed to open database: {error}"));
            eprintln!("Inventory database failed: {error}");
            return 1;
        }
    };
    let schema = store.schema_version().unwrap_or(-1);
    let integrity = store
        .integrity_check()
        .unwrap_or_else(|error| format!("error: {error}"));
    println!("Inventory schema: {schema}");
    println!("Integrity: {integrity}");
    logging::info(format!(
        "db-check inventory schema={schema} integrity={integrity}"
    ));

    let drafts_path = drafts_path_for(database_path);
    let (draft, status) = open_draft_store(&drafts_path);
    println!("Session draft store: {status}");
    if draft.is_none() {
        logging::warn(format!("db-check draft store unavailable: {status}"));
    }

    if integrity == "ok" { 0 } else { 1 }
}

fn parse_args() -> Result<Args, String> {
    let mut mode = Mode::Gui;
    let mut db_path = None;
    let mut arguments = env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--version" | "-V" => mode = Mode::Version,
            "--help" | "-h" => mode = Mode::Help,
            "--db-check" => mode = Mode::DbCheck,
            "--db-path" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "--db-path requires a file path".to_string())?;
                db_path = Some(PathBuf::from(value));
            }
            _ if argument.starts_with("--db-path=") => {
                let value = argument.trim_start_matches("--db-path=");
                if value.is_empty() {
                    return Err("--db-path requires a file path".to_string());
                }
                db_path = Some(PathBuf::from(value));
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Args { mode, db_path })
}

fn print_help() {
    println!(
        "Jainam Book House inventory {}\n\
         \n\
         Usage: jainam-inventory [--db-path PATH] [--db-check | --version | --help]\n\
         \n\
         --db-path PATH   Use this inventory SQLite file (same as JAINAM_DB_PATH).\n\
         --db-check       Create/migrate the database, print schema/integrity, exit.\n\
         --version        Print the application version and exit.\n\
         --help           Show this help.\n\
         \n\
         Without --db-check, the desktop purchase-entry window opens.",
        env!("CARGO_PKG_VERSION")
    );
}
