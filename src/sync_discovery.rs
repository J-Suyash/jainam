//! LAN discovery for the sync server.
//!
//! Discovery is unauthenticated metadata only: a server name, its HTTP port and
//! the discovery port. Authentication still happens over the normal HTTP login.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const DEFAULT_DISCOVERY_PORT: u16 = 8788;
pub const DISCOVER_REQUEST: &str = "JAINAM_DISCOVER 1";
pub const DISCOVER_RESPONSE_PREFIX: &str = "JAINAM_SERVER 1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredServer {
    pub name: String,
    pub address: IpAddr,
    pub http_port: u16,
    pub discovery_port: u16,
}

impl DiscoveredServer {
    pub fn http_url(&self) -> String {
        let host = match self.address {
            IpAddr::V4(address) => address.to_string(),
            IpAddr::V6(address) => format!("[{address}]"),
        };
        format!("http://{host}:{}", self.http_port)
    }
}

#[derive(Debug)]
pub enum DiscoveryError {
    Io(io::Error),
    Bind(String),
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "discovery network error: {error}"),
            Self::Bind(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for DiscoveryError {}

impl From<io::Error> for DiscoveryError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Broadcast a discovery request and collect responses until the deadline.
/// Localhost is also queried so a server hosted by this same app is found.
pub fn discover_servers(
    discovery_port: u16,
    timeout: Duration,
) -> Result<Vec<DiscoveredServer>, DiscoveryError> {
    if discovery_port == 0 {
        return Err(DiscoveryError::Bind("discovery port must not be 0".into()));
    }
    let socket = UdpSocket::bind(("0.0.0.0", 0))?;
    socket.set_broadcast(true)?;
    socket.set_read_timeout(Some(Duration::from_millis(150)))?;
    let request = DISCOVER_REQUEST.as_bytes();
    let broadcast = SocketAddr::from(([255, 255, 255, 255], discovery_port));
    let _ = socket.send_to(request, broadcast);
    let _ = socket.send_to(request, SocketAddr::from(([127, 0, 0, 1], discovery_port)));

    let deadline = Instant::now() + timeout;
    let mut seen = BTreeSet::new();
    let mut servers = Vec::new();
    let mut buffer = [0u8; 512];
    while Instant::now() < deadline && servers.len() < 16 {
        match socket.recv_from(&mut buffer) {
            Ok((length, source)) => {
                let Some(server) = parse_response(&buffer[..length], source.ip(), discovery_port)
                else {
                    continue;
                };
                if seen.insert((server.address, server.http_port)) {
                    servers.push(server);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(DiscoveryError::Io(error)),
        }
    }
    Ok(servers)
}

fn parse_response(data: &[u8], address: IpAddr, discovery_port: u16) -> Option<DiscoveredServer> {
    let text = std::str::from_utf8(data).ok()?.trim();
    let mut parts = text.splitn(4, ' ');
    if parts.next()? != "JAINAM_SERVER" || parts.next()? != "1" {
        return None;
    }
    let http_port = parts.next()?.parse::<u16>().ok()?;
    if http_port == 0 {
        return None;
    }
    let name = parts.next().unwrap_or("Jainam sync server").trim();
    Some(DiscoveredServer {
        name: if name.is_empty() {
            "Jainam sync server".to_string()
        } else {
            name.chars().take(64).collect()
        },
        address,
        http_port,
        discovery_port,
    })
}

pub fn bind_discovery(bind: &str, discovery_port: u16) -> Result<UdpSocket, DiscoveryError> {
    UdpSocket::bind((bind, discovery_port)).map_err(|error| {
        DiscoveryError::Bind(format!("discovery bind {bind}:{discovery_port}: {error}"))
    })
}

pub fn serve_discovery_socket(
    socket: UdpSocket,
    name: &str,
    http_port: u16,
    stop: Arc<AtomicBool>,
) -> Result<(), DiscoveryError> {
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let safe_name = name
        .replace(['\r', '\n'], " ")
        .trim()
        .chars()
        .take(64)
        .collect::<String>();
    let safe_name = if safe_name.is_empty() {
        "Jainam sync server".to_string()
    } else {
        safe_name
    };
    let response = format!("{DISCOVER_RESPONSE_PREFIX} {http_port} {safe_name}");
    let mut buffer = [0u8; 128];
    while !stop.load(Ordering::SeqCst) {
        match socket.recv_from(&mut buffer) {
            Ok((length, source)) => {
                if length <= buffer.len()
                    && std::str::from_utf8(&buffer[..length])
                        .map(|text| text.trim() == DISCOVER_REQUEST)
                        .unwrap_or(false)
                {
                    let _ = socket.send_to(response.as_bytes(), source);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(DiscoveryError::Io(error)),
        }
    }
    Ok(())
}

/// Run a discovery responder until `stop` is set. Bind failures are returned so
/// the server GUI can report them, while the HTTP server can keep running.
pub fn serve_discovery(
    bind: &str,
    name: &str,
    http_port: u16,
    discovery_port: u16,
    stop: Arc<AtomicBool>,
) -> Result<(), DiscoveryError> {
    let socket = bind_discovery(bind, discovery_port)?;
    serve_discovery_socket(socket, name, http_port, stop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_parsing_rejects_foreign_and_malformed_packets() {
        let address = "192.168.1.7".parse().unwrap();
        let server = parse_response(b"JAINAM_SERVER 1 8787 Shop server\n", address, 8788).unwrap();
        assert_eq!(server.name, "Shop server");
        assert_eq!(server.http_port, 8787);
        assert_eq!(server.http_url(), "http://192.168.1.7:8787");
        assert!(parse_response(b"OTHER 1 8787", address, 8788).is_none());
        assert!(parse_response(b"JAINAM_SERVER 1 zero name", address, 8788).is_none());
    }

    #[test]
    fn responder_answers_a_local_discovery_request() {
        let probe = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            serve_discovery("127.0.0.1", "Test shop", 8787, port, thread_stop).unwrap();
        });
        std::thread::sleep(Duration::from_millis(80));
        let socket = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .send_to(DISCOVER_REQUEST.as_bytes(), ("127.0.0.1", port))
            .unwrap();
        let mut buffer = [0u8; 256];
        let (length, _) = socket.recv_from(&mut buffer).unwrap();
        let server = parse_response(&buffer[..length], "127.0.0.1".parse().unwrap(), port).unwrap();
        assert_eq!(server.name, "Test shop");
        assert_eq!(server.http_port, 8787);
        stop.store(true, Ordering::SeqCst);
        thread.join().unwrap();
    }
}
