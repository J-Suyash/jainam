//! Additive migration coverage with synthetic older layouts and exact text rows.
use jainam_inventory::storage::{LocalStore, StorageError};
use rusqlite::{Connection, types::Value};
use std::{collections::BTreeMap, path::PathBuf};
use uuid::Uuid;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = PathBuf::from("/tmp/opencode")
            .join(format!("jainam-commercial-migration-{}", Uuid::new_v4()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn db(&self) -> PathBuf {
        self.0.join("synthetic.sqlite3")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
const STEPS: [&str; 7] = [
    include_str!("../migrations/0001_initial.sql"),
    include_str!("../migrations/0002_purchase_documents.sql"),
    include_str!("../migrations/0003_purchase_item_commands.sql"),
    include_str!("../migrations/0004_purchase_completion.sql"),
    include_str!("../migrations/0005_sync.sql"),
    include_str!("../migrations/0006_sales.sql"),
    include_str!("../migrations/0007_sale_number_period.sql"),
];
fn rows(c: &Connection) -> BTreeMap<String, Vec<String>> {
    let mut names=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'commercial_%' AND name NOT LIKE 'sync_transport_%' ORDER BY name").unwrap();
    let names = names
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    names
        .into_iter()
        .map(|name| {
            let mut s = c.prepare(&format!("SELECT * FROM \"{name}\"")).unwrap();
            let n = s.column_count();
            let mut rows = s
                .query_map([], |r| {
                    (0..n)
                        .map(|i| r.get::<_, Value>(i))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap()
                .map(|r| format!("{:?}", r.unwrap()))
                .collect::<Vec<_>>();
            rows.sort();
            (name, rows)
        })
        .collect()
}
#[test]
fn v7_upgrade_preserves_all_legacy_rows_and_takes_a_nonoverwriting_backup() {
    let scratch = Scratch::new();
    let path = scratch.db();
    let raw = Connection::open(&path).unwrap();
    for sql in STEPS {
        raw.execute_batch(sql).unwrap();
    }
    raw.execute_batch("PRAGMA user_version=7; INSERT INTO parties(id,name,phone,created_at_ms,updated_at_ms) VALUES('synthetic-party','Synthetic current contact','9000000000',1,1);
        INSERT INTO items(id,name,created_at_ms,updated_at_ms) VALUES('synthetic-item','Synthetic exact stock',1,1);
        INSERT INTO item_stock(item_id,quantity,updated_at_ms) VALUES('synthetic-item','-0.0000000000000000000000000001',1);
        INSERT INTO sync_seen_ops(op_id,server_seq,applied_at_ms) VALUES('synthetic-old-operation',7,1);").unwrap();
    let before = rows(&raw);
    drop(raw);
    let store = LocalStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 8);
    drop(store);
    let raw = Connection::open(&path).unwrap();
    assert_eq!(rows(&raw), before);
    assert_eq!(
        raw.query_row("SELECT COUNT(*) FROM commercial_operations", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        raw.query_row("SELECT COUNT(*) FROM commercial_money_facts", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let backups = std::fs::read_dir(&scratch.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .contains("backup-v")
        })
        .collect::<Vec<_>>();
    assert_eq!(backups.len(), 1);
    let backup = Connection::open(&backups[0]).unwrap();
    assert_eq!(rows(&backup), before);
    assert_eq!(
        backup
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        7
    );
    drop(raw);
    let reopened = LocalStore::open(&path).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), 8);
}
#[test]
fn every_known_stamped_and_unstamped_old_layout_migrates_without_dropping_rows() {
    for version in 1..=7 {
        for stamped in [false, true] {
            let scratch = Scratch::new();
            let path = scratch.db();
            let c = Connection::open(&path).unwrap();
            for sql in STEPS.iter().take(version) {
                c.execute_batch(sql).unwrap();
            }
            c.execute_batch("INSERT INTO parties(id,name,created_at_ms,updated_at_ms) VALUES('synthetic-legacy','Synthetic unchanged',1,1);").unwrap();
            if stamped {
                c.execute_batch(&format!("PRAGMA user_version={version}"))
                    .unwrap();
            }
            drop(c);
            let store = LocalStore::open(&path).unwrap();
            assert_eq!(store.schema_version().unwrap(), 8);
            drop(store);
            let c = Connection::open(&path).unwrap();
            assert_eq!(
                c.query_row(
                    "SELECT name FROM parties WHERE id='synthetic-legacy'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
                "Synthetic unchanged"
            );
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM commercial_promises", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }
}
#[test]
fn future_and_foreign_layouts_are_refused_without_commercial_tables_or_schema_stamp_changes() {
    for future in [false, true] {
        let scratch = Scratch::new();
        let path = scratch.db();
        let c = Connection::open(&path).unwrap();
        c.execute_batch("CREATE TABLE synthetic_foreign(value TEXT); INSERT INTO synthetic_foreign VALUES('keep');").unwrap();
        if future {
            c.execute_batch("PRAGMA user_version=9;").unwrap();
        }
        drop(c);
        let error = LocalStore::open(&path).err().unwrap();
        if future {
            assert!(matches!(error, StorageError::FutureSchema(9)));
        } else {
            assert!(matches!(error, StorageError::ForeignDatabase));
        }
        let c = Connection::open(&path).unwrap();
        assert_eq!(
            c.query_row("SELECT value FROM synthetic_foreign", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "keep"
        );
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'commercial_%'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }
}
