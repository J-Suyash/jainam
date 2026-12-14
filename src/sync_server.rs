//! Master sync server: PIN authentication, append-only operation log, and the
//! HTTP/JSON protocol. Business effects are applied through `LocalStore`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use pbkdf2::pbkdf2_hmac;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::storage::{LocalStore, StorageError};
use crate::sync_protocol::{
    AcceptedOperation, ErrorResponse, LoginRequest, LoginResponse, MAX_BATCH, MAX_BODY_BYTES,
    MAX_OPERATION_BYTES, MAX_PULL_BYTES, PROTOCOL, PullResponse, PulledOperation, PushRequest,
    PushResponse, RejectedOperation, StatusResponse, SyncOperation, SyncOrigin, SyncPublication,
    is_document_kind,
};

const STATE_SCHEMA: i64 = 3;
const STATE_V3_SCHEMA: &str =
    include_str!("../migrations/sync_state/0003_canonical_operations.sql");
const TOKEN_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const PIN_ITERATIONS: u32 = 210_000;
const MAX_FAILURES: i64 = 5;
const FAILURE_WINDOW_MS: i64 = 15 * 60 * 1000;

#[derive(Debug)]
pub enum ServerError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    Json(serde_json::Error),
    Storage(StorageError),
    Invalid(String),
    PeerUpgradeRequired(String),
    ForeignDatabase,
    FutureSchema(i64),
    Auth {
        code: &'static str,
        message: String,
    },
    Conflict {
        code: String,
        message: String,
        current_revision: Option<i64>,
        current_completed_revision: Option<i64>,
    },
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(error) => write!(formatter, "server database error: {error}"),
            Self::Io(error) => write!(formatter, "network error: {error}"),
            Self::Json(error) => write!(formatter, "JSON error: {error}"),
            Self::Storage(error) => write!(formatter, "inventory error: {error}"),
            Self::Invalid(message) => formatter.write_str(message),
            Self::PeerUpgradeRequired(protocol) => write!(
                formatter,
                "peer upgrade required: this server requires {PROTOCOL}, not {protocol}"
            ),
            Self::ForeignDatabase => {
                formatter.write_str("state file is not a Jainam sync database")
            }
            Self::FutureSchema(version) => {
                write!(
                    formatter,
                    "sync state schema {version} is newer than this server"
                )
            }
            Self::Auth { message, .. } => formatter.write_str(message),
            Self::Conflict { message, .. } => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ServerError {}

impl From<rusqlite::Error> for ServerError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(value)
    }
}
impl From<std::io::Error> for ServerError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}
impl From<serde_json::Error> for ServerError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}
impl From<StorageError> for ServerError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub state_path: PathBuf,
    pub inventory_path: PathBuf,
    pub bind: String,
    pub token_ttl_ms: i64,
}

impl ServerConfig {
    pub fn new(state_path: impl Into<PathBuf>, inventory_path: impl Into<PathBuf>) -> Self {
        Self {
            state_path: state_path.into(),
            inventory_path: inventory_path.into(),
            bind: "127.0.0.1:8787".into(),
            token_ttl_ms: TOKEN_TTL_MS,
        }
    }
}

#[derive(Clone, Debug)]
struct UserRow {
    id: Uuid,
    login_name: String,
    display_name: String,
    pin_hash: Vec<u8>,
    pin_salt: Vec<u8>,
    iterations: u32,
    is_active: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredOrigin {
    user_id: Uuid,
    login_name: String,
    display_name: String,
    device_id: Uuid,
    device_name: String,
}

impl From<&SyncOrigin> for StoredOrigin {
    fn from(value: &SyncOrigin) -> Self {
        Self {
            user_id: value.user_id,
            login_name: value.login_name.clone(),
            display_name: value.display_name.clone(),
            device_id: value.device_id,
            device_name: value.device_name.clone(),
        }
    }
}

impl From<StoredOrigin> for SyncOrigin {
    fn from(value: StoredOrigin) -> Self {
        Self {
            user_id: value.user_id,
            login_name: value.login_name,
            display_name: value.display_name,
            device_id: value.device_id,
            device_name: value.device_name,
        }
    }
}

struct StateDb {
    connection: Connection,
}

impl StateDb {
    fn open(path: &Path) -> Result<Self, ServerError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
            restrict_permissions(parent, true);
        }
        let mut connection = Connection::open(path)?;
        restrict_permissions(path, false);
        connection.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 3000;")?;
        migrate(&mut connection)?;
        let _ = connection.query_row("PRAGMA journal_mode = WAL;", [], |_| Ok(()));
        Ok(Self { connection })
    }

    fn add_user(
        &mut self,
        login_name: &str,
        display_name: &str,
        pin: &str,
    ) -> Result<Uuid, ServerError> {
        let login_name = login_name.trim();
        if login_name.is_empty() || login_name.len() > 64 {
            return Err(ServerError::Invalid(
                "login name must be 1-64 characters".into(),
            ));
        }
        let display_name = display_name.trim();
        let display_name = if display_name.is_empty() {
            login_name
        } else {
            display_name
        };
        if display_name.len() > 64 {
            return Err(ServerError::Invalid(
                "display name must be at most 64 characters".into(),
            ));
        }
        validate_pin(pin)?;
        let id = Uuid::new_v4();
        let salt = random_bytes(16);
        let hash = hash_pin(pin, &salt, PIN_ITERATIONS);
        let now = now_ms();
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM sync_users WHERE login_name = ?1 COLLATE NOCASE",
                [login_name],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Err(ServerError::Invalid("login name already exists".into()));
        }
        tx.execute(
            "INSERT INTO sync_users (id, login_name, display_name, pin_hash, pin_salt, iterations,
                 is_active, created_at_ms) VALUES (?1,?2,?3,?4,?5,?6,1,?7)",
            params![
                id.to_string(),
                login_name,
                display_name,
                BASE64.encode(hash),
                BASE64.encode(salt),
                PIN_ITERATIONS,
                now
            ],
        )?;
        tx.commit()?;
        Ok(id)
    }

    fn login(&mut self, request: &LoginRequest, ttl_ms: i64) -> Result<LoginResponse, ServerError> {
        if request.device_id.is_nil()
            || request.device_name.trim().is_empty()
            || request.device_name.trim().len() > 64
            || request.login_name.trim().len() > 64
        {
            return Err(ServerError::Auth {
                code: "invalid_device",
                message: "device id/name or login is invalid".into(),
            });
        }
        let login = request.login_name.trim();
        if login.is_empty() || request.pin.is_empty() {
            return Err(ServerError::Auth {
                code: "invalid_credentials",
                message: "login and PIN are required".into(),
            });
        }
        let now = now_ms();
        let _ = self.connection.execute(
            "DELETE FROM sync_login_attempts WHERE failed_at_ms < ?1",
            [now - 7 * 24 * 60 * 60 * 1000],
        );
        let recent: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM sync_login_attempts WHERE login_name = ?1 COLLATE NOCASE AND failed_at_ms > ?2",
            params![login, now - FAILURE_WINDOW_MS],
            |row| row.get(0),
        )?;
        if recent >= MAX_FAILURES {
            return Err(ServerError::Auth {
                code: "locked",
                message: "too many failed attempts; try again later".into(),
            });
        }
        let user: Option<UserRow> = self
            .connection
            .query_row(
                "SELECT id, login_name, display_name, pin_hash, pin_salt, iterations, is_active
                 FROM sync_users WHERE login_name = ?1 COLLATE NOCASE",
                [login],
                |row| {
                    Ok(UserRow {
                        id: parse_uuid(row.get::<_, String>(0)?)?,
                        login_name: row.get(1)?,
                        display_name: row.get(2)?,
                        pin_hash: BASE64.decode(row.get::<_, String>(3)?).unwrap_or_default(),
                        pin_salt: BASE64.decode(row.get::<_, String>(4)?).unwrap_or_default(),
                        iterations: row.get::<_, i64>(5)? as u32,
                        is_active: row.get::<_, i64>(6)? != 0,
                    })
                },
            )
            .optional()?;

        let verified = match &user {
            Some(user) if user.is_active => verify_pin(
                &request.pin,
                &user.pin_salt,
                &user.pin_hash,
                user.iterations,
            ),
            Some(_) => false,
            None => {
                // Equalize work for unknown users with a dummy hash.
                let _ = verify_pin(&request.pin, &[0u8; 16], &[0u8; 32], PIN_ITERATIONS);
                false
            }
        };
        if !verified {
            self.connection.execute(
                "INSERT INTO sync_login_attempts(login_name, failed_at_ms) VALUES (?1, ?2)",
                params![login, now],
            )?;
            return Err(ServerError::Auth {
                code: "invalid_credentials",
                message: "login or PIN is incorrect".into(),
            });
        }
        let user = user.expect("verified user exists");
        self.connection.execute(
            "DELETE FROM sync_login_attempts WHERE login_name = ?1 COLLATE NOCASE",
            [login],
        )?;

        let existing_device: Option<(String, String)> = self
            .connection
            .query_row(
                "SELECT user_id, name FROM sync_devices WHERE id = ?1",
                [request.device_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((owner, _)) = existing_device {
            if owner != user.id.to_string() {
                return Err(ServerError::Auth {
                    code: "device_conflict",
                    message: "device is registered to another user".into(),
                });
            }
        }
        self.connection.execute(
            "INSERT INTO sync_devices(id, name, user_id, created_at_ms, last_seen_at_ms)
             VALUES (?1,?2,?3,?4,?4)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, last_seen_at_ms=excluded.last_seen_at_ms",
            params![
                request.device_id.to_string(),
                request.device_name.trim(),
                user.id.to_string(),
                now
            ],
        )?;

        let token = BASE64.encode(random_bytes(32));
        let token_hash = token_hash(&token);
        let expires = now + ttl_ms;
        self.connection.execute(
            "INSERT INTO sync_tokens(token_hash, user_id, device_id, created_at_ms, expires_at_ms, revoked_at_ms)
             VALUES (?1,?2,?3,?4,?5,NULL)",
            params![
                token_hash,
                user.id.to_string(),
                request.device_id.to_string(),
                now,
                expires
            ],
        )?;
        Ok(LoginResponse {
            protocol: PROTOCOL.into(),
            token,
            expires_at_ms: expires,
            user_id: user.id,
            login_name: user.login_name,
            display_name: user.display_name,
            capabilities: Vec::new(),
        })
    }

    fn authenticate(&mut self, token: &str, now: i64) -> Result<SyncOrigin, ServerError> {
        let hash = token_hash(token);
        let row: Option<(String, String, String, String, String, i64, i64)> = self
            .connection
            .query_row(
                "SELECT t.user_id, u.login_name, u.display_name, t.device_id, d.id, t.expires_at_ms,
                        u.is_active
                 FROM sync_tokens t
                 JOIN sync_users u ON u.id = t.user_id
                 JOIN sync_devices d ON d.id = t.device_id AND d.user_id = t.user_id
                 WHERE t.token_hash = ?1 AND t.revoked_at_ms IS NULL",
                [hash],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((user_id, login_name, display_name, device_id, device_check, expires, active)) =
            row
        else {
            return Err(ServerError::Auth {
                code: "unauthorized",
                message: "a valid login token is required".into(),
            });
        };
        if expires <= now || active == 0 || device_check != device_id {
            return Err(ServerError::Auth {
                code: "unauthorized",
                message: "login token expired or revoked".into(),
            });
        }
        let device_name: String = self.connection.query_row(
            "SELECT name FROM sync_devices WHERE id = ?1",
            [device_id.clone()],
            |row| row.get(0),
        )?;
        let origin = SyncOrigin {
            user_id: parse_uuid(user_id)?,
            login_name,
            display_name,
            device_id: parse_uuid(device_id)?,
            device_name,
        };
        self.connection.execute(
            "UPDATE sync_devices SET last_seen_at_ms = ?2 WHERE id = ?1",
            params![origin.device_id.to_string(), now],
        )?;
        Ok(origin)
    }

    fn operation(&self, op_id: Uuid) -> Result<Option<PulledOperation>, ServerError> {
        let row = self
            .connection
            .query_row(
                "SELECT server_seq, kind, base_hash, base_completed_hash, payload_json,
                    origin_json, received_at_ms, operation_canonical, operation_hash,
                    envelope_extensions_json FROM sync_operations WHERE op_id=?1",
                [op_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, String>(9)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            server_seq,
            kind,
            base_hash,
            base_completed_hash,
            payload,
            origin,
            received_at_ms,
            canonical,
            hash,
            extensions,
        )) = row
        else {
            return Ok(None);
        };
        let envelope = PulledOperation {
            server_seq,
            op_id,
            kind,
            base_hash,
            base_completed_hash,
            payload: serde_json::from_str(&payload)?,
            origin: serde_json::from_str::<StoredOrigin>(&origin)?.into(),
            received_at_ms,
            operation_hash: hash,
            extensions: serde_json::from_str(&extensions)?,
        };
        let identity = envelope.operation().canonical_identity()?;
        if envelope.server_seq <= 0
            || identity.json != canonical
            || identity.hash != envelope.operation_hash
        {
            return Err(ServerError::Invalid(
                "stored operation canonical identity is inconsistent; recovery required".into(),
            ));
        }
        Ok(Some(envelope))
    }

    /// Publish the inventory-committed envelope, never retry-time metadata.
    /// Log replay verifies ALL immutable fields, not only the operation body.
    fn publish(&mut self, publication: &SyncPublication) -> Result<i64, ServerError> {
        if let Some(existing) = self.operation(publication.operation.op_id)? {
            if existing != publication.envelope(existing.server_seq)? {
                return Err(ServerError::Invalid(
                    "publication differs from its existing state-log envelope; recovery required"
                        .into(),
                ));
            }
            return Ok(existing.server_seq);
        }
        let op = &publication.operation;
        let payload = serde_json::to_string(&op.payload)?;
        let identity = op.canonical_identity()?;
        self.connection.execute(
            "INSERT INTO sync_operations(op_id, kind, payload_json, base_hash,
                 base_completed_hash, origin_json, received_at_ms,
                 operation_canonical, operation_hash, envelope_extensions_json)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                op.op_id.to_string(),
                op.kind.as_str(),
                payload,
                op.base_hash,
                op.base_completed_hash,
                serde_json::to_string(&StoredOrigin::from(&publication.origin))?,
                publication.received_at_ms,
                identity.json,
                identity.hash,
                serde_json::to_string(&publication.extensions)?,
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    fn pull(
        &self,
        after: i64,
        limit: usize,
    ) -> Result<(Vec<PulledOperation>, i64, bool), ServerError> {
        let limit = limit.clamp(1, MAX_BATCH) as i64;
        let mut statement = self.connection.prepare(
            "SELECT server_seq, op_id, kind, base_hash, base_completed_hash, payload_json,
                    origin_json, received_at_ms, operation_canonical, operation_hash,
                    envelope_extensions_json
             FROM sync_operations WHERE server_seq > ?1 ORDER BY server_seq ASC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![after, limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, String>(10)?,
            ))
        })?;
        let mut operations = Vec::new();
        let mut next = after;
        let mut bytes = 0usize;
        for row in rows {
            let (
                seq,
                op_id,
                kind,
                base_hash,
                base_completed_hash,
                payload,
                origin,
                received,
                canonical,
                hash,
                extensions,
            ) = row?;
            let page_bytes = payload.len() + origin.len() + extensions.len() + 512;
            if !operations.is_empty() && bytes + page_bytes > MAX_PULL_BYTES {
                break;
            }
            bytes += page_bytes;
            let operation = PulledOperation {
                server_seq: seq,
                op_id: parse_uuid(op_id)?,
                kind,
                base_hash,
                base_completed_hash,
                payload: serde_json::from_str(&payload)?,
                origin: serde_json::from_str::<StoredOrigin>(&origin)?.into(),
                received_at_ms: received,
                operation_hash: hash,
                extensions: serde_json::from_str(&extensions)?,
            };
            let identity = operation.operation().canonical_identity()?;
            if identity.json != canonical || identity.hash != operation.operation_hash {
                return Err(ServerError::Invalid(
                    "stored operation canonical identity is inconsistent; recovery required".into(),
                ));
            }
            operations.push(operation);
            next = next.max(seq);
        }
        let more = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_operations WHERE server_seq > ?1)",
            [next],
            |row| row.get::<_, bool>(0),
        )?;
        Ok((operations, next, more))
    }

    fn revoke_user(&mut self, login_name: &str) -> Result<(), ServerError> {
        let now = now_ms();
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let user_id: Option<String> = tx
            .query_row(
                "SELECT id FROM sync_users WHERE login_name = ?1 COLLATE NOCASE",
                [login_name.trim()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(user_id) = user_id else {
            return Err(ServerError::Invalid("user not found".into()));
        };
        tx.execute(
            "UPDATE sync_users SET is_active = 0 WHERE id = ?1",
            [&user_id],
        )?;
        tx.execute(
            "UPDATE sync_tokens SET revoked_at_ms = ?2 WHERE user_id = ?1 AND revoked_at_ms IS NULL",
            params![user_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn counts(&self) -> Result<(i64, i64), ServerError> {
        let users = self
            .connection
            .query_row("SELECT COUNT(*) FROM sync_users", [], |row| row.get(0))?;
        let seq = self.connection.query_row(
            "SELECT COALESCE(MAX(server_seq), 0) FROM sync_operations",
            [],
            |row| row.get(0),
        )?;
        Ok((users, seq))
    }
}

fn migrate(connection: &mut Connection) -> Result<(), ServerError> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > STATE_SCHEMA {
        return Err(ServerError::FutureSchema(version));
    }
    let tables: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    if version == 0 {
        if !tables.is_empty() {
            return Err(ServerError::ForeignDatabase);
        }
        tx.execute_batch(
            "CREATE TABLE sync_users(
                id TEXT PRIMARY KEY NOT NULL,
                login_name TEXT NOT NULL COLLATE NOCASE UNIQUE,
                display_name TEXT NOT NULL,
                pin_hash TEXT NOT NULL,
                pin_salt TEXT NOT NULL,
                iterations INTEGER NOT NULL,
                is_active INTEGER NOT NULL DEFAULT 1 CHECK(is_active IN (0,1)),
                created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE sync_devices(
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                user_id TEXT NOT NULL REFERENCES sync_users(id),
                created_at_ms INTEGER NOT NULL,
                last_seen_at_ms INTEGER
             );
             CREATE TABLE sync_tokens(
                token_hash TEXT PRIMARY KEY NOT NULL,
                user_id TEXT NOT NULL REFERENCES sync_users(id),
                device_id TEXT NOT NULL REFERENCES sync_devices(id),
                created_at_ms INTEGER NOT NULL,
                expires_at_ms INTEGER NOT NULL,
                revoked_at_ms INTEGER
             );
             CREATE TABLE sync_operations(
                server_seq INTEGER PRIMARY KEY AUTOINCREMENT,
                op_id TEXT NOT NULL UNIQUE,
                kind TEXT NOT NULL,
                base_hash TEXT,
                base_completed_hash TEXT,
                payload_json TEXT NOT NULL,
                origin_json TEXT NOT NULL,
                received_at_ms INTEGER NOT NULL
             );
             CREATE TABLE sync_login_attempts(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                login_name TEXT NOT NULL COLLATE NOCASE,
                failed_at_ms INTEGER NOT NULL
             );
             CREATE INDEX sync_attempts_login ON sync_login_attempts(login_name, failed_at_ms);
             PRAGMA user_version = 2;",
        )?;
    } else {
        if version == 1 {
            tx.execute_batch(
                "ALTER TABLE sync_operations ADD COLUMN base_hash TEXT;
                 ALTER TABLE sync_operations ADD COLUMN base_completed_hash TEXT;
                 PRAGMA user_version = 2;",
            )?;
        }
        for required in [
            "sync_users",
            "sync_devices",
            "sync_tokens",
            "sync_operations",
            "sync_login_attempts",
        ] {
            if !tables.iter().any(|name| name == required) {
                return Err(ServerError::ForeignDatabase);
            }
        }
    }
    if version < 3 {
        tx.execute_batch(STATE_V3_SCHEMA)?;
    }
    // Hash the stored envelope without rewriting a single legacy payload byte.
    // Keyset one row at a time: migration memory is bounded by one historical
    // envelope, not the entire accumulated log. Finish each SELECT before UPDATE.
    let mut after = i64::MIN;
    loop {
        let row = tx
            .query_row(
                "SELECT server_seq, op_id, kind, payload_json, base_hash, base_completed_hash,
                    operation_canonical, operation_hash
             FROM sync_operations WHERE server_seq > ?1 ORDER BY server_seq LIMIT 1",
                [after],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((sequence, op_id, kind, payload, base_hash, base_completed_hash, canonical, hash)) =
            row
        else {
            break;
        };
        if sequence <= 0 {
            return Err(ServerError::Invalid(
                "stored server sequence must be positive; recovery required".into(),
            ));
        }
        after = sequence;
        let op = SyncOperation {
            op_id: parse_uuid(op_id)?,
            kind,
            base_hash,
            base_completed_hash,
            payload: serde_json::from_str(&payload)?,
        };
        let identity = op.canonical_identity()?;
        match (canonical, hash) {
            (None, None) if version < 3 => {
                tx.execute(
                    "UPDATE sync_operations SET operation_canonical = ?2, operation_hash = ?3 WHERE op_id = ?1",
                    params![op.op_id.to_string(), identity.json, identity.hash],
                )?;
            }
            (Some(canonical), Some(hash))
                if canonical == identity.json && hash == identity.hash => {}
            _ => {
                return Err(ServerError::Invalid(
                    "stored operation identity is missing or changed; recovery required".into(),
                ));
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub struct SyncServer {
    state: StateDb,
    inventory: LocalStore,
    token_ttl_ms: i64,
}

impl SyncServer {
    pub fn open(config: &ServerConfig) -> Result<Self, ServerError> {
        let inventory = LocalStore::open(&config.inventory_path)?;
        restrict_permissions(&config.inventory_path, false);
        let mut server = Self {
            state: StateDb::open(&config.state_path)?,
            inventory,
            token_ttl_ms: config.token_ttl_ms,
        };
        server.drain_publications()?;
        Ok(server)
    }

    /// Serialized by the server core mutex. Never ingest a later operation while
    /// an earlier inventory commit is unpublished or lacks its delivery marker.
    fn drain_publications(&mut self) -> Result<(), ServerError> {
        loop {
            let pending = self.inventory.pending_sync_publications(MAX_BATCH)?;
            if pending.is_empty() {
                return Ok(());
            }
            for publication in pending {
                let sequence = self.state.publish(&publication)?;
                self.inventory
                    .mark_sync_published(&publication.operation, sequence)?;
            }
        }
    }

    pub fn add_user(&mut self, login: &str, display: &str, pin: &str) -> Result<Uuid, ServerError> {
        self.state.add_user(login, display, pin)
    }

    pub fn revoke_user(&mut self, login: &str) -> Result<(), ServerError> {
        self.state.revoke_user(login)
    }

    pub fn user_count(&self) -> Result<i64, ServerError> {
        self.state.counts().map(|(users, _)| users)
    }

    pub fn server_seq(&self) -> Result<i64, ServerError> {
        self.state.counts().map(|(_, sequence)| sequence)
    }

    pub fn login(&mut self, request: LoginRequest) -> Result<LoginResponse, ServerError> {
        self.state.login(&request, self.token_ttl_ms)
    }

    pub fn authenticate(&mut self, token: &str) -> Result<SyncOrigin, ServerError> {
        self.state.authenticate(token, now_ms())
    }

    pub fn status(&self, origin: &SyncOrigin) -> Result<StatusResponse, ServerError> {
        self.require_publications_drained()?;
        let (users, seq) = self.state.counts()?;
        Ok(StatusResponse {
            protocol: PROTOCOL.into(),
            server_seq: seq,
            user_id: origin.user_id,
            device_id: origin.device_id,
            users,
            capabilities: Vec::new(),
        })
    }

    pub fn apply(&mut self, op: SyncOperation, origin: SyncOrigin) -> Result<i64, ServerError> {
        self.drain_publications()?;
        if op.op_id.is_nil() {
            return Err(ServerError::Conflict {
                code: "invalid_operation".into(),
                message: "operation id is nil".into(),
                current_revision: None,
                current_completed_revision: None,
            });
        }
        let identity = op.canonical_identity()?;
        if let Some(existing) = self.state.operation(op.op_id)? {
            self.inventory.verify_sync_publication(&existing)?;
            if !existing.extensions.is_empty() {
                return Err(ServerError::Conflict {
                    code: "recovery_required".into(),
                    message: "ordinary acknowledgement cannot discard an authoritative sidecar"
                        .into(),
                    current_revision: None,
                    current_completed_revision: None,
                });
            }
            return if existing.operation().canonical_identity()? == identity {
                Ok(existing.server_seq)
            } else {
                Err(ServerError::Conflict {
                    code: "command_reused".into(),
                    message: "operation id was already used with a different payload".into(),
                    current_revision: None,
                    current_completed_revision: None,
                })
            };
        }
        if !is_document_kind(&op.kind) {
            return Err(ServerError::Conflict {
                code: "capability_unavailable".into(),
                message: "this transport checkpoint does not support commercial posting".into(),
                current_revision: None,
                current_completed_revision: None,
            });
        }
        match self
            .inventory
            .stage_sync_publication(&op, &origin, now_ms())
        {
            Ok(()) => {}
            Err(StorageError::StaleRevision {
                current_revision, ..
            }) => {
                return Err(ServerError::Conflict {
                    code: "stale_revision".into(),
                    message: "document changed on the server; pull and review before retrying"
                        .into(),
                    current_revision: Some(current_revision),
                    current_completed_revision: None,
                });
            }
            Err(StorageError::StaleCompletion {
                current_completed_revision,
                ..
            }) => {
                return Err(ServerError::Conflict {
                    code: "stale_completion".into(),
                    message:
                        "completed bill changed on the server; pull and review before retrying"
                            .into(),
                    current_revision: None,
                    current_completed_revision: Some(current_completed_revision),
                });
            }
            Err(StorageError::SyncConflict(message)) => {
                if message.contains("recovery required") {
                    return Err(ServerError::Conflict {
                        code: "recovery_required".into(),
                        message,
                        current_revision: None,
                        current_completed_revision: None,
                    });
                }
                return Err(ServerError::Conflict {
                    code: "catalog_conflict".into(),
                    message,
                    current_revision: None,
                    current_completed_revision: None,
                });
            }
            Err(StorageError::CommandReused { .. }) => {
                return Err(ServerError::Conflict {
                    code: "command_reused".into(),
                    message: "operation id was already used with different content".into(),
                    current_revision: None,
                    current_completed_revision: None,
                });
            }
            Err(StorageError::SyncDiverged(message)) => {
                return Err(ServerError::Conflict {
                    code: "stale_base".into(),
                    message,
                    current_revision: None,
                    current_completed_revision: None,
                });
            }
            Err(StorageError::Busy) => {
                return Err(ServerError::Conflict {
                    code: "busy".into(),
                    message: "server database is busy; retry later".into(),
                    current_revision: None,
                    current_completed_revision: None,
                });
            }
            Err(error) => {
                if matches!(
                    error,
                    StorageError::Sqlite(_) | StorageError::CorruptDocument(_)
                ) {
                    return Err(ServerError::Storage(error));
                }
                return Err(ServerError::Conflict {
                    code: "invalid_operation".into(),
                    message: error.to_string(),
                    current_revision: None,
                    current_completed_revision: None,
                });
            }
        }
        self.drain_publications()?;
        self.state
            .operation(op.op_id)?
            .map(|envelope| envelope.server_seq)
            .ok_or_else(|| {
                ServerError::Invalid(
                    "committed publication has no state-log record; recovery required".into(),
                )
            })
    }

    pub fn push(
        &mut self,
        request: PushRequest,
        origin: SyncOrigin,
    ) -> Result<PushResponse, ServerError> {
        if request.protocol != PROTOCOL {
            return Err(ServerError::PeerUpgradeRequired(request.protocol));
        }
        if request.operations.len() > MAX_BATCH {
            return Err(ServerError::Invalid(format!(
                "at most {MAX_BATCH} operations per push"
            )));
        }
        let mut ids = BTreeSet::new();
        if request
            .operations
            .iter()
            .any(|operation| !ids.insert(operation.op_id))
        {
            return Err(ServerError::Invalid(
                "a push contains duplicate operation ids".into(),
            ));
        }
        let mut accepted = Vec::new();
        let mut conflicts = Vec::new();
        for operation in request.operations {
            let op_id = operation.op_id;
            let operation_hash = operation.canonical_identity()?.hash;
            if serde_json::to_vec(&operation.payload)
                .map(|value| value.len() > MAX_OPERATION_BYTES)
                .unwrap_or(true)
            {
                conflicts.push(RejectedOperation {
                    op_id,
                    code: "too_large".into(),
                    message: "operation payload is too large".into(),
                    current_revision: None,
                    current_completed_revision: None,
                });
                continue;
            }
            match self.apply(operation, origin.clone()) {
                Ok(server_seq) => accepted.push(AcceptedOperation {
                    op_id,
                    server_seq,
                    operation_hash,
                    extensions: BTreeMap::new(),
                }),
                Err(ServerError::Conflict {
                    code,
                    message,
                    current_revision,
                    current_completed_revision,
                }) => conflicts.push(RejectedOperation {
                    op_id,
                    code,
                    message,
                    current_revision,
                    current_completed_revision,
                }),
                Err(error) => {
                    conflicts.push(RejectedOperation {
                        op_id,
                        code: "server_error".into(),
                        message: error.to_string(),
                        current_revision: None,
                        current_completed_revision: None,
                    });
                }
            }
        }
        let (_, server_seq) = self.state.counts()?;
        Ok(PushResponse {
            protocol: PROTOCOL.into(),
            accepted,
            conflicts,
            server_seq,
        })
    }

    pub fn pull(&self, after: i64, limit: usize) -> Result<PullResponse, ServerError> {
        self.require_publications_drained()?;
        if after < 0 {
            return Err(ServerError::Invalid(
                "pull cursor must not be negative".into(),
            ));
        }
        let (operations, next_seq, more) = self.state.pull(after, limit)?;
        Ok(PullResponse {
            protocol: PROTOCOL.into(),
            operations,
            next_seq,
            more,
        })
    }

    fn require_publications_drained(&self) -> Result<(), ServerError> {
        if !self.inventory.pending_sync_publications(1)?.is_empty() {
            return Err(ServerError::Conflict {
                code: "recovery_required".into(),
                message: "an inventory publication is pending; retry/reopen before service".into(),
                current_revision: None,
                current_completed_revision: None,
            });
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct Health {
    ok: bool,
    protocol: &'static str,
    service: &'static str,
}

pub fn serve(config: ServerConfig) -> Result<(), ServerError> {
    let listener = TcpListener::bind(&config.bind)?;
    serve_on(listener, config)
}

/// Serve on an already bound listener. Useful for tests and for supervisors
/// that bind the socket themselves.
pub fn serve_on(listener: TcpListener, config: ServerConfig) -> Result<(), ServerError> {
    let server = Arc::new(Mutex::new(SyncServer::open(&config)?));
    let address = listener
        .local_addr()
        .map(|value| value.to_string())
        .unwrap_or_else(|_| config.bind.clone());
    println!(
        "Jainam sync server listening on {address} (state {}, inventory {})",
        config.state_path.display(),
        config.inventory_path.display()
    );
    serve_shared(listener, server, Arc::new(AtomicBool::new(false)))
}

/// Serve from an already opened core. Used by the desktop Server panel so it
/// can manage users and stop the listener without a separate process.
pub fn serve_shared(
    listener: TcpListener,
    server: Arc<Mutex<SyncServer>>,
    stop: Arc<AtomicBool>,
) -> Result<(), ServerError> {
    listener.set_nonblocking(true)?;
    let active = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if active.fetch_add(1, Ordering::SeqCst) >= 64 {
                    active.fetch_sub(1, Ordering::SeqCst);
                    let mut stream = stream;
                    let _ = write_response(
                        &mut stream,
                        503,
                        &json!({"error":"server busy","code":"busy"}),
                    );
                    continue;
                }
                let server = Arc::clone(&server);
                let active = Arc::clone(&active);
                std::thread::spawn(move || {
                    struct Guard(Arc<AtomicUsize>);
                    impl Drop for Guard {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    let _guard = Guard(active);
                    if let Err(error) = handle_connection(stream, server) {
                        eprintln!("sync connection error: {error}");
                    }
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(ServerError::Io(error)),
        }
    }
    Ok(())
}

struct HttpRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn handle_connection(
    mut stream: TcpStream,
    server: Arc<Mutex<SyncServer>>,
) -> Result<(), ServerError> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let request = match read_request(&mut stream) {
        Ok(request) => request,
        // A readiness probe may connect and close without sending anything.
        Err(ServerError::Invalid(message)) if message == "empty request" => return Ok(()),
        Err(error) => return Err(error),
    };
    let (status, body) = route(&server, &request);
    write_response(&mut stream, status, &body)?;
    Ok(())
}

fn read_request(stream: &mut TcpStream) -> Result<HttpRequest, ServerError> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    if read_line_limited(&mut reader, &mut request_line, 8192)? == 0 {
        return Err(ServerError::Invalid("empty request".into()));
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    if method.is_empty() || target.is_empty() {
        return Err(ServerError::Invalid("malformed request line".into()));
    }
    let mut headers = HashMap::new();
    let mut header_bytes = 0usize;
    loop {
        let mut line = String::new();
        let read = read_line_limited(&mut reader, &mut line, 8192)?;
        if read == 0 {
            return Err(ServerError::Invalid("connection closed in headers".into()));
        }
        header_bytes += read;
        if header_bytes > 64 * 1024 {
            return Err(ServerError::Invalid("headers too large".into()));
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    if length > MAX_BODY_BYTES {
        return Err(ServerError::Invalid("request body too large".into()));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(HttpRequest {
        method,
        target,
        headers,
        body,
    })
}

fn read_line_limited(
    reader: &mut BufReader<&mut TcpStream>,
    line: &mut String,
    limit: usize,
) -> std::io::Result<usize> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        if let Some(newline) = available.iter().position(|byte| *byte == b'\n') {
            let take = newline + 1;
            if bytes.len() + take > limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "HTTP line is too long",
                ));
            }
            bytes.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        if bytes.len() + available.len() > limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP line is too long",
            ));
        }
        let take = available.len();
        bytes.extend_from_slice(available);
        reader.consume(take);
    }
    let read = bytes.len();
    *line = String::from_utf8_lossy(&bytes).into_owned();
    Ok(read)
}

fn lock_server(server: &Arc<Mutex<SyncServer>>) -> MutexGuard<'_, SyncServer> {
    server
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn route(server: &Arc<Mutex<SyncServer>>, request: &HttpRequest) -> (u16, Value) {
    let (path, query) = request
        .target
        .split_once('?')
        .map(|(path, query)| (path, query))
        .unwrap_or((request.target.as_str(), ""));
    if request.method == "GET" && path == "/health" {
        return (
            200,
            serde_json::to_value(Health {
                ok: true,
                protocol: PROTOCOL,
                service: "jainam-sync",
            })
            .unwrap_or(Value::Null),
        );
    }
    if path.starts_with("/v1/") {
        return error_response(
            426,
            "peer_upgrade_required",
            format!("upgrade all counters: this server requires {PROTOCOL}"),
        );
    }
    if request.method == "POST" && path == "/v2/login" {
        let login: LoginRequest = match serde_json::from_slice(&request.body) {
            Ok(value) => value,
            Err(error) => return error_response(400, "invalid_request", error.to_string()),
        };
        let mut core = lock_server(server);
        return match core.login(login) {
            Ok(response) => (200, serde_json::to_value(response).unwrap_or(Value::Null)),
            Err(error) => server_error(error),
        };
    }
    let token = match request.headers.get("authorization").and_then(|value| {
        value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
            .map(str::trim)
    }) {
        Some(token) if !token.is_empty() => token,
        _ => {
            return error_response(401, "unauthorized", "a valid login token is required");
        }
    };
    let origin = {
        let mut core = lock_server(server);
        match core.authenticate(token) {
            Ok(origin) => origin,
            Err(error) => return server_error(error),
        }
    };
    match (request.method.as_str(), path) {
        ("GET", "/v2/status") => {
            let mut core = lock_server(server);
            if let Err(error) = core.drain_publications() {
                return server_error(error);
            }
            match core.status(&origin) {
                Ok(response) => (200, serde_json::to_value(response).unwrap_or(Value::Null)),
                Err(error) => server_error(error),
            }
        }
        ("GET", "/v2/pull") => {
            let after = query_value(query, "after")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(0);
            let limit = query_value(query, "limit")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(MAX_BATCH);
            let mut core = lock_server(server);
            if let Err(error) = core.drain_publications() {
                return server_error(error);
            }
            match core.pull(after, limit) {
                Ok(response) => (200, serde_json::to_value(response).unwrap_or(Value::Null)),
                Err(error) => server_error(error),
            }
        }
        ("POST", "/v2/push") => {
            let push: PushRequest = match serde_json::from_slice(&request.body) {
                Ok(value) => value,
                Err(error) => return error_response(400, "invalid_request", error.to_string()),
            };
            let mut core = lock_server(server);
            match core.push(push, origin) {
                Ok(response) => (200, serde_json::to_value(response).unwrap_or(Value::Null)),
                Err(error) => server_error(error),
            }
        }
        _ => error_response(404, "not_found", "unknown endpoint"),
    }
}

fn server_error(error: ServerError) -> (u16, Value) {
    match error {
        ServerError::Auth { code, message } => {
            let status = if code == "locked" { 429 } else { 401 };
            error_response(status, code, message)
        }
        ServerError::Invalid(message) => error_response(400, "invalid_request", message),
        ServerError::PeerUpgradeRequired(protocol) => error_response(
            426,
            "peer_upgrade_required",
            format!("this server requires {PROTOCOL}, not {protocol}"),
        ),
        ServerError::Conflict { code, message, .. } => error_response(409, &code, message),
        other => error_response(500, "server_error", other.to_string()),
    }
}

fn error_response(status: u16, code: &str, message: impl Into<String>) -> (u16, Value) {
    (
        status,
        serde_json::to_value(ErrorResponse::new(code, message)).unwrap_or(Value::Null),
    )
}

fn write_response(stream: &mut TcpStream, status: u16, body: &Value) -> Result<(), ServerError> {
    let bytes = serde_json::to_vec(body)?;
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then_some(value)
    })
}

fn validate_pin(pin: &str) -> Result<(), ServerError> {
    if !(6..=12).contains(&pin.len()) || !pin.bytes().all(|ch| ch.is_ascii_digit()) {
        return Err(ServerError::Invalid("PIN must be 6-12 digits".into()));
    }
    Ok(())
}

fn hash_pin(pin: &str, salt: &[u8], iterations: u32) -> Vec<u8> {
    let mut output = vec![0u8; 32];
    pbkdf2_hmac::<Sha256>(pin.as_bytes(), salt, iterations, &mut output);
    output
}

fn verify_pin(pin: &str, salt: &[u8], expected: &[u8], iterations: u32) -> bool {
    if expected.len() != 32 || salt.is_empty() {
        return false;
    }
    let actual = hash_pin(pin, salt, iterations);
    constant_time_eq(&actual, expected)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

fn token_hash(token: &str) -> String {
    BASE64.encode(Sha256::digest(token.as_bytes()))
}

fn restrict_permissions(path: &Path, directory: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if directory { 0o700 } else { 0o600 };
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (path, directory);
    }
}

fn random_bytes(length: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(length);
    while bytes.len() < length {
        bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    }
    bytes.truncate(length);
    bytes
}

fn parse_uuid(value: String) -> rusqlite::Result<Uuid> {
    Uuid::parse_str(&value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let root = PathBuf::from("/tmp/opencode").join(format!("jainam-sync-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root.join(name)
    }

    #[test]
    fn pin_validation_and_hash_round_trip() {
        assert!(validate_pin("123456").is_ok());
        assert!(validate_pin("12345").is_err());
        assert!(validate_pin("1234567890123").is_err());
        assert!(validate_pin("12a456").is_err());
        let salt = random_bytes(16);
        let hash = hash_pin("123456", &salt, 1000);
        assert!(verify_pin("123456", &salt, &hash, 1000));
        assert!(!verify_pin("123457", &salt, &hash, 1000));
    }

    #[test]
    fn token_hash_is_deterministic_and_not_the_token() {
        let token = "secret-token";
        assert_eq!(token_hash(token), token_hash(token));
        assert_ne!(token_hash(token), token);
    }

    #[test]
    fn state_login_registers_device_and_authenticates() {
        let path = temp_path("state.sqlite3");
        let mut state = StateDb::open(&path).unwrap();
        state.add_user("owner", "Owner", "123456").unwrap();
        let request = LoginRequest {
            login_name: "owner".into(),
            pin: "123456".into(),
            device_id: Uuid::new_v4(),
            device_name: "Counter".into(),
        };
        let response = state.login(&request, TOKEN_TTL_MS).unwrap();
        let origin = state.authenticate(&response.token, now_ms()).unwrap();
        assert_eq!(origin.login_name, "owner");
        assert_eq!(origin.device_name, "Counter");
    }

    #[test]
    fn wrong_pin_locks_after_repeated_failures() {
        let path = temp_path("state.sqlite3");
        let mut state = StateDb::open(&path).unwrap();
        state.add_user("owner", "Owner", "123456").unwrap();
        let request = |pin: &str| LoginRequest {
            login_name: "owner".into(),
            pin: pin.into(),
            device_id: Uuid::new_v4(),
            device_name: "Counter".into(),
        };
        for _ in 0..MAX_FAILURES {
            assert!(state.login(&request("000000"), TOKEN_TTL_MS).is_err());
        }
        assert!(matches!(
            state.login(&request("123456"), TOKEN_TTL_MS),
            Err(ServerError::Auth { code: "locked", .. })
        ));
    }
}

#[cfg(test)]
mod expiry_tests {
    use super::*;

    #[test]
    fn expired_tokens_are_rejected() {
        let root = std::path::PathBuf::from("/tmp/opencode")
            .join(format!("jainam-sync-expiry-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let mut state = StateDb::open(&root.join("state.sqlite3")).unwrap();
        state.add_user("owner", "Owner", "123456").unwrap();
        let response = state
            .login(
                &LoginRequest {
                    login_name: "owner".into(),
                    pin: "123456".into(),
                    device_id: Uuid::new_v4(),
                    device_name: "Counter".into(),
                },
                TOKEN_TTL_MS,
            )
            .unwrap();
        assert!(state.authenticate(&response.token, now_ms()).is_ok());
        assert!(
            state
                .authenticate(&response.token, response.expires_at_ms + 1)
                .is_err()
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod shared_tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn shared_server_stops_cleanly() {
        let root = std::path::PathBuf::from("/tmp/opencode")
            .join(format!("jainam-sync-stop-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let config = ServerConfig::new(root.join("state.sqlite3"), root.join("inventory.sqlite3"));
        let core = Arc::new(Mutex::new(SyncServer::open(&config).unwrap()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            serve_shared(listener, core, thread_stop).unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(80));
        stop.store(true, Ordering::SeqCst);
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
}
