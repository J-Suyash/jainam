//! Minimal dependency-free diagnostic logging for the desktop application.
//!
//! Logs go to a dated file under the data directory. Initialisation is optional:
//! library tests and tools that never call [`init`] stay silent. Nothing here
//! logs bill contents, contact details or credentials—only lifecycle events,
//! paths, schema versions and error text.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static LOG_FILE: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
const KEEP_FILES: usize = 14;

fn slot() -> &'static Mutex<Option<PathBuf>> {
    LOG_FILE.get_or_init(|| Mutex::new(None))
}

/// Create the log directory, start today's file, prune old files, install a
/// panic hook and return the active path. Failure to create a file is reported
/// to stderr but never prevents the application from starting.
pub fn init(directory: &Path) -> Option<PathBuf> {
    let path = match fs::create_dir_all(directory) {
        Ok(()) => directory.join(format!("jainam-{}.log", utc_date())),
        Err(error) => {
            eprintln!(
                "Could not create log directory {}: {error}",
                directory.display()
            );
            return None;
        }
    };
    prune(directory);
    if let Ok(mut guard) = slot().lock() {
        *guard = Some(path.clone());
    }
    install_panic_hook();
    info(format!("logging started: {}", path.display()));
    Some(path)
}

pub fn current_path() -> Option<PathBuf> {
    slot().lock().ok().and_then(|guard| guard.clone())
}

pub fn info(message: impl AsRef<str>) {
    write("INFO", message.as_ref());
}

pub fn warn(message: impl AsRef<str>) {
    write("WARN", message.as_ref());
}

pub fn error(message: impl AsRef<str>) {
    write("ERROR", message.as_ref());
}

fn write(level: &str, message: &str) {
    let line = format!("{} [{level}] {}", utc_timestamp(), one_line(message));
    let path = slot().lock().ok().and_then(|guard| guard.clone());
    let Some(path) = path else {
        if level == "ERROR" {
            eprintln!("{line}");
        }
        return;
    };
    if level == "ERROR" {
        eprintln!("{line}");
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn one_line(message: &str) -> String {
    message.replace('\r', "").replace('\n', " | ")
}

fn install_panic_hook() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    let _ = INSTALLED.set(());
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        error(format!("panic: {info}\n{backtrace}"));
        previous(info);
    }));
}

fn prune(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("jainam-") && name.ends_with(".log"))
        })
        .collect();
    files.sort();
    let remove = files.len().saturating_sub(KEEP_FILES);
    for path in files.into_iter().take(remove) {
        let _ = fs::remove_file(path);
    }
}

/// UTC civil date `YYYY-MM-DD`, using integer Gregorian arithmetic. Avoids a
/// date-library dependency for a single filename/timestamp need.
fn utc_date() -> String {
    let (year, month, day, _, _, _) = utc_parts();
    format!("{year:04}-{month:02}-{day:02}")
}

fn utc_timestamp() -> String {
    let (year, month, day, hour, minute, second) = utc_parts();
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

fn utc_parts() -> (i64, u32, u32, u32, u32, u32) {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (
        year,
        month as u32,
        day as u32,
        (time / 3_600) as u32,
        (time % 3_600 / 60) as u32,
        (time % 60) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_and_timestamp_have_stable_shapes() {
        assert_eq!(utc_date().len(), 10);
        assert_eq!(utc_timestamp().len(), 23);
        assert!(utc_timestamp().ends_with(" UTC"));
    }

    #[test]
    fn messages_are_flattened_to_one_line() {
        assert_eq!(one_line("a\nb\r\nc"), "a | b | c");
    }
}
