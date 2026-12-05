//! Per-user sticker settings persistence.
//!
//! Pure file helpers: the caller supplies the path (the running app resolves it
//! beside the per-user app data, not inside a database or the executable). No
//! global path, no environment lookup and no printer access live here.
//!
//! Writes go to a temporary file in the same directory and are then atomically
//! renamed over the destination, so an interrupted or failed save leaves the
//! previous good file untouched. Concurrent instances are unsupported (as the
//! plan states); settings are not synchronized.

use std::error::Error;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::model::StickerSettings;

/// On-disk settings schema version.
///
/// Version 2 stores a list of named printer targets plus the selected target
/// id. A version-1 file (single anonymous `target`) is rejected as an
/// unsupported version and left untouched rather than silently dropping the
/// operator's configured printer.
pub const SETTINGS_SCHEMA_VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
struct SettingsFile {
    version: u32,
    settings: StickerSettings,
}

/// Read only the version first, so a future file is reported as an unsupported
/// version even if its settings shape is unknown to this build.
#[derive(Deserialize)]
struct VersionProbe {
    version: u32,
}

/// Failure reading or writing the settings file.
#[derive(Debug)]
pub enum SettingsError {
    Io(std::io::Error),
    Json(serde_json::Error),
    UnsupportedVersion(u32),
}

impl fmt::Display for SettingsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "sticker settings I/O failed: {error}"),
            Self::Json(error) => write!(formatter, "sticker settings are invalid: {error}"),
            Self::UnsupportedVersion(version) => write!(
                formatter,
                "sticker settings version {version} is not supported"
            ),
        }
    }
}

impl Error for SettingsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::UnsupportedVersion(_) => None,
        }
    }
}

impl From<std::io::Error> for SettingsError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<serde_json::Error> for SettingsError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

/// Load settings from `path`.
///
/// A missing file yields `Ok(None)` (first run). A present but invalid or
/// future-versioned file yields `Err` and leaves the file on disk untouched.
pub fn load_settings(path: &Path) -> Result<Option<StickerSettings>, SettingsError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(SettingsError::Io(error)),
    };
    let probe: VersionProbe = serde_json::from_slice(&bytes)?;
    if probe.version != SETTINGS_SCHEMA_VERSION {
        return Err(SettingsError::UnsupportedVersion(probe.version));
    }
    let file: SettingsFile = serde_json::from_slice(&bytes)?;
    Ok(Some(file.settings))
}

/// Save settings to `path` via a temp file plus atomic rename.
///
/// On any failure the previous file (if any) is left as it was: the temporary
/// file is written first and only then renamed over the destination.
pub fn save_settings(path: &Path, settings: &StickerSettings) -> Result<(), SettingsError> {
    let file = SettingsFile {
        version: SETTINGS_SCHEMA_VERSION,
        settings: settings.clone(),
    };
    let json = serde_json::to_vec_pretty(&file)?;

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let temporary = temporary_path(path);
    {
        let mut handle = fs::File::create(&temporary)?;
        handle.write_all(&json)?;
        handle.sync_all()?;
    }
    match fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            Err(SettingsError::Io(error))
        }
    }
}

fn temporary_path(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{}.{}.tmp", std::process::id(), sequence));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printing::model::{
        DateSource, NamedPrinterTarget, PriceSource, PrinterTarget, StickerSettings,
    };

    fn unique_dir() -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "jainam-print-settings-{}-{}",
            std::process::id(),
            sequence
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }

    /// A USB OS queue and a raw TCP host coexist as two named targets, with the
    /// raw TCP one selected.
    fn custom_settings() -> StickerSettings {
        StickerSettings {
            targets: vec![
                NamedPrinterTarget {
                    id: "usb-te244".to_string(),
                    name: "TE244 (USB)".to_string(),
                    target: PrinterTarget::OsQueue("TE244".to_string()),
                },
                NamedPrinterTarget {
                    id: "lan-jetdirect".to_string(),
                    name: "LAN printer".to_string(),
                    target: PrinterTarget::RawTcp {
                        host: "192.168.1.50".to_string(),
                        port: 9100,
                    },
                },
            ],
            selected_target_id: Some("lan-jetdirect".to_string()),
            price_source: PriceSource::Mrp,
            date_source: DateSource::Today,
            currency_mark: "Rs.".to_string(),
            ..StickerSettings::default()
        }
    }

    #[test]
    fn multiple_named_targets_round_trip_and_resolve_selection() {
        let dir = unique_dir();
        let path = dir.join("sticker-printers.json");
        let settings = custom_settings();
        save_settings(&path, &settings).unwrap();

        let loaded = load_settings(&path).unwrap().unwrap();
        assert_eq!(loaded, settings);
        assert_eq!(loaded.targets.len(), 2);
        assert_eq!(
            loaded.targets[0].target,
            PrinterTarget::OsQueue("TE244".to_string())
        );
        assert_eq!(
            loaded.targets[1].target,
            PrinterTarget::RawTcp {
                host: "192.168.1.50".to_string(),
                port: 9100,
            }
        );
        // The transport lane gets exactly the selected target.
        assert_eq!(loaded.selected_target(), Some(&loaded.targets[1].target));
        assert_eq!(loaded.target_by_id("usb-te244"), Some(&loaded.targets[0]));
        cleanup(&dir);
    }

    #[test]
    fn default_settings_select_no_target() {
        let settings = StickerSettings::default();
        assert!(settings.targets.is_empty());
        assert_eq!(settings.selected_target_id, None);
        assert_eq!(settings.selected_target(), None);
    }

    #[test]
    fn stale_selected_id_does_not_fall_back_to_another_target() {
        let mut settings = custom_settings();
        settings.selected_target_id = Some("removed-target".to_string());
        assert_eq!(settings.selected_target(), None);
    }

    #[test]
    fn version_1_single_target_file_is_rejected_and_untouched() {
        let dir = unique_dir();
        let path = dir.join("sticker-printers.json");
        let legacy = br#"{"version":1,"settings":{"target":{"kind":"os_queue","value":"TE244"}}}"#;
        fs::write(&path, legacy).unwrap();
        match load_settings(&path) {
            Err(SettingsError::UnsupportedVersion(1)) => {}
            other => panic!("expected unsupported version 1, got {other:?}"),
        }
        assert_eq!(fs::read(&path).unwrap(), legacy);
        cleanup(&dir);
    }

    #[test]
    fn saved_file_stamps_the_current_version() {
        let dir = unique_dir();
        let path = dir.join("sticker-printers.json");
        save_settings(&path, &custom_settings()).unwrap();
        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            raw["version"],
            serde_json::json!(SETTINGS_SCHEMA_VERSION),
            "unexpected on-disk version"
        );
        cleanup(&dir);
    }

    #[test]
    fn missing_file_is_first_run_not_an_error() {
        let dir = unique_dir();
        let path = dir.join("sticker-printers.json");
        assert!(load_settings(&path).unwrap().is_none());
        cleanup(&dir);
    }

    #[test]
    fn save_then_load_round_trips_exactly() {
        let dir = unique_dir();
        let path = dir.join("nested").join("sticker-printers.json");
        let settings = custom_settings();
        save_settings(&path, &settings).unwrap();
        assert_eq!(load_settings(&path).unwrap(), Some(settings));
        cleanup(&dir);
    }

    #[test]
    fn second_save_replaces_the_first() {
        let dir = unique_dir();
        let path = dir.join("sticker-printers.json");
        save_settings(&path, &StickerSettings::default()).unwrap();
        let replacement = custom_settings();
        save_settings(&path, &replacement).unwrap();
        assert_eq!(load_settings(&path).unwrap(), Some(replacement));
        cleanup(&dir);
    }

    #[test]
    fn invalid_json_reports_error_and_keeps_file() {
        let dir = unique_dir();
        let path = dir.join("sticker-printers.json");
        fs::write(&path, b"{ not valid json").unwrap();
        let before = fs::read(&path).unwrap();
        assert!(load_settings(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        cleanup(&dir);
    }

    #[test]
    fn future_version_is_rejected() {
        let dir = unique_dir();
        let path = dir.join("sticker-printers.json");
        fs::write(&path, br#"{"version":99,"settings":null}"#).unwrap();
        match load_settings(&path) {
            Err(SettingsError::UnsupportedVersion(99)) => {}
            other => panic!("expected unsupported version, got {other:?}"),
        }
        cleanup(&dir);
    }

    #[test]
    fn failed_save_leaves_the_existing_file_untouched() {
        let dir = unique_dir();
        let good = dir.join("sticker-printers.json");
        save_settings(&good, &StickerSettings::default()).unwrap();
        let before = fs::read(&good).unwrap();

        // Point the save at a path whose parent is a regular file, so creating
        // the parent directory (and therefore the temp file) must fail.
        let blocker = dir.join("blocker");
        fs::write(&blocker, b"x").unwrap();
        let bad = blocker.join("nested.json");
        assert!(save_settings(&bad, &custom_settings()).is_err());
        assert!(!bad.exists());

        // The earlier good file is unchanged.
        assert_eq!(fs::read(&good).unwrap(), before);
        cleanup(&dir);
    }
}
