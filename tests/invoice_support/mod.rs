//! Only creates NEW synthetic databases. No environment database path is read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jainam_inventory::invoice::{CompletedSaleFacts, Result};
use jainam_inventory::purchase_document::PurchaseAttribution;
use jainam_inventory::sale_completion::{CompleteSaleBill, CompleteSaleReceipt, SalePaymentInput};
use jainam_inventory::sale_document::{
    BillAdjustmentCapture, CustomerCapture, DiscountMode, IdentityResolution, PaymentMode,
    SaleCapture, SaleLineCapture,
};
use jainam_inventory::storage::{
    CreatePurchaseItemOnAdd, LocalStore, SaveSaleCapture, SavedSaleReceipt,
};
use rusqlite::{Connection, OpenFlags, types::Value};
use uuid::Uuid;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let parent = if cfg!(target_os = "linux") {
            PathBuf::from("/tmp/opencode")
        } else {
            std::env::temp_dir()
        };
        let path = parent.join(format!("jainam-invoice-phase-a-{}", Uuid::new_v4()));
        // Fail on collision rather than open an existing fixture/database.
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Fixture {
    // Fields drop in declaration order: close the store before Scratch cleans
    // up its uniquely created directory (including SQLite sidecars).
    pub store: LocalStore,
    pub capture: SaleCapture,
    pub database: PathBuf,
    _scratch: Scratch,
}

impl Fixture {
    pub fn new() -> Self {
        let scratch = Scratch::new();
        let database = scratch.0.join("synthetic-inventory.sqlite3");
        assert!(!database.exists());
        let mut store = LocalStore::open(&database).unwrap();
        let device = Uuid::new_v4();
        store
            .register_purchase_device(device, "Synthetic invoice test device")
            .unwrap();
        let document_id = Uuid::new_v4();
        let mut lines = Vec::new();
        for (index, (name, quantity, rate, discount, mrp)) in [
            ("Sample notebook", "2", "100", "10", "120"),
            ("Sample stationery pack", "3", "65", "0", "75"),
        ]
        .into_iter()
        .enumerate()
        {
            let item = store
                .create_purchase_item_on_add(CreatePurchaseItemOnAdd {
                    command_id: Uuid::new_v4(),
                    device_id: device,
                    name: name.into(),
                    group_name: None,
                    barcode: None,
                    hsn_code: Some("4901".into()),
                })
                .unwrap();
            let seq = index as u64 + 1;
            lines.push(SaleLineCapture {
                line_id: Uuid::new_v5(&document_id, &seq.to_be_bytes()),
                item_id: Some(item.item_id),
                identity_resolution: IdentityResolution::ExplicitManual,
                barcode: item.barcode.unwrap_or_default(),
                item_name: name.into(),
                group: "Stationery".into(),
                quantity: quantity.into(),
                selling_price: rate.into(),
                item_discount_mode: DiscountMode::Percent,
                item_discount_value: discount.into(),
                mrp: mrp.into(),
                seq,
            });
        }
        let capture = SaleCapture {
            document_id,
            customer: CustomerCapture {
                party_id: None,
                name: "Synthetic Customer".into(),
                contact: "9000000000".into(),
                address: "Synthetic address\nSynthetic town".into(),
                gstin: String::new(),
                email: String::new(),
            },
            sale_number: String::new(),
            bill_date: "12/12/2026".into(),
            payment_mode: PaymentMode::Credit,
            lines,
            adjustment: BillAdjustmentCapture {
                discount_mode: DiscountMode::Rupees,
                discount_value: "25".into(),
                freight: "5".into(),
                roundoff: "0".into(),
            },
        };
        Self {
            store,
            capture,
            database,
            _scratch: scratch,
        }
    }

    pub fn request(&self, expected: i64, completed: i64, paid: &str) -> CompleteSaleBill {
        CompleteSaleBill {
            command_id: Uuid::new_v4(),
            document_id: self.capture.document_id,
            expected_revision: expected,
            expected_completed_revision: completed,
            capture: self.capture.clone(),
            attribution: attribution(),
            payments: if paid == "0" {
                vec![]
            } else {
                vec![payment("upi", paid)]
            },
            allow_duplicate_sale_number: false,
        }
    }

    pub fn complete(&mut self) -> CompleteSaleReceipt {
        self.store
            .complete_sale_bill(self.request(0, 0, "150"))
            .unwrap()
    }

    pub fn save(&mut self, expected: i64) -> SavedSaleReceipt {
        self.store
            .save_sale_capture(SaveSaleCapture {
                command_id: Uuid::new_v4(),
                expected_revision: expected,
                capture: self.capture.clone(),
                attribution: attribution(),
            })
            .unwrap()
    }

    pub fn facts(&self, revision: Option<i64>) -> Result<CompletedSaleFacts> {
        self.store
            .load_completed_sale_facts(self.capture.document_id, revision)
    }

    pub fn raw(&self) -> Connection {
        Connection::open(&self.database).unwrap()
    }
}

fn attribution() -> PurchaseAttribution {
    PurchaseAttribution {
        user_id: None,
        device_id: None,
        client_ip: None,
    }
}

pub fn payment(method: &str, amount: &str) -> SalePaymentInput {
    SalePaymentInput {
        payment_id: Uuid::new_v4(),
        method: method.into(),
        amount: amount.into(),
        reference: "SYNTHETIC-ONLY".into(),
    }
}

/// Full logical contents, including every row/column, sqlite_sequence, schema
/// definitions and the schema stamp. Read-only connection; no checkpoint or
/// migration. Tests use isolated fixtures, with no concurrent schema writer.
#[derive(Debug, PartialEq, Eq)]
pub struct DatabaseSnapshot {
    user_version: i64,
    schema_version: i64,
    tables: BTreeMap<String, Vec<String>>,
}

pub fn snapshot(path: &Path) -> DatabaseSnapshot {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    let mut tables = BTreeMap::new();
    tables.insert("sqlite_master".into(), rows(&connection, "sqlite_master"));
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let names = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap();
    for name in names {
        let name = name.unwrap();
        tables.insert(name.clone(), rows(&connection, &name));
    }
    DatabaseSnapshot {
        user_version: connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap(),
        schema_version: connection
            .query_row("PRAGMA schema_version", [], |row| row.get(0))
            .unwrap(),
        tables,
    }
}

fn rows(connection: &Connection, table: &str) -> Vec<String> {
    // Only fixture-owned names discovered from sqlite_master; quote even those.
    let sql = format!("SELECT * FROM \"{}\"", table.replace('"', "\"\""));
    let mut statement = connection.prepare(&sql).unwrap();
    let columns = statement.column_count();
    let rows = statement
        .query_map([], |row| {
            (0..columns)
                .map(|i| row.get::<_, Value>(i))
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap();
    let mut values = rows
        .map(|row| format!("{:?}", row.unwrap()))
        .collect::<Vec<_>>();
    values.sort();
    values
}
