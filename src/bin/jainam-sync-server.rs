//! Jainam master sync server.
//!
//! Run `add-user` once per shop user, then `serve`. Keep both SQLite files on
//! the always-on server machine; do not place them on a network share.

use std::io::Write;
use std::path::PathBuf;

use jainam_inventory::sync_server::{ServerConfig, SyncServer, serve};

fn main() {
    if let Err(error) = run() {
        eprintln!("sync server failed: {error}");
        std::process::exit(1);
    }
}

fn usage() -> ! {
    eprintln!(
        "usage:\n\
         \x20 jainam-sync-server [--state PATH] [--inventory PATH] add-user LOGIN [--display NAME] [--pin PIN]\n\
         \x20 jainam-sync-server [--state PATH] [--inventory PATH] revoke-user LOGIN\n\
         \x20 jainam-sync-server [--state PATH] [--inventory PATH] [--bind ADDR] serve\n\
         \n\
         Defaults: state=sync-state.sqlite3 inventory=sync-inventory.sqlite3 bind=127.0.0.1:8787\n\
         Prefer JAINAM_SYNC_PIN over --pin. The PIN is never printed or stored in plaintext."
    );
    std::process::exit(2);
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = PathBuf::from("sync-state.sqlite3");
    let mut inventory = PathBuf::from("sync-inventory.sqlite3");
    let mut bind = "127.0.0.1:8787".to_string();
    let mut command = None;
    let mut operand = None;
    let mut display = String::new();
    let mut pin = std::env::var("JAINAM_SYNC_PIN").ok();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut take = |name: &str| {
            args.next().unwrap_or_else(|| {
                eprintln!("{name} needs a value");
                std::process::exit(2);
            })
        };
        match arg.as_str() {
            "--state" => state = PathBuf::from(take("--state")),
            "--inventory" => inventory = PathBuf::from(take("--inventory")),
            "--bind" => bind = take("--bind"),
            "--display" => display = take("--display"),
            "--pin" => pin = Some(take("--pin")),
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
    let command = command.unwrap_or_else(|| usage());
    let mut config = ServerConfig::new(state, inventory);
    config.bind = bind;
    match command.as_str() {
        "add-user" => {
            let login = operand.unwrap_or_else(|| {
                eprintln!("add-user needs a login name");
                std::process::exit(2);
            });
            let pin = match pin {
                Some(pin) => pin,
                None => {
                    eprint!("PIN for {login} (visible input; prefer JAINAM_SYNC_PIN): ");
                    std::io::stderr().flush()?;
                    let mut value = String::new();
                    std::io::stdin().read_line(&mut value)?;
                    value.trim().to_string()
                }
            };
            let mut server = SyncServer::open(&config)?;
            let id = server.add_user(&login, &display, &pin)?;
            println!("Created user {login} ({id}).");
        }
        "serve" => {
            serve(config)?;
        }
        "revoke-user" => {
            let login = operand.unwrap_or_else(|| {
                eprintln!("revoke-user needs a login name");
                std::process::exit(2);
            });
            let mut server = SyncServer::open(&config)?;
            server.revoke_user(&login)?;
            println!("Revoked user {login} and all its active tokens.");
        }
        other => {
            eprintln!("unknown command {other}");
            usage();
        }
    }
    Ok(())
}
