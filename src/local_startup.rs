//! Same-path, offline storage bootstrap shared by startup and connection retry.
//!
//! A failed open never resets the file or silently selects an empty replacement.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use jainam_inventory::storage::LocalStore;
use jainam_inventory::ui_drafts::DraftStore;

pub(crate) fn open_local_store(path: &Path) -> Result<LocalStore, Box<dyn std::error::Error>> {
    validate_inventory_path(path)?;
    create_parent(path)?;
    Ok(LocalStore::open(path)?)
}

pub(crate) fn open_draft_store(path: &Path) -> (Option<DraftStore>, String) {
    if let Err(error) = create_parent(path) {
        return (
            None,
            format!(
                "unavailable — could not prepare {}: {error}",
                path.display()
            ),
        );
    }
    match DraftStore::open(path) {
        Ok(store) => (Some(store), format!("ready at {}", path.display())),
        Err(error) => (None, format!("unavailable — {error} ({})", path.display())),
    }
}

fn create_parent(path: &Path) -> Result<(), std::io::Error> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

pub(crate) fn drafts_path_for(database_path: &Path) -> PathBuf {
    database_path.with_file_name("purchase-ui-drafts.sqlite3")
}

/// Sibling draft file reserved for the future sale-entry page. Sale drafts get
/// their own connection and file so purchase session state is never touched.
/// Nothing opens this path yet — the sale page does not exist — but the
/// existing [`open_draft_store`] is already path-generic, so the later phase
/// can call `open_draft_store(&sale_drafts_path_for(...))` without any new
/// opening logic.
#[allow(dead_code)]
pub(crate) fn sale_drafts_path_for(database_path: &Path) -> PathBuf {
    database_path.with_file_name("sale-ui-drafts.sqlite3")
}

pub(crate) fn local_database_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let path = if let Some(path) = env::var_os("JAINAM_DB_PATH") {
        PathBuf::from(path)
    } else {
        default_data_directory()?.join("inventory.sqlite3")
    };
    validate_inventory_path(&path)?;
    Ok(path)
}

fn validate_inventory_path(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return Err(
            "inventory requires a persistent file path; JAINAM_DB_PATH cannot be blank or :memory:"
                .into(),
        );
    }
    Ok(())
}

fn default_data_directory() -> Result<PathBuf, Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    {
        let home = env::var_os("HOME").ok_or("HOME is not set")?;
        return Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("JainamBookHouse"));
    }

    #[cfg(target_os = "windows")]
    {
        let local_app_data = env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?;
        return Ok(PathBuf::from(local_app_data).join("JainamBookHouse"));
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg_data_home) = env::var_os("XDG_DATA_HOME") {
            return Ok(PathBuf::from(xdg_data_home).join("jainam-book-house"));
        }
        let home = env::var_os("HOME").ok_or("HOME is not set")?;
        Ok(PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("jainam-book-house"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jainam_inventory::storage::AuditActor;
    use uuid::Uuid;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = if cfg!(target_os = "linux") {
                PathBuf::from("/tmp/opencode")
            } else {
                env::temp_dir()
            };
            let path = root.join(format!("jainam-startup-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn fresh_offline_start_creates_missing_parents_and_retains_catalog_after_reopen() {
        let fixture = Fixture::new();
        let path = fixture.0.join("not-created/shop/inventory.sqlite3");
        assert!(!path.exists());
        let mut store = open_local_store(&path).unwrap();
        assert!(path.is_file());
        let party_id = store
            .create_party(
                "Offline supplier",
                None,
                Some("9876543210"),
                None,
                None,
                AuditActor::default(),
            )
            .unwrap();
        drop(store);
        let store = open_local_store(&path).unwrap();
        let matches = store
            .search_purchase_parties("Offline supplier", 10)
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].party_id, party_id);
        assert_eq!(matches[0].phone, "9876543210");
    }

    #[test]
    fn retry_opens_the_same_path_after_parent_obstacle_is_resolved() {
        let fixture = Fixture::new();
        let parent = fixture.0.join("shop");
        fs::write(&parent, "test-owned path obstacle").unwrap();
        let path = parent.join("inventory.sqlite3");
        assert!(open_local_store(&path).is_err());
        assert!(!path.exists());
        fs::remove_file(&parent).unwrap();
        let store = open_local_store(&path).unwrap();
        assert!(path.is_file());
        assert!(store.schema_version().unwrap() >= 3);
    }

    #[test]
    fn corrupt_inventory_is_not_replaced_on_retry() {
        let fixture = Fixture::new();
        let path = fixture.0.join("inventory.sqlite3");
        let original = b"not a SQLite database - preserve this test file";
        fs::write(&path, original).unwrap();
        assert!(open_local_store(&path).is_err());
        assert!(open_local_store(&path).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[test]
    fn startup_refuses_transient_database_paths_instead_of_claiming_offline_durability() {
        assert!(open_local_store(Path::new("")).is_err());
        assert!(open_local_store(Path::new(":memory:")).is_err());
    }

    #[test]
    fn inventory_and_session_stores_are_distinct_and_survive_independent_reopen() {
        let fixture = Fixture::new();
        let inventory = fixture.0.join("shop/inventory.sqlite3");
        let session = drafts_path_for(&inventory);
        assert_ne!(inventory, session);
        let store = open_local_store(&inventory).unwrap();
        let (draft, _) = open_draft_store(&session);
        let mut draft = draft.unwrap();
        let raw = serde_json::json!({"supplier": {"name": "unfinished"}, "lines": []});
        draft.save("startup-test", 0, &raw).unwrap();
        drop(store);
        drop(draft);
        let store = open_local_store(&inventory).unwrap();
        assert!(
            store
                .search_purchase_parties("unfinished", 10)
                .unwrap()
                .is_empty()
        );
        let (draft, _) = open_draft_store(&session);
        assert!(draft.unwrap().load("startup-test").unwrap().is_some());
    }

    #[test]
    fn sale_drafts_path_is_a_distinct_sibling_file() {
        let fixture = Fixture::new();
        let inventory = fixture.0.join("shop/inventory.sqlite3");
        let purchase = drafts_path_for(&inventory);
        let sale = sale_drafts_path_for(&inventory);
        assert_ne!(purchase, sale);
        assert_ne!(sale, inventory);
        assert_eq!(sale.parent(), purchase.parent());
        // Opening the sale draft file works through the same generic opener
        // and never touches the purchase draft file.
        let (sale_store, status) = open_draft_store(&sale);
        assert!(sale_store.is_some(), "{status}");
        assert!(!purchase.exists());
    }
}
