//! Sync client transport and replication loop.
//!
//! The client speaks HTTP/1.1 with JSON. TLS is intentionally not built in:
//! use a trusted LAN or terminate TLS with a reverse proxy; an `https://` URL is
//! rejected rather than silently downgraded.

use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use crate::storage::{LocalStore, StorageError};
use crate::sync_protocol::{
    ErrorResponse, LoginRequest, LoginResponse, MAX_BATCH, MAX_BODY_BYTES, MAX_PUSH_BYTES,
    PROTOCOL, PullResponse, PushRequest, PushResponse, StatusResponse, SyncOperation, SyncOrigin,
};

#[derive(Debug)]
pub enum SyncError {
    Io(std::io::Error),
    Json(serde_json::Error),
    Url(String),
    Http {
        status: u16,
        code: String,
        message: String,
    },
    Protocol(String),
    Storage(StorageError),
}

impl fmt::Display for SyncError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "network error: {error}"),
            Self::Json(error) => write!(formatter, "JSON error: {error}"),
            Self::Url(message) => formatter.write_str(message),
            Self::Http {
                status,
                code,
                message,
            } => write!(
                formatter,
                "server rejected request ({status} {code}): {message}"
            ),
            Self::Protocol(message) => formatter.write_str(message),
            Self::Storage(error) => write!(formatter, "local database error: {error}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<std::io::Error> for SyncError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<serde_json::Error> for SyncError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

impl From<StorageError> for SyncError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

#[derive(Clone, Debug)]
struct Endpoint {
    host: String,
    port: u16,
    prefix: String,
}

fn parse_endpoint(url: &str) -> Result<Endpoint, SyncError> {
    let url = url.trim().trim_end_matches('/');
    let Some(rest) = url.strip_prefix("http://") else {
        if url.starts_with("https://") {
            return Err(SyncError::Url(
                "https is not built in; use a trusted LAN http address or terminate TLS with a reverse proxy".into(),
            ));
        }
        return Err(SyncError::Url(
            "server URL must start with http:// (for example http://192.168.1.10:8787)".into(),
        ));
    };
    let (authority, prefix) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{}", path.trim_end_matches('/'))),
        None => (rest, String::new()),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(SyncError::Url("server URL has no valid host".into()));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !hub_is_ipv6(host) => {
            let port = port
                .parse::<u16>()
                .map_err(|_| SyncError::Url("server port is invalid".into()))?;
            (host.to_string(), port)
        }
        _ => (authority.to_string(), 80),
    };
    if host.is_empty() {
        return Err(SyncError::Url("server URL has no valid host".into()));
    }
    Ok(Endpoint { host, port, prefix })
}

fn hub_is_ipv6(host: &str) -> bool {
    host.contains(':') && !host.starts_with('[')
}

fn http_json<T: DeserializeOwned>(
    method: &str,
    endpoint: &Endpoint,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> Result<(u16, T), SyncError> {
    let mut stream = TcpStream::connect((endpoint.host.as_str(), endpoint.port))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;

    let payload = match body {
        Some(value) => serde_json::to_vec(value)?,
        None => Vec::new(),
    };
    if payload.len() > MAX_BODY_BYTES {
        return Err(SyncError::Protocol("request body is too large".into()));
    }
    let host_header = if endpoint.port == 80 {
        endpoint.host.clone()
    } else {
        format!("{}:{}", endpoint.host, endpoint.port)
    };
    let mut request = format!(
        "{method} {}{path} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\nAccept: application/json\r\n",
        endpoint.prefix
    );
    if !payload.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
        request.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes())?;
    if !payload.is_empty() {
        stream.write_all(&payload)?;
    }
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line)?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| SyncError::Protocol("server returned an invalid status line".into()))?;
    let mut content_length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(SyncError::Protocol(
                "connection closed before headers ended".into(),
            ));
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let length = content_length
        .ok_or_else(|| SyncError::Protocol("server response has no Content-Length".into()))?;
    if length > MAX_BODY_BYTES {
        return Err(SyncError::Protocol("server response is too large".into()));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;

    if (200..300).contains(&status) {
        Ok((status, serde_json::from_slice(&body)?))
    } else {
        let error: ErrorResponse = serde_json::from_slice(&body)
            .unwrap_or_else(|_| ErrorResponse::new("http_error", String::from_utf8_lossy(&body)));
        Err(SyncError::Http {
            status,
            code: error.code,
            message: error.error,
        })
    }
}

#[derive(Clone, Debug)]
pub struct SyncClient {
    endpoint: Endpoint,
    base_url: String,
    pub token: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub device_id: Uuid,
    pub device_name: String,
}

impl SyncClient {
    pub fn new(server_url: &str, device_id: Uuid, device_name: &str) -> Result<Self, SyncError> {
        Ok(Self {
            endpoint: parse_endpoint(server_url)?,
            base_url: server_url.trim_end_matches('/').to_string(),
            token: None,
            expires_at_ms: None,
            device_id,
            device_name: device_name.to_string(),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn login(&mut self, login_name: &str, pin: &str) -> Result<LoginResponse, SyncError> {
        let body = serde_json::to_value(LoginRequest {
            login_name: login_name.trim().to_string(),
            pin: pin.to_string(),
            device_id: self.device_id,
            device_name: self.device_name.clone(),
        })?;
        let (_, response): (u16, LoginResponse) =
            http_json("POST", &self.endpoint, "/v1/login", None, Some(&body))?;
        if response.protocol != PROTOCOL {
            return Err(SyncError::Protocol(format!(
                "server speaks {} but this client speaks {PROTOCOL}",
                response.protocol
            )));
        }
        self.token = Some(response.token.clone());
        self.expires_at_ms = Some(response.expires_at_ms);
        Ok(response)
    }

    pub fn set_token(&mut self, token: String, expires_at_ms: i64) {
        self.token = Some(token);
        self.expires_at_ms = Some(expires_at_ms);
    }

    pub fn token_valid(&self, now_ms: i64) -> bool {
        self.token.is_some() && self.expires_at_ms.is_some_and(|value| value > now_ms)
    }

    fn auth_token(&self) -> Result<&str, SyncError> {
        self.token
            .as_deref()
            .ok_or_else(|| SyncError::Protocol("not logged in".into()))
    }

    pub fn push(&mut self, operations: Vec<SyncOperation>) -> Result<PushResponse, SyncError> {
        if operations.len() > MAX_BATCH {
            return Err(SyncError::Protocol(format!(
                "at most {MAX_BATCH} operations may be pushed at once"
            )));
        }
        let body = serde_json::to_value(PushRequest {
            protocol: PROTOCOL.into(),
            operations,
        })?;
        let token = self.auth_token()?.to_string();
        let (_, response): (u16, PushResponse) = http_json(
            "POST",
            &self.endpoint,
            "/v1/push",
            Some(&token),
            Some(&body),
        )?;
        if response.protocol != PROTOCOL {
            return Err(SyncError::Protocol(format!(
                "server speaks {} but this client speaks {PROTOCOL}",
                response.protocol
            )));
        }
        Ok(response)
    }

    pub fn pull(&mut self, after: i64) -> Result<PullResponse, SyncError> {
        let token = self.auth_token()?.to_string();
        let path = format!("/v1/pull?after={after}&limit={MAX_BATCH}");
        let (_, mut response): (u16, PullResponse) =
            http_json("GET", &self.endpoint, &path, Some(&token), None)?;
        if response.protocol != PROTOCOL {
            return Err(SyncError::Protocol(format!(
                "server speaks {} but this client speaks {PROTOCOL}",
                response.protocol
            )));
        }
        if response.operations.len() > MAX_BATCH {
            return Err(SyncError::Protocol(
                "server returned too many operations".into(),
            ));
        }
        if let Some(last) = response.operations.last() {
            response.next_seq = response.next_seq.max(last.server_seq);
        }
        Ok(response)
    }

    pub fn status(&mut self) -> Result<StatusResponse, SyncError> {
        let token = self.auth_token()?.to_string();
        let (_, response): (u16, StatusResponse) =
            http_json("GET", &self.endpoint, "/v1/status", Some(&token), None)?;
        if response.protocol != PROTOCOL {
            return Err(SyncError::Protocol(format!(
                "server speaks {} but this client speaks {PROTOCOL}",
                response.protocol
            )));
        }
        Ok(response)
    }
}

/// Result of one replication run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncRunSummary {
    pub pushed: usize,
    pub pulled: usize,
    pub conflicts: usize,
    pub cursor: i64,
}

/// Push local pending operations, then pull and apply server operations.
///
/// Every applied/pushed operation is marked seen; conflicts are stored and do
/// not delete local input. Pulled operations that fail to apply are recorded and
/// the cursor advances so unrelated documents can still replicate.
pub fn run_sync(
    store: &mut LocalStore,
    client: &mut SyncClient,
) -> Result<SyncRunSummary, SyncError> {
    let mut summary = SyncRunSummary {
        cursor: store.sync_cursor()?,
        ..SyncRunSummary::default()
    };

    loop {
        let pending = store.pending_sync_operations(MAX_BATCH)?;
        if pending.is_empty() {
            break;
        }
        let mut operations = Vec::with_capacity(pending.len());
        let mut bytes = 0usize;
        for row in &pending {
            if !operations.is_empty() && bytes + row.payload_json.len() > MAX_PUSH_BYTES {
                break;
            }
            bytes += row.payload_json.len();
            let payload: Value = serde_json::from_str(&row.payload_json)?;
            operations.push(SyncOperation {
                op_id: row.op_id,
                kind: row.kind.clone(),
                base_hash: row.base_hash.clone(),
                base_completed_hash: row.base_completed_hash.clone(),
                payload,
            });
        }
        let mut pending = pending;
        pending.truncate(operations.len());
        let response = client.push(operations)?;
        let mut accepted = Vec::new();
        let mut transient = None;
        for item in &response.accepted {
            accepted.push((item.op_id, item.server_seq));
            summary.pushed += 1;
        }
        for conflict in &response.conflicts {
            if conflict.code == "busy" || conflict.code == "server_error" {
                transient = Some(format!("{}: {}", conflict.code, conflict.message));
                continue;
            }
            let payload = pending
                .iter()
                .find(|row| row.op_id == conflict.op_id)
                .map(|row| row.payload_json.clone())
                .unwrap_or_else(|| "null".into());
            let kind = pending
                .iter()
                .find(|row| row.op_id == conflict.op_id)
                .map(|row| row.kind.clone())
                .unwrap_or_default();
            store.record_sync_conflict(&crate::storage::SyncConflictRecord {
                op_id: conflict.op_id,
                kind,
                payload_json: payload,
                reason: format!("{}: {}", conflict.code, conflict.message),
                created_at_ms: now_ms(),
                document_id: pending
                    .iter()
                    .find(|row| row.op_id == conflict.op_id)
                    .map(|row| row.document_id),
                current_revision: conflict.current_revision,
                current_completed_revision: conflict.current_completed_revision,
            })?;
            summary.conflicts += 1;
        }
        store.mark_sync_accepted(&accepted)?;
        if accepted.len() + response.conflicts.len() != pending.len() {
            return Err(SyncError::Protocol(
                "server did not report a result for every pushed operation".into(),
            ));
        }
        if let Some(message) = transient {
            return Err(SyncError::Protocol(format!(
                "server temporarily unavailable for some operations ({message}); retry later"
            )));
        }
        if accepted.is_empty() && response.conflicts.is_empty() {
            return Err(SyncError::Protocol(
                "server returned no result for the pushed operations".into(),
            ));
        }
        if response.conflicts.is_empty() {
            continue;
        }
        // Conflicted rows are excluded on the next query; this prevents a loop.
        if response.accepted.is_empty() && pending.len() == response.conflicts.len() {
            break;
        }
    }

    loop {
        let response = client.pull(summary.cursor)?;
        if response.operations.is_empty() {
            break;
        }
        for operation in response.operations {
            match store.apply_sync_operation(
                &SyncOperation {
                    op_id: operation.op_id,
                    kind: operation.kind.clone(),
                    base_hash: operation.base_hash.clone(),
                    base_completed_hash: operation.base_completed_hash.clone(),
                    payload: operation.payload.clone(),
                },
                &operation.origin,
            ) {
                Ok(()) => {
                    store.mark_sync_accepted(&[(operation.op_id, operation.server_seq)])?;
                    summary.pulled += 1;
                    summary.cursor = summary.cursor.max(operation.server_seq);
                }
                Err(StorageError::Busy) => {
                    return Err(SyncError::Storage(StorageError::Busy));
                }
                Err(error) => {
                    store.record_sync_conflict(&crate::storage::SyncConflictRecord {
                        op_id: operation.op_id,
                        kind: operation.kind.clone(),
                        payload_json: serde_json::to_string(&serde_json::json!({
                            "operation": {
                                "op_id": operation.op_id,
                                "kind": operation.kind,
                                "payload": operation.payload,
                            },
                            "origin": operation.origin,
                            "server_seq": operation.server_seq,
                        }))?,
                        reason: error.to_string(),
                        created_at_ms: now_ms(),
                        document_id: operation_document_id(&operation.payload),
                        current_revision: match &error {
                            StorageError::StaleRevision {
                                current_revision, ..
                            } => Some(*current_revision),
                            _ => None,
                        },
                        current_completed_revision: match &error {
                            StorageError::StaleCompletion {
                                current_completed_revision,
                                ..
                            } => Some(*current_completed_revision),
                            _ => None,
                        },
                    })?;
                    summary.conflicts += 1;
                    summary.cursor = summary.cursor.max(operation.server_seq);
                }
            }
        }
        store.set_sync_cursor(summary.cursor)?;
        if !response.more {
            break;
        }
    }
    store.set_sync_cursor(summary.cursor)?;
    Ok(summary)
}

/// Retry pulled operations that were previously recorded as conflicts.
///
/// Push-side conflicts contain only the local request and cannot be applied
/// until the user reviews them; they are skipped. Pulled conflicts contain the
/// original operation and origin, so they can be re-applied after local data is
/// reconciled.
pub fn retry_conflicts(store: &mut LocalStore) -> Result<(usize, usize), SyncError> {
    let mut applied = 0usize;
    let mut skipped = 0usize;
    for conflict in store.sync_conflicts()? {
        let Ok(value) = serde_json::from_str::<Value>(&conflict.payload_json) else {
            skipped += 1;
            continue;
        };
        let (Some(operation), Some(origin)) = (value.get("operation"), value.get("origin")) else {
            skipped += 1;
            continue;
        };
        let Ok(operation) = serde_json::from_value::<SyncOperation>(operation.clone()) else {
            skipped += 1;
            continue;
        };
        let Ok(origin) = serde_json::from_value::<SyncOrigin>(origin.clone()) else {
            skipped += 1;
            continue;
        };
        match store.apply_sync_operation(&operation, &origin) {
            Ok(()) => {
                let seq = value.get("server_seq").and_then(Value::as_i64).unwrap_or(0);
                store.mark_sync_accepted(&[(operation.op_id, seq)])?;
                store.clear_sync_conflict(conflict.op_id)?;
                applied += 1;
            }
            Err(_) => skipped += 1,
        }
    }
    Ok((applied, skipped))
}

fn operation_document_id(payload: &Value) -> Option<Uuid> {
    payload
        .pointer("/capture/document_id")
        .or_else(|| payload.get("document_id"))
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())
}

/// Result of one GUI/CLI replication run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncOutcome {
    pub summary: SyncRunSummary,
    pub server_seq: Option<i64>,
    pub pending: usize,
    pub conflicts: Vec<crate::storage::SyncConflictRecord>,
}

/// Store the login token and connection identity without ever storing the PIN.
pub fn login_database(
    database: &Path,
    server: &str,
    login: &str,
    pin: &str,
    device_id: Uuid,
    device_name: &str,
) -> Result<LoginResponse, SyncError> {
    let mut store = LocalStore::open(database)?;
    let mut client = SyncClient::new(server, device_id, device_name)?;
    let response = client.login(login, pin)?;
    store.sync_state_set("sync_server", server)?;
    store.sync_state_set("sync_login", login)?;
    store.sync_state_set("sync_device_id", &device_id.to_string())?;
    store.sync_state_set("sync_device_name", device_name)?;
    store.sync_state_set("sync_token", &response.token)?;
    store.sync_state_set(
        "sync_token_expires_at_ms",
        &response.expires_at_ms.to_string(),
    )?;
    Ok(response)
}

/// Synchronize one database using a cached token, or a supplied PIN when the
/// token is missing/expired. Used by both the CLI and the GPUI panel.
pub fn sync_database(
    database: &Path,
    server: &str,
    login: &str,
    pin: Option<&str>,
    device_id: Uuid,
    device_name: &str,
) -> Result<SyncOutcome, SyncError> {
    let mut store = LocalStore::open(database)?;
    let mut client = SyncClient::new(server, device_id, device_name)?;
    let same_connection = store.sync_state_get("sync_server")?.as_deref() == Some(server)
        && store.sync_state_get("sync_login")?.as_deref() == Some(login);
    if same_connection {
        if let (Some(token), Some(expiry)) = (
            store.sync_state_get("sync_token")?,
            store
                .sync_state_get("sync_token_expires_at_ms")?
                .and_then(|value| value.parse::<i64>().ok()),
        ) {
            if expiry > now_ms() {
                client.set_token(token, expiry);
            }
        }
    }
    if !client.token_valid(now_ms()) {
        let pin = pin.ok_or_else(|| {
            SyncError::Protocol("sign in to the sync server before syncing".into())
        })?;
        let response = client.login(login, pin)?;
        store.sync_state_set("sync_server", server)?;
        store.sync_state_set("sync_login", login)?;
        store.sync_state_set("sync_device_id", &device_id.to_string())?;
        store.sync_state_set("sync_device_name", device_name)?;
        store.sync_state_set("sync_token", &response.token)?;
        store.sync_state_set(
            "sync_token_expires_at_ms",
            &response.expires_at_ms.to_string(),
        )?;
    }
    let summary = run_sync(&mut store, &mut client)?;
    let status = client.status().ok();
    let server_seq = status.map(|status| status.server_seq);
    let pending = store.pending_sync_operations(200)?.len();
    let conflicts = store.sync_conflicts()?;
    Ok(SyncOutcome {
        summary,
        server_seq,
        pending,
        conflicts,
    })
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_parsing_accepts_lan_and_paths() {
        let endpoint = parse_endpoint("http://192.168.1.10:8787").unwrap();
        assert_eq!(
            (endpoint.host.as_str(), endpoint.port),
            ("192.168.1.10", 8787)
        );
        assert_eq!(endpoint.prefix, "");
        let endpoint = parse_endpoint("http://shop.local/prefix/").unwrap();
        assert_eq!((endpoint.host.as_str(), endpoint.port), ("shop.local", 80));
        assert_eq!(endpoint.prefix, "/prefix");
    }

    #[test]
    fn endpoint_parsing_rejects_https_and_missing_host() {
        assert!(matches!(
            parse_endpoint("https://example"),
            Err(SyncError::Url(_))
        ));
        assert!(matches!(parse_endpoint("http://"), Err(SyncError::Url(_))));
        assert!(matches!(
            parse_endpoint("example:8787"),
            Err(SyncError::Url(_))
        ));
    }

    #[test]
    fn token_validity_is_explicit() {
        let mut client =
            SyncClient::new("http://127.0.0.1:8787", Uuid::new_v4(), "counter").unwrap();
        assert!(!client.token_valid(0));
        client.set_token("abc".into(), 100);
        assert!(client.token_valid(99));
        assert!(!client.token_valid(100));
    }
}
