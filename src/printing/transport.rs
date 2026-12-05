//! Printer transports for sticker jobs (phase P1).
//!
//! This module is deliberately free of GPUI, purchase-posting and settings
//! code. It only moves already-rendered TSPL command bytes to one of the
//! printer targets in [`PrinterTarget`]:
//!
//! - `OsQueue` submits raw TSPL through the operating system:
//!   - Linux/Unix uses the CUPS `lp` client with `-d <queue> -o raw` and a
//!     temporary `.prn` file. Arguments are passed as a process argument
//!     vector, never through a shell.
//!   - Windows uses the Win32 RAW spooler (`OpenPrinterW` → `StartDocPrinterW`
//!     → `StartPagePrinter` → `WritePrinter` → `EndPagePrinter` →
//!     `EndDocPrinter` → `ClosePrinter`).
//! - `RawTcp` opens a TCP connection to a configurable host/port (default
//!   printer port is the caller's choice, commonly 9100) and writes the bytes.
//!
//! ## Honest semantics
//!
//! A successful [`SubmissionReceipt`] means the transport *accepted and handed
//! off* the command bytes; it is **not** a guarantee the printer physically
//! printed a label. There is no automatic retry anywhere in this module. A
//! write/connect failure after bytes have left the process means the physical
//! outcome is unknown, and [`PrintError::retryable`] only indicates that a
//! *user-initiated* retry could plausibly succeed.
//!
//! ## Timeouts
//!
//! `timeout` is a real bound for Unix helper processes and for raw TCP
//! connect/write calls. On Windows the Winspool calls are synchronous and are
//! not interruptible: the timeout is validated but cannot cancel a spooler
//! call. A Windows caller that observes an overrun must treat the outcome as
//! *unknown*, not as a failed or cancelled job. DNS resolution (all platforms)
//! and bytes already handed to a socket before a timeout are likewise outside
//! any cancellation guarantee.
//!
//! ## Threading
//!
//! Every function here is synchronous and blocking. Callers must schedule them
//! off the GPUI foreground thread (for example on a background executor) and
//! marshal the result back. No GPUI runtime type is referenced here.
//!
//! ## Scope limits
//!
//! This first increment sends no job automatically, supports no EPL/ZPL, and
//! prints nothing by itself. Physical alignment and protocol acceptance remain
//! manual owner checks.

use std::fmt;
use std::time::Duration;

use crate::printing::model::PrinterTarget;

/// Largest TSPL command buffer this transport will hand to a device.
pub const MAX_COMMAND_BYTES: usize = 1024 * 1024;

/// Largest accepted OS queue name.
pub const MAX_QUEUE_NAME_LEN: usize = 255;

/// Largest accepted raw TCP host string.
pub const MAX_HOST_LEN: usize = 255;

/// Largest accepted job/document title.
const MAX_JOB_NAME_LEN: usize = 200;

/// Fallback document title when the caller supplies a blank job name.
const DEFAULT_JOB_NAME: &str = "Jainam sticker";

/// How often a spawned helper process is polled while waiting for it to exit.
#[cfg(unix)]
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(10);

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Which transport a submission used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportKind {
    /// An already configured operating-system printer queue.
    OsQueue,
    /// A direct TCP connection to host/port.
    RawTcp,
}

impl TransportKind {
    /// Stable, human-readable label for display and logging.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OsQueue => "OS queue",
            Self::RawTcp => "raw TCP",
        }
    }
}

impl fmt::Display for TransportKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Coarse classification of a transport failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintErrorKind {
    /// The target, timeout or command buffer was rejected before any I/O.
    InvalidTarget,
    /// The command buffer exceeded [`MAX_COMMAND_BYTES`].
    CommandTooLarge,
    /// A required helper executable (for example `lp`/`lpstat`) is missing.
    ToolUnavailable,
    /// A helper executable could not be started.
    SpawnFailed,
    /// A helper executable ran but exited unsuccessfully.
    ProcessFailed,
    /// A Unix helper process or raw TCP operation exceeded the caller's
    /// timeout. Windows spooler calls are not interruptible and never produce
    /// this variant from the spooler path.
    Timeout,
    /// A local file or process I/O operation failed.
    Io,
    /// A TCP connection could not be established (including resolution).
    Connect,
    /// Bytes could not be fully written to the TCP connection.
    Write,
    /// The Windows spooler rejected an operation.
    Spool,
    /// This build/platform cannot serve the requested transport.
    Unsupported,
}

impl PrintErrorKind {
    /// Stable, human-readable label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::InvalidTarget => "invalid printer target",
            Self::CommandTooLarge => "command too large",
            Self::ToolUnavailable => "helper tool unavailable",
            Self::SpawnFailed => "could not start helper tool",
            Self::ProcessFailed => "helper tool failed",
            Self::Timeout => "print operation timed out",
            Self::Io => "local I/O error",
            Self::Connect => "could not connect",
            Self::Write => "could not write",
            Self::Spool => "spooler error",
            Self::Unsupported => "unsupported on this platform",
        }
    }
}

impl fmt::Display for PrintErrorKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// A transport failure with a human-readable message and retry guidance.
///
/// `retryable` is advice for a *manual* retry only. This module never retries
/// on its own, and a retryable write or timeout error still has an unknown
/// physical outcome: the spooler or printer may already have accepted the job,
/// so a manual retry can duplicate it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintError {
    /// Coarse failure classification.
    pub kind: PrintErrorKind,
    /// Operator-facing explanation; never a raw command line.
    pub message: String,
    /// Whether a user-initiated retry could plausibly succeed.
    pub retryable: bool,
}

impl PrintError {
    fn new(kind: PrintErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retryable: default_retryable(kind),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(PrintErrorKind::InvalidTarget, message)
    }

    fn too_large(len: usize) -> Self {
        Self::new(
            PrintErrorKind::CommandTooLarge,
            format!(
                "rendered command is {len} bytes; the transport limit is {MAX_COMMAND_BYTES} bytes"
            ),
        )
    }

    fn tool_unavailable(program: &str) -> Self {
        Self::new(
            PrintErrorKind::ToolUnavailable,
            format!(
                "the {program:?} command was not found; install the CUPS client tools \
                 (for example cups-client/cups-bsd) or use a raw TCP printer instead"
            ),
        )
    }

    fn spawn_failed(program: &str, error: &std::io::Error) -> Self {
        Self::new(
            PrintErrorKind::SpawnFailed,
            format!("failed to start {program:?}: {error}"),
        )
    }

    fn process_failed(message: impl Into<String>) -> Self {
        Self::new(PrintErrorKind::ProcessFailed, message)
    }

    fn timeout(message: impl Into<String>) -> Self {
        Self::new(PrintErrorKind::Timeout, message)
    }

    fn io(message: impl Into<String>) -> Self {
        Self::new(PrintErrorKind::Io, message)
    }

    fn connect(message: impl Into<String>) -> Self {
        Self::new(PrintErrorKind::Connect, message)
    }

    fn write(message: impl Into<String>) -> Self {
        Self::new(PrintErrorKind::Write, message)
    }

    fn spool(message: impl Into<String>) -> Self {
        Self::new(PrintErrorKind::Spool, message)
    }

    #[allow(dead_code)]
    fn unsupported(message: impl Into<String>) -> Self {
        Self::new(PrintErrorKind::Unsupported, message)
    }

    /// Convenience accessor mirroring the public `retryable` field.
    pub const fn is_retryable(&self) -> bool {
        self.retryable
    }
}

impl fmt::Display for PrintError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.kind, self.message)?;
        if self.retryable {
            formatter.write_str(" (a manual retry may succeed)")?;
        }
        Ok(())
    }
}

impl std::error::Error for PrintError {}

const fn default_retryable(kind: PrintErrorKind) -> bool {
    matches!(
        kind,
        PrintErrorKind::SpawnFailed
            | PrintErrorKind::Timeout
            | PrintErrorKind::Io
            | PrintErrorKind::Connect
            | PrintErrorKind::Write
            | PrintErrorKind::Spool
    )
}

/// Evidence that a transport accepted the command bytes.
///
/// This is intentionally *not* named "printed": acceptance by the spooler or a
/// successful socket write does not prove the hardware produced a label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmissionReceipt {
    /// Human-readable description of the target used.
    pub target: String,
    /// Which transport handled the job.
    pub transport: TransportKind,
    /// Sanitized document/job title.
    pub job_name: String,
    /// Number of TSPL command bytes handed to the transport.
    pub byte_count: usize,
    /// Number of bytes the transport reports as accepted.
    pub accepted_bytes: usize,
    /// Always `true` for an `Ok` result; acceptance is not a physical print.
    pub submitted: bool,
}

impl fmt::Display for SubmissionReceipt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "submitted {} byte(s) named {:?} to {} ({}); acceptance is not a physical print",
            self.accepted_bytes,
            self.job_name,
            self.target,
            self.transport,
        )
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Submit already-rendered TSPL bytes to a printer target.
///
/// This function blocks. It validates the target and command size first, moves
/// the bytes through the OS spooler or a TCP socket, and returns a
/// [`SubmissionReceipt`] describing acceptance. It never retries, never posts
/// inventory, and never mutates purchase data.
///
/// `timeout` must be greater than zero. Its meaning is platform-specific:
///
/// - Unix `OsQueue`: the `lp` helper is killed and reaped if it overruns.
/// - Raw TCP: connect attempts and writes are bounded, using one overall
///   deadline across resolved addresses. DNS resolution itself is not bounded
///   by the standard library, and a write that times out after a partial write
///   leaves the printer outcome unknown.
/// - Windows `OsQueue`: validation only. `OpenPrinterW`/`StartDocPrinterW`/
///   `WritePrinter` and their close calls are synchronous and cannot be
///   interrupted mid-job; an overrun must be treated by the caller as unknown,
///   never as proof that the job did not reach the spooler.
pub fn submit_tspl(
    target: &PrinterTarget,
    job_name: &str,
    bytes: &[u8],
    timeout: Duration,
) -> Result<SubmissionReceipt, PrintError> {
    if bytes.len() > MAX_COMMAND_BYTES {
        return Err(PrintError::too_large(bytes.len()));
    }
    if timeout.is_zero() {
        return Err(PrintError::invalid("timeout must be greater than zero"));
    }

    let job_name = safe_job_name(job_name);
    let transport = match target {
        PrinterTarget::OsQueue(_) => TransportKind::OsQueue,
        PrinterTarget::RawTcp { .. } => TransportKind::RawTcp,
    };

    let accepted_bytes = match target {
        PrinterTarget::OsQueue(queue) => {
            validate_queue_name(queue)?;
            submit_os_queue(queue, &job_name, bytes, timeout)?
        }
        PrinterTarget::RawTcp { host, port } => {
            validate_host(host)?;
            validate_port(*port)?;
            submit_raw_tcp(host, *port, bytes, timeout)?
        }
    };

    Ok(SubmissionReceipt {
        target: describe_target(target),
        transport,
        job_name,
        byte_count: bytes.len(),
        accepted_bytes,
        submitted: true,
    })
}

/// Best-effort enumeration of installed operating-system printer queues.
///
/// On Unix this runs `lpstat -p` with a bounded timeout and parses the queue
/// lines. On Windows it uses `EnumPrintersW` at level 4. A missing helper
/// binary produces an actionable [`PrintError`]; a caller that already knows a
/// queue name can always pass it straight to [`submit_tspl`] without listing.
/// Windows enumeration is synchronous; the timeout cannot interrupt it.
///
/// This only *lists* names. It does not open, configure or print to a queue.
pub fn list_os_queues(timeout: Duration) -> Result<Vec<String>, PrintError> {
    if timeout.is_zero() {
        return Err(PrintError::invalid("timeout must be greater than zero"));
    }
    list_os_queues_impl(timeout)
}

// ---------------------------------------------------------------------------
// Target validation and small helpers
// ---------------------------------------------------------------------------

/// Queue names must be non-blank, bounded and free of control characters.
/// Spaces are allowed because Windows printer names commonly contain them.
fn validate_queue_name(name: &str) -> Result<(), PrintError> {
    if name.trim().is_empty() {
        return Err(PrintError::invalid("printer queue name is empty"));
    }
    if name.len() > MAX_QUEUE_NAME_LEN {
        return Err(PrintError::invalid(format!(
            "printer queue name is {} bytes; the limit is {MAX_QUEUE_NAME_LEN}",
            name.len()
        )));
    }
    if name
        .chars()
        .any(|c| c == '\r' || c == '\n' || c == '\0' || c.is_control())
    {
        return Err(PrintError::invalid(
            "printer queue name contains control characters",
        ));
    }
    Ok(())
}

/// Raw TCP hosts must be non-empty and free of whitespace or control
/// characters (IPv6 literals and brackets are allowed).
fn validate_host(host: &str) -> Result<(), PrintError> {
    if host.is_empty() {
        return Err(PrintError::invalid("raw TCP host is empty"));
    }
    if host.len() > MAX_HOST_LEN {
        return Err(PrintError::invalid(format!(
            "raw TCP host is {} bytes; the limit is {MAX_HOST_LEN}",
            host.len()
        )));
    }
    if host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(PrintError::invalid(
            "raw TCP host must not contain whitespace or control characters",
        ));
    }
    Ok(())
}

fn validate_port(port: u16) -> Result<(), PrintError> {
    if port == 0 {
        return Err(PrintError::new(
            PrintErrorKind::InvalidTarget,
            "raw TCP port must not be zero",
        ));
    }
    Ok(())
}

/// Trim, drop NULs and bound the document title. A blank title gets a default
/// so the spooler always records a meaningful job name.
fn safe_job_name(job_name: &str) -> String {
    let cleaned: String = job_name.trim().replace('\0', "");
    let mut name: String = cleaned.chars().take(MAX_JOB_NAME_LEN).collect();
    if name.is_empty() {
        name = DEFAULT_JOB_NAME.to_string();
    }
    name
}

fn describe_target(target: &PrinterTarget) -> String {
    match target {
        PrinterTarget::OsQueue(queue) => format!("OS queue {queue:?}"),
        PrinterTarget::RawTcp { host, port } => format!("raw TCP {host}:{port}"),
    }
}

// ---------------------------------------------------------------------------
// Raw TCP transport (all platforms)
// ---------------------------------------------------------------------------

fn submit_raw_tcp(
    host: &str,
    port: u16,
    bytes: &[u8],
    timeout: Duration,
) -> Result<usize, PrintError> {
    use std::io::{ErrorKind, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Instant;

    let addresses = (host, port).to_socket_addrs().map_err(|error| {
        PrintError::connect(format!(
            "could not resolve raw TCP printer {host}:{port}: {error}"
        ))
    })?;
    let deadline = Instant::now().checked_add(timeout);

    let mut last_error: Option<std::io::Error> = None;
    let mut connected: Option<TcpStream> = None;
    for address in addresses {
        let remaining = time_until(deadline, timeout);
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(error) => last_error = Some(error),
        }
    }

    let mut stream = connected.ok_or_else(|| {
        let detail = last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "no addresses resolved".to_string());
        let deadline_note = if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            " (connect deadline exceeded)"
        } else {
            ""
        };
        PrintError::connect(format!(
            "could not connect to raw TCP printer {host}:{port}{deadline_note}: {detail}"
        ))
    })?;

    let _ = stream.set_nodelay(true);

    // Write in explicit chunks so the overall deadline, not just each
    // individual syscall timeout, bounds a slow trickle. Bytes already accepted
    // by the socket are not recoverable: every error below says outcome unknown.
    let mut offset = 0usize;
    while offset < bytes.len() {
        let remaining = time_until(deadline, timeout);
        if remaining.is_zero() {
            return Err(PrintError::write(format!(
                "raw TCP write to {host}:{port} timed out after {offset} of {} byte(s); \
                 the printer outcome is unknown",
                bytes.len()
            )));
        }
        stream.set_write_timeout(Some(remaining)).map_err(|error| {
            PrintError::write(format!(
                "could not set raw TCP write timeout for {host}:{port}: {error}"
            ))
        })?;

        match stream.write(&bytes[offset..]) {
            Ok(0) => {
                return Err(PrintError::write(format!(
                    "raw TCP write to {host}:{port} made no progress after {offset} byte(s); \
                     the printer outcome is unknown"
                )));
            }
            Ok(written) => offset += written,
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(PrintError::write(format!(
                    "raw TCP write to {host}:{port} timed out after {offset} of {} byte(s); \
                     the printer outcome is unknown: {error}",
                    bytes.len()
                )));
            }
            Err(error) => {
                return Err(PrintError::write(format!(
                    "raw TCP write to {host}:{port} failed after {offset} of {} byte(s); \
                     the printer outcome is unknown: {error}",
                    bytes.len()
                )));
            }
        }
    }

    stream.flush().map_err(|error| {
        PrintError::write(format!(
            "raw TCP flush to {host}:{port} failed; the printer outcome is unknown: {error}"
        ))
    })?;

    Ok(offset)
}

/// Time left before `deadline`, or `fallback` when the deadline overflowed.
fn time_until(deadline: Option<std::time::Instant>, fallback: Duration) -> Duration {
    deadline.map_or(fallback, |deadline| {
        deadline.saturating_duration_since(std::time::Instant::now())
    })
}

// ---------------------------------------------------------------------------
// Unix OS queue transport (CUPS `lp`) and process helper
// ---------------------------------------------------------------------------

/// A unique temporary `.prn` file whose lifetime removes it from disk.
#[cfg(unix)]
struct TempPrnFile {
    path: std::path::PathBuf,
    file: Option<std::fs::File>,
}

#[cfg(unix)]
impl TempPrnFile {
    /// Create a unique, freshly written `.prn` file containing `bytes`.
    ///
    /// `create_new` guarantees no existing file is clobbered, mode `0600`
    /// keeps the label bytes private to this user, and the RAII `Drop` removes
    /// the file on every path, including early errors.
    fn create(bytes: &[u8]) -> std::io::Result<Self> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let directory = std::env::temp_dir();
        let mut last_error = None;
        for attempt in 0..16u32 {
            let candidate = directory.join(format!(
                "jainam-sticker-{}-{}-{attempt}.prn",
                std::process::id(),
                nonce(),
            ));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&candidate)
            {
                Ok(file) => {
                    let mut temp = Self {
                        path: candidate,
                        file: Some(file),
                    };
                    {
                        let file = temp
                            .file
                            .as_mut()
                            .expect("temp file handle is present until drop");
                        file.write_all(bytes)?;
                        file.flush()?;
                    }
                    return Ok(temp);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not create a unique temporary .prn file",
            )
        }))
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

#[cfg(unix)]
impl Drop for TempPrnFile {
    fn drop(&mut self) {
        // Close before unlinking so cleanup works consistently.
        self.file.take();
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn nonce() -> u128 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = u128::from(COUNTER.fetch_add(1, Ordering::Relaxed));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    nanos ^ (count << 64)
}

/// Build the CUPS `lp` command with an explicit argument vector.
///
/// The queue name and file path are single arguments; nothing is interpolated
/// into a shell string.
#[cfg(unix)]
fn build_lp_command(queue: &str, path: &std::path::Path) -> std::process::Command {
    let mut command = std::process::Command::new("lp");
    command
        .env("LC_ALL", "C")
        .arg("-d")
        .arg(queue)
        .arg("-o")
        .arg("raw")
        .arg(path);
    command
}

#[cfg(unix)]
#[derive(Debug)]
struct ProcessOutput {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

/// Run a command with piped stdout/stderr drained on separate threads and a
/// hard timeout enforced by polling `try_wait`. On timeout the child is killed
/// and reaped.
#[cfg(unix)]
fn run_with_timeout(
    mut command: std::process::Command,
    timeout: Duration,
) -> Result<ProcessOutput, PrintError> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Instant;

    if timeout.is_zero() {
        return Err(PrintError::invalid("timeout must be greater than zero"));
    }

    let program = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PrintError::tool_unavailable(&program)
        } else {
            PrintError::spawn_failed(&program, &error)
        }
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = stdout_pipe.map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    });
    let stderr_reader = stderr_pipe.map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    });

    let deadline = Instant::now().checked_add(timeout);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if let Some(deadline) = deadline {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        // Do not join the drain threads here: a grandchild can
                        // inherit the pipes and outlive the killed helper.
                        // Detaching keeps the timeout bounded; each thread
                        // exits when its pipe finally closes.
                        drop(stdout_reader);
                        drop(stderr_reader);
                        return Err(PrintError::timeout(format!(
                            "{program:?} did not finish within {} ms and was terminated",
                            timeout.as_millis()
                        )));
                    }
                }
                std::thread::sleep(PROCESS_POLL_INTERVAL);
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(stdout_reader);
                drop(stderr_reader);
                return Err(PrintError::io(format!(
                    "failed while waiting for {program:?}: {error}"
                )));
            }
        }
    };

    Ok(ProcessOutput {
        status,
        stdout: join_reader(stdout_reader),
        stderr: join_reader(stderr_reader),
    })
}

#[cfg(unix)]
fn join_reader(handle: Option<std::thread::JoinHandle<String>>) -> String {
    handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

#[cfg(unix)]
fn submit_os_queue(
    queue: &str,
    job_name: &str,
    bytes: &[u8],
    timeout: Duration,
) -> Result<usize, PrintError> {
    // The job title is carried in the receipt; `lp` reads the raw file.
    let _ = job_name;

    let temp = TempPrnFile::create(bytes).map_err(|error| {
        PrintError::io(format!(
            "could not create a temporary .prn file for queue {queue:?}: {error}"
        ))
    })?;

    let output = run_with_timeout(build_lp_command(queue, temp.path()), timeout)?;
    if !output.status.success() {
        let detail = output.stderr.trim();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        return Err(PrintError::process_failed(format!(
            "lp failed to submit to queue {queue:?} (status {}){suffix}",
            output.status
        )));
    }

    // `temp` is dropped here, removing the file on success and error paths.
    Ok(bytes.len())
}

#[cfg(unix)]
fn list_os_queues_impl(timeout: Duration) -> Result<Vec<String>, PrintError> {
    let mut command = std::process::Command::new("lpstat");
    command.env("LC_ALL", "C").arg("-p");
    let output = run_with_timeout(command, timeout)?;
    if !output.status.success() {
        return Err(PrintError::process_failed(format!(
            "lpstat -p failed with status {}: {}",
            output.status,
            output.stderr.trim()
        )));
    }
    Ok(parse_lpstat_queues(&output.stdout))
}

/// Parse `lpstat -p` output, which prints one `printer <name> ...` line per
/// configured queue. Blank and unrelated lines are ignored.
fn parse_lpstat_queues(output: &str) -> Vec<String> {
    let mut queues = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("printer ") else {
            continue;
        };
        let Some(name) = rest.split_whitespace().next() else {
            continue;
        };
        if !name.is_empty() && !queues.iter().any(|existing| existing == name) {
            queues.push(name.to_string());
        }
    }
    queues
}

// ---------------------------------------------------------------------------
// Windows OS queue transport (Win32 RAW spooler)
// ---------------------------------------------------------------------------

/// Encode a Rust string as a NUL-terminated UTF-16 buffer.
///
/// The target-gated `windows = 0.61.3` dependency enables
/// `Win32_Foundation` and `Win32_Graphics_Printing`. In 0.61.3 `OpenPrinterW`
/// is additionally gated behind `Win32_Graphics_Gdi`; this project does not
/// enable that feature directly, but the `desktop` feature's GPUI dependency
/// enables it through Cargo feature unification. A Windows build without
/// `desktop` therefore needs `Win32_Graphics_Gdi` added to the target
/// dependency. See `docs/windows-build.md` for the build matrix.
#[cfg(windows)]
fn to_wide_nul(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// RAII guard closing a Win32 printer handle exactly once.
#[cfg(windows)]
struct PrinterHandleGuard(windows::Win32::Graphics::Printing::PRINTER_HANDLE);

#[cfg(windows)]
impl Drop for PrinterHandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Graphics::Printing::ClosePrinter(self.0);
        }
    }
}

/// RAII guard ending an open page/document even when a write fails.
#[cfg(windows)]
struct DocumentGuard {
    handle: windows::Win32::Graphics::Printing::PRINTER_HANDLE,
    page_open: bool,
    document_open: bool,
}

#[cfg(windows)]
impl Drop for DocumentGuard {
    fn drop(&mut self) {
        use windows::Win32::Graphics::Printing::{EndDocPrinter, EndPagePrinter};
        unsafe {
            if self.page_open {
                let _ = EndPagePrinter(self.handle);
            }
            if self.document_open {
                let _ = EndDocPrinter(self.handle);
            }
        }
    }
}

#[cfg(windows)]
fn submit_os_queue(
    queue: &str,
    job_name: &str,
    bytes: &[u8],
    timeout: Duration,
) -> Result<usize, PrintError> {
    use std::ffi::c_void;

    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Graphics::Printing::{
        DOC_INFO_1W, EndDocPrinter, EndPagePrinter, OpenPrinterW, PRINTER_HANDLE,
        StartDocPrinterW, StartPagePrinter, WritePrinter,
    };

    // Winspool's OpenPrinterW/StartDocPrinterW/StartPagePrinter/WritePrinter
    // and the close calls are synchronous and cannot be interrupted mid-job.
    // The timeout is validated by the public entry point but cannot bound these
    // calls; an overrun must be treated by the caller as an unknown outcome.
    let _ = timeout;

    let printer: Vec<u16> = to_wide_nul(queue);
    let mut handle = PRINTER_HANDLE::default();
    unsafe {
        OpenPrinterW(PCWSTR(printer.as_ptr()), &mut handle, None).map_err(|error| {
            PrintError::spool(format!(
                "OpenPrinterW failed for queue {queue:?}: {}",
                error.message()
            ))
        })?;
    }
    let handle_guard = PrinterHandleGuard(handle);

    let document_name = to_wide_nul(job_name);
    let datatype = to_wide_nul("RAW");
    let document = DOC_INFO_1W {
        pDocName: PWSTR(document_name.as_ptr() as *mut u16),
        pOutputFile: PWSTR::null(),
        pDatatype: PWSTR(datatype.as_ptr() as *mut u16),
    };

    let job_id = unsafe { StartDocPrinterW(handle, 1, &document) };
    if job_id == 0 {
        return Err(PrintError::spool(format!(
            "StartDocPrinterW failed for queue {queue:?}: {}",
            windows::core::Error::from_win32().message()
        )));
    }

    let mut document_guard = DocumentGuard {
        handle,
        page_open: false,
        document_open: true,
    };

    let write_result = (|| -> Result<usize, PrintError> {
        unsafe { StartPagePrinter(handle) }
            .ok()
            .map_err(|error| {
                PrintError::spool(format!(
                    "StartPagePrinter failed for queue {queue:?}: {}",
                    error.message()
                ))
            })?;
        document_guard.page_open = true;

        let mut offset = 0usize;
        while offset < bytes.len() {
            let remaining = &bytes[offset..];
            // bytes is capped at MAX_COMMAND_BYTES, far below u32::MAX.
            let requested = remaining.len() as u32;
            let mut written: u32 = 0;
            let wrote = unsafe {
                WritePrinter(
                    handle,
                    remaining.as_ptr() as *const c_void,
                    requested,
                    &mut written,
                )
            };
            wrote.ok().map_err(|error| {
                PrintError::spool(format!(
                    "WritePrinter failed for queue {queue:?} after {offset} byte(s): {}",
                    error.message()
                ))
            })?;
            if written == 0 {
                return Err(PrintError::spool(format!(
                    "WritePrinter made no progress for queue {queue:?} at byte {offset}"
                )));
            }
            if written > requested {
                return Err(PrintError::spool(format!(
                    "WritePrinter reported {written} byte(s) for a {requested}-byte request \
                     on queue {queue:?}"
                )));
            }
            offset += written as usize;
        }

        let end_page = unsafe { EndPagePrinter(handle) };
        document_guard.page_open = false;
        end_page.ok().map_err(|error| {
            PrintError::spool(format!(
                "EndPagePrinter failed for queue {queue:?}: {}",
                error.message()
            ))
        })?;
        Ok(offset)
    })();

    match write_result {
        Ok(written) => {
            let end_doc = unsafe { EndDocPrinter(handle) };
            document_guard.document_open = false;
            end_doc.ok().map_err(|error| {
                PrintError::spool(format!(
                    "EndDocPrinter failed for queue {queue:?}: {}",
                    error.message()
                ))
            })?;
            drop(document_guard);
            drop(handle_guard);
            Ok(written)
        }
        Err(error) => {
            // DocumentGuard ends the page/document; PrinterHandleGuard closes.
            Err(error)
        }
    }
}

#[cfg(windows)]
fn list_os_queues_impl(timeout: Duration) -> Result<Vec<String>, PrintError> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Printing::{
        EnumPrintersW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_INFO_4W,
    };

    // EnumPrintersW is synchronous; the timeout cannot interrupt it. The
    // caller is responsible for running this off the foreground thread.
    let _ = timeout;

    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let mut needed: u32 = 0;
    let mut returned: u32 = 0;

    // First call with no buffer to learn the required size. An insufficient
    // buffer is expected here and reported through `needed`; a failure with no
    // required size is a real error (for example access denied), not "no
    // printers installed".
    let probe = unsafe {
        EnumPrintersW(flags, PCWSTR::null(), 4, None, &mut needed, &mut returned)
    };
    if needed == 0 {
        return match probe {
            Ok(()) => Ok(Vec::new()),
            Err(error) => Err(PrintError::spool(format!(
                "EnumPrintersW failed: {}",
                error.message()
            ))),
        };
    }

    // Use a pointer-aligned backing store: EnumPrinters returns an array of
    // PRINTER_INFO_4W whose string pointers target the same buffer.
    let word = std::mem::size_of::<usize>();
    let words = (needed as usize).div_ceil(word);
    let mut buffer = vec![0usize; words];
    let slice = unsafe {
        std::slice::from_raw_parts_mut(buffer.as_mut_ptr() as *mut u8, needed as usize)
    };
    returned = 0;
    unsafe {
        EnumPrintersW(
            flags,
            PCWSTR::null(),
            4,
            Some(slice),
            &mut needed,
            &mut returned,
        )
    }
    .map_err(|error| {
        PrintError::spool(format!("EnumPrintersW failed: {}", error.message()))
    })?;

    let base = buffer.as_ptr() as *const u8;
    let entry_size = std::mem::size_of::<PRINTER_INFO_4W>();
    let mut queues = Vec::with_capacity(returned as usize);
    for index in 0..returned as usize {
        let entry = unsafe { base.add(index * entry_size) as *const PRINTER_INFO_4W };
        let name = match unsafe { (*entry).pPrinterName.is_null() } {
            true => continue,
            false => match unsafe { (*entry).pPrinterName.to_string() } {
                Ok(name) => name,
                Err(_) => continue,
            },
        };
        if !name.is_empty() && !queues.iter().any(|existing| existing == &name) {
            queues.push(name);
        }
    }
    queues.sort();
    Ok(queues)
}

// ---------------------------------------------------------------------------
// Fallback for platforms with neither Unix `lp` nor the Win32 spooler
// ---------------------------------------------------------------------------

#[cfg(not(any(unix, windows)))]
fn submit_os_queue(
    _queue: &str,
    _job_name: &str,
    _bytes: &[u8],
    _timeout: Duration,
) -> Result<usize, PrintError> {
    Err(PrintError::unsupported(
        "installed OS printer queues are not supported on this platform; use a raw TCP printer",
    ))
}

#[cfg(not(any(unix, windows)))]
fn list_os_queues_impl(_timeout: Duration) -> Result<Vec<String>, PrintError> {
    Err(PrintError::unsupported(
        "OS printer queue enumeration is not supported on this platform; enter the queue name manually",
    ))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn error_display_and_retryability_are_clear() {
        let timeout = PrintError::timeout("lp did not finish");
        assert_eq!(timeout.kind, PrintErrorKind::Timeout);
        assert!(timeout.retryable);
        assert!(timeout.is_retryable());
        let text = timeout.to_string();
        assert!(text.contains("lp did not finish"));
        assert!(text.contains("manual retry"));

        let invalid = PrintError::invalid("printer queue name is empty");
        assert!(!invalid.retryable);
        assert!(!invalid.to_string().contains("manual retry"));

        let large = PrintError::too_large(MAX_COMMAND_BYTES + 1);
        assert_eq!(large.kind, PrintErrorKind::CommandTooLarge);
        assert!(!large.retryable);
        assert!(large.to_string().contains("limit"));
    }

    #[test]
    fn queue_name_validation_rejects_blank_control_and_long_names() {
        assert!(validate_queue_name("TE244").is_ok());
        assert!(validate_queue_name("HP LaserJet 1020").is_ok());
        assert!(validate_queue_name("   ").is_err());
        assert!(validate_queue_name("").is_err());
        assert!(validate_queue_name("bad\nqueue").is_err());
        assert!(validate_queue_name("bad\rqueue").is_err());
        assert!(validate_queue_name("bad\0queue").is_err());
        assert!(validate_queue_name(&"x".repeat(MAX_QUEUE_NAME_LEN + 1)).is_err());

        let error = validate_queue_name("bad\nqueue").unwrap_err();
        assert_eq!(error.kind, PrintErrorKind::InvalidTarget);
        assert!(!error.retryable);
    }

    #[test]
    fn raw_tcp_target_validation_rejects_bad_hosts_and_ports() {
        let long_host = "h".repeat(MAX_HOST_LEN + 1);
        let cases: [(&str, u16); 6] = [
            ("", 9100),
            ("   ", 9100),
            ("bad\nhost", 9100),
            ("bad\thost", 9100),
            ("a b", 9100),
            (long_host.as_str(), 9100),
        ];
        for (host, port) in cases {
            let target = PrinterTarget::RawTcp {
                host: host.to_string(),
                port,
            };
            let error = submit_tspl(&target, "job", b"^XA", Duration::from_secs(1)).unwrap_err();
            assert_eq!(error.kind, PrintErrorKind::InvalidTarget, "host {host:?}");
            assert!(!error.retryable);
        }

        let zero_port = PrinterTarget::RawTcp {
            host: "127.0.0.1".to_string(),
            port: 0,
        };
        let error = submit_tspl(&zero_port, "job", b"^XA", Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.kind, PrintErrorKind::InvalidTarget);
    }

    #[test]
    fn zero_timeout_and_oversized_command_are_rejected_before_io() {
        let target = PrinterTarget::RawTcp {
            host: "127.0.0.1".to_string(),
            port: 9100,
        };
        let error = submit_tspl(&target, "job", b"^XA", Duration::ZERO).unwrap_err();
        assert_eq!(error.kind, PrintErrorKind::InvalidTarget);

        let oversized = vec![0u8; MAX_COMMAND_BYTES + 1];
        let error = submit_tspl(&target, "job", &oversized, Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.kind, PrintErrorKind::CommandTooLarge);
        assert!(!error.retryable);
    }

    #[test]
    fn raw_tcp_delivers_exact_bytes_to_fake_listener() {
        use std::io::Read;
        use std::net::TcpListener;
        use std::sync::mpsc;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake listener");
        let port = listener.local_addr().unwrap().port();
        let (sender, receiver) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut received = Vec::new();
            stream.read_to_end(&mut received).expect("read command");
            sender.send(received).unwrap();
        });

        let command = b"\x1b!0^XA^FO10,10^FDhello^FS^XZ\r\n";
        let target = PrinterTarget::RawTcp {
            host: "127.0.0.1".to_string(),
            port,
        };
        let receipt =
            submit_tspl(&target, "sticker", command, Duration::from_secs(2)).expect("submit");

        let received = receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("listener got bytes");
        reader.join().unwrap();

        assert_eq!(received, command);
        assert_eq!(receipt.byte_count, command.len());
        assert_eq!(receipt.accepted_bytes, command.len());
        assert_eq!(receipt.transport, TransportKind::RawTcp);
        assert!(receipt.submitted);
        assert!(receipt.target.contains("127.0.0.1"));
        assert!(receipt.to_string().contains("not a physical print"));
    }

    #[test]
    fn raw_tcp_connection_refused_is_retryable() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind to reserve a port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let target = PrinterTarget::RawTcp {
            host: "127.0.0.1".to_string(),
            port,
        };
        let error =
            submit_tspl(&target, "job", b"^XA", Duration::from_millis(500)).unwrap_err();
        assert_eq!(error.kind, PrintErrorKind::Connect);
        assert!(error.retryable);
        assert!(!error.message.contains("auto"));
    }

    #[test]
    fn job_names_are_sanitized_and_defaulted() {
        assert_eq!(safe_job_name("  Sticker  "), "Sticker");
        assert_eq!(safe_job_name(""), DEFAULT_JOB_NAME);
        assert_eq!(safe_job_name("   "), DEFAULT_JOB_NAME);
        assert_eq!(safe_job_name("a\0b"), "ab");
        let long = safe_job_name(&"x".repeat(MAX_JOB_NAME_LEN + 50));
        assert_eq!(long.chars().count(), MAX_JOB_NAME_LEN);
    }

    #[cfg(unix)]
    #[test]
    fn lp_arguments_are_passed_separately_without_a_shell() {
        use std::path::Path;

        let path = Path::new("/tmp/example.prn");
        let command = build_lp_command("evil; rm -rf /", path);

        assert_eq!(command.get_program().to_string_lossy(), "lp");
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "-d".to_string(),
                "evil; rm -rf /".to_string(),
                "-o".to_string(),
                "raw".to_string(),
                "/tmp/example.prn".to_string(),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn missing_helper_reports_an_actionable_error() {
        let error = PrintError::tool_unavailable("lpstat");
        assert_eq!(error.kind, PrintErrorKind::ToolUnavailable);
        assert!(!error.retryable);
        assert!(error.message.contains("lpstat"));
        assert!(error.message.contains("raw TCP"));
    }

    #[cfg(unix)]
    #[test]
    fn process_runner_enforces_timeout_and_reaps_child() {
        use std::process::Command;

        let mut command = Command::new("sh");
        command.arg("-c").arg("sleep 5");
        let started = Instant::now();
        let error = run_with_timeout(command, Duration::from_millis(150)).unwrap_err();
        assert_eq!(error.kind, PrintErrorKind::Timeout);
        assert!(error.retryable);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout should terminate the child promptly"
        );
    }

    #[cfg(unix)]
    #[test]
    fn process_runner_drains_stderr_safely() {
        use std::process::Command;

        let mut command = Command::new("sh");
        command.arg("-c").arg("printf 'oops' >&2; exit 3");
        let output = run_with_timeout(command, Duration::from_secs(5)).expect("run");
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stderr, "oops");
    }

    #[cfg(unix)]
    #[test]
    fn lpstat_output_is_parsed_into_queue_names() {
        let sample = "printer TE244 is idle.  enabled since Wed 01 Jan\n\
                      printer Office_Jet is disabled since Thu 02 Jan\n\
                      no system default destination\n";
        assert_eq!(
            parse_lpstat_queues(sample),
            vec!["TE244".to_string(), "Office_Jet".to_string()]
        );
        assert!(parse_lpstat_queues("").is_empty());
        assert!(parse_lpstat_queues("printer \n").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn temporary_prn_files_are_unique_and_cleaned_up() {
        let first = TempPrnFile::create(b"first").expect("create first temp file");
        let second = TempPrnFile::create(b"second").expect("create second temp file");
        assert_ne!(first.path(), second.path());

        let first_path = first.path().to_path_buf();
        assert_eq!(std::fs::read(&first_path).unwrap(), b"first");
        assert_eq!(std::fs::read(second.path()).unwrap(), b"second");

        drop(first);
        assert!(
            !first_path.exists(),
            "dropping the temp file must remove it from disk"
        );
    }

    #[cfg(unix)]
    #[test]
    fn os_queue_targets_validate_before_spawning_anything() {
        for queue in ["", "   ", "bad\nqueue", "bad\0queue"] {
            let target = PrinterTarget::OsQueue(queue.to_string());
            let error =
                submit_tspl(&target, "job", b"^XA", Duration::from_secs(1)).unwrap_err();
            assert_eq!(error.kind, PrintErrorKind::InvalidTarget, "queue {queue:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn wide_strings_are_nul_terminated_utf16() {
        let encoded = to_wide_nul("AB");
        assert_eq!(encoded, vec![0x0041, 0x0042, 0x0000]);
        assert_eq!(*encoded.last().unwrap(), 0);
    }
}
