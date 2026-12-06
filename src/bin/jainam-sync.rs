//! Command-line sync client for one local inventory database.

use std::io::Write;

use jainam_inventory::storage::LocalStore;
use jainam_inventory::sync_client::{SyncClient, SyncError, now_ms, retry_conflicts, run_sync};
use uuid::Uuid;

struct Options {
    db: String,
    server: Option<String>,
    login: Option<String>,
    pin: Option<String>,
    device_name: Option<String>,
    device_id: Option<Uuid>,
    command: String,
    operand: Option<String>,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("sync failed: {error}");
        std::process::exit(1);
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: jainam-sync [--db PATH] [--server URL] [--login USER] [--pin PIN]\n\
         \x20                  [--device-id UUID] [--device-name NAME]\n\
         \x20                  <login|sync|status|conflicts|retry-conflicts|clear-conflict OP_ID>\n\
         \n\
         Use JAINAM_SYNC_PIN instead of --pin when possible. The PIN is never stored."
    );
    std::process::exit(2);
}

fn parse() -> Options {
    let mut db = std::env::var("JAINAM_DB_PATH").unwrap_or_else(|_| "inventory.sqlite3".into());
    let mut server = std::env::var("JAINAM_SYNC_SERVER").ok();
    let mut login = std::env::var("JAINAM_SYNC_USER").ok();
    let mut pin = std::env::var("JAINAM_SYNC_PIN").ok();
    let mut device_name = None;
    let mut device_id = None;
    let mut command = None;
    let mut operand = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut take = |name: &str| {
            args.next().unwrap_or_else(|| {
                eprintln!("{name} needs a value");
                std::process::exit(2);
            })
        };
        match arg.as_str() {
            "--db" => db = take("--db"),
            "--server" => server = Some(take("--server")),
            "--login" => login = Some(take("--login")),
            "--pin" => pin = Some(take("--pin")),
            "--device-name" => device_name = Some(take("--device-name")),
            "--device-id" => {
                let value = take("--device-id");
                device_id = Some(Uuid::parse_str(&value).unwrap_or_else(|_| {
                    eprintln!("--device-id must be a UUID");
                    std::process::exit(2);
                }));
            }
            "--help" | "-h" => usage(),
            other if other.starts_with('-') => {
                eprintln!("unknown option {other}");
                usage();
            }
            other if command.is_none() => command = Some(other.to_string()),
            other if operand.is_none() => operand = Some(other.to_string()),
            _ => usage(),
        }
    }
    Options {
        db,
        server,
        login,
        pin,
        device_name,
        device_id,
        command: command.unwrap_or_else(|| usage()),
        operand,
    }
}

fn read_pin(pin: Option<String>) -> String {
    if let Some(pin) = pin {
        return pin;
    }
    eprint!("PIN (input is visible; prefer JAINAM_SYNC_PIN): ");
    let _ = std::io::stderr().flush();
    let mut value = String::new();
    std::io::stdin()
        .read_line(&mut value)
        .unwrap_or_else(|error| {
            eprintln!("cannot read PIN: {error}");
            std::process::exit(1);
        });
    value.trim().to_string()
}

fn run() -> Result<(), SyncError> {
    let options = parse();
    let mut store = LocalStore::open(&options.db)?;

    let stored_device = store.sync_state_get("sync_device_id")?;
    let device_id = options
        .device_id
        .or_else(|| {
            stored_device
                .as_deref()
                .and_then(|value| Uuid::parse_str(value).ok())
        })
        .unwrap_or_else(Uuid::new_v4);
    store.sync_state_set("sync_device_id", &device_id.to_string())?;
    let device_name = options
        .device_name
        .or_else(|| store.sync_state_get("sync_device_name").ok().flatten())
        .unwrap_or_else(|| "Jainam counter".to_string());
    store.sync_state_set("sync_device_name", &device_name)?;

    if options.command == "conflicts" {
        let conflicts = store.sync_conflicts()?;
        if conflicts.is_empty() {
            println!("No sync conflicts.");
        }
        for conflict in conflicts {
            let revision = conflict
                .current_revision
                .map(|value| format!(" current_revision={value}"))
                .unwrap_or_default();
            let completed = conflict
                .current_completed_revision
                .map(|value| format!(" current_completed_revision={value}"))
                .unwrap_or_default();
            println!(
                "{}  {}  {}{}{}",
                conflict.op_id, conflict.kind, conflict.reason, revision, completed
            );
        }
        return Ok(());
    }
    if options.command == "retry-conflicts" {
        let (applied, skipped) = retry_conflicts(&mut store)?;
        println!("retried={applied} skipped={skipped}");
        return Ok(());
    }
    if options.command == "clear-conflict" {
        let op_id = options
            .operand
            .as_deref()
            .and_then(|value| Uuid::parse_str(value).ok())
            .unwrap_or_else(|| {
                eprintln!("clear-conflict needs an operation UUID");
                std::process::exit(2);
            });
        let conflict = store
            .sync_conflicts()?
            .into_iter()
            .find(|conflict| conflict.op_id == op_id);
        if let Some(conflict) = conflict {
            if serde_json::from_str::<serde_json::Value>(&conflict.payload_json)
                .ok()
                .is_some_and(|value| {
                    value.get("operation").is_some() && value.get("origin").is_some()
                })
            {
                eprintln!(
                    "This is a pulled-operation conflict. Use `jainam-sync retry-conflicts` after review; clearing it would lose the only local copy."
                );
                std::process::exit(3);
            }
        }
        store.clear_sync_conflict(op_id)?;
        println!(
            "Cleared the conflict for {op_id}. If this was a local pending operation it will be retried; review the server revision first."
        );
        return Ok(());
    }

    let server = options
        .server
        .or_else(|| store.sync_state_get("sync_server").ok().flatten())
        .unwrap_or_else(|| {
            eprintln!("--server or JAINAM_SYNC_SERVER is required");
            std::process::exit(2);
        });
    let login = options
        .login
        .or_else(|| store.sync_state_get("sync_login").ok().flatten());
    let mut client = SyncClient::new(&server, device_id, &device_name)?;

    let login = login.unwrap_or_else(|| {
        eprintln!("--login or JAINAM_SYNC_USER is required");
        std::process::exit(2);
    });
    let previous_server = store.sync_state_get("sync_server")?;
    let previous_login = store.sync_state_get("sync_login")?;
    store.sync_state_set("sync_login", &login)?;
    store.sync_state_set("sync_server", &server)?;
    if previous_server.as_deref() != Some(server.as_str())
        || previous_login.as_deref() != Some(login.as_str())
    {
        store.sync_state_set("sync_token", "")?;
        store.sync_state_set("sync_token_expires_at_ms", "0")?;
    }

    let cached = store.sync_state_get("sync_token")?;
    let cached_expiry = store
        .sync_state_get("sync_token_expires_at_ms")?
        .and_then(|value| value.parse::<i64>().ok());
    if options.command != "login" {
        if let (Some(token), Some(expiry)) = (cached, cached_expiry) {
            if expiry > now_ms() {
                client.set_token(token, expiry);
            }
        }
        // A cached token can be revoked or rejected while its local expiry is
        // still in the future. Probe once and re-authenticate on 401; a network
        // failure keeps the token for a later retry.
        if client.token_valid(now_ms()) {
            if let Err(SyncError::Http { status: 401, .. }) = client.status() {
                client.token = None;
                store.sync_state_set("sync_token", "")?;
                store.sync_state_set("sync_token_expires_at_ms", "0")?;
            }
        }
    }

    if !client.token_valid(now_ms()) {
        let pin = read_pin(options.pin.clone());
        let response = client.login(&login, &pin)?;
        store.sync_state_set("sync_token", &response.token)?;
        store.sync_state_set(
            "sync_token_expires_at_ms",
            &response.expires_at_ms.to_string(),
        )?;
        println!(
            "Logged in as {} ({}). Token valid until {}.",
            response.display_name, response.login_name, response.expires_at_ms
        );
    }

    match options.command.as_str() {
        "login" => {
            println!("Login token is cached on this device.");
        }
        "status" => {
            let status = client.status()?;
            let pending = store.pending_sync_operations(200)?.len();
            let conflicts = store.sync_conflicts()?.len();
            println!(
                "server={} protocol={} server_seq={} cursor={} pending={} conflicts={}",
                server,
                status.protocol,
                status.server_seq,
                store.sync_cursor()?,
                pending,
                conflicts
            );
        }
        "sync" => {
            let summary = run_sync(&mut store, &mut client)?;
            println!(
                "pushed={} pulled={} conflicts={} cursor={}",
                summary.pushed, summary.pulled, summary.conflicts, summary.cursor
            );
            if summary.conflicts > 0 {
                eprintln!(
                    "{} operation(s) need review. Run `jainam-sync conflicts`; local input was kept.",
                    summary.conflicts
                );
            }
        }
        other => {
            eprintln!("unknown command {other}");
            usage();
        }
    }
    Ok(())
}
