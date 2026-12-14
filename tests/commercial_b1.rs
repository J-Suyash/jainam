//! Internal commercial kernel tests; uniquely created synthetic databases only.
use std::path::PathBuf;

use jainam_inventory::{
    commercial::*,
    purchase_document::PurchaseAttribution,
    sale_completion::CompleteSaleBill,
    sale_document::*,
    storage::commercial::{self, import_confirmed_action_in_tx, ingest_commercial_action_in_tx},
    storage::{AuditActor, CreatePurchaseItemOnAdd, LocalStore, SaveSaleCapture, StorageError},
};
use rusqlite::{Connection, TransactionBehavior};
use uuid::Uuid;

fn attribution() -> PurchaseAttribution {
    PurchaseAttribution {
        user_id: None,
        device_id: None,
        client_ip: None,
    }
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p =
            PathBuf::from("/tmp/opencode").join(format!("jainam-commercial-b1-{}", Uuid::new_v4()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
struct Fixture {
    store: LocalStore,
    path: PathBuf,
    context: RecordingContext,
    party: Uuid,
    counter: CounterBinding,
    capture: SaleCapture,
    _scratch: Scratch,
}
impl Fixture {
    fn new() -> Self {
        let scratch = Scratch::new();
        let path = scratch.0.join("synthetic.sqlite3");
        let mut store = LocalStore::open(&path).unwrap();
        let party = store
            .create_party(
                "Synthetic customer",
                None,
                Some("9000000000"),
                None,
                None,
                AuditActor::default(),
            )
            .unwrap();
        let device = Uuid::new_v4();
        store
            .register_purchase_device(device, "Synthetic counter")
            .unwrap();
        let item = store
            .create_purchase_item_on_add(CreatePurchaseItemOnAdd {
                command_id: Uuid::new_v4(),
                device_id: device,
                name: "Synthetic book".into(),
                group_name: None,
                barcode: None,
                hsn_code: None,
            })
            .unwrap();
        let document_id = Uuid::new_v4();
        let capture = SaleCapture {
            document_id,
            customer: CustomerCapture {
                party_id: Some(party),
                name: "Synthetic customer".into(),
                contact: "9000000000".into(),
                address: String::new(),
                gstin: String::new(),
                email: String::new(),
            },
            sale_number: "SYNTHETIC-1".into(),
            bill_date: "12/12/2026".into(),
            payment_mode: PaymentMode::Credit,
            lines: vec![SaleLineCapture {
                line_id: Uuid::new_v5(&document_id, &1_u64.to_be_bytes()),
                item_id: Some(item.item_id),
                identity_resolution: IdentityResolution::ExplicitManual,
                barcode: item.barcode.unwrap(),
                item_name: "Synthetic book".into(),
                group: String::new(),
                quantity: "1".into(),
                selling_price: "200".into(),
                item_discount_mode: DiscountMode::Rupees,
                item_discount_value: "0".into(),
                mrp: "200".into(),
                seq: 1,
            }],
            adjustment: BillAdjustmentCapture {
                discount_mode: DiscountMode::Rupees,
                discount_value: "0".into(),
                freight: "0".into(),
                roundoff: "0".into(),
            },
        };
        store
            .complete_sale_bill(CompleteSaleBill {
                command_id: Uuid::new_v4(),
                document_id,
                expected_revision: 0,
                expected_completed_revision: 0,
                capture: capture.clone(),
                attribution: attribution(),
                payments: vec![],
                allow_duplicate_sale_number: false,
            })
            .unwrap();
        let context = RecordingContext {
            authority_id: Uuid::new_v4(),
            issuer_instance_id: Uuid::new_v4(),
            recorded_at_ms: 1_797_033_600_000,
        };
        let counter = CounterBinding {
            counter_id: Uuid::new_v4(),
            authority_id: context.authority_id,
            issuer_instance_id: context.issuer_instance_id,
            code: "C1".into(),
            display_name: "Synthetic C1".into(),
        };
        Self {
            store,
            path,
            context,
            party,
            counter,
            capture,
            _scratch: scratch,
        }
    }
    fn raw(&self) -> Connection {
        let c = Connection::open(&self.path).unwrap();
        c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=3000;")
            .unwrap();
        c
    }
    fn fork(&self) -> Self {
        let scratch = Scratch::new();
        let path = scratch.0.join("synthetic.sqlite3");
        self.raw()
            .execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap();
        Self {
            store: LocalStore::open(&path).unwrap(),
            path,
            context: self.context.clone(),
            party: self.party,
            counter: self.counter.clone(),
            capture: self.capture.clone(),
            _scratch: scratch,
        }
    }
    fn request(&self, command: CommercialCommand) -> CommercialRequest {
        CommercialRequest {
            context: CommandContext {
                command_id: Uuid::new_v4(),
                attribution: attribution(),
            },
            command,
        }
    }
    fn record(&mut self, command: CommercialCommand) -> CommercialAction {
        let request = self.request(command);
        let id = request.context.command_id;
        self.store
            .record_commercial_action(request, self.context.clone())
            .unwrap();
        self.store.load_commercial_action(id).unwrap().unwrap()
    }
    fn ingest(&self, action: CommercialAction) -> PulledCommercialRecord {
        let mut c = self.raw();
        let tx = c
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let record = ingest_commercial_action_in_tx(
            &tx,
            action,
            ReplayContext {
                authority_id: self.context.authority_id,
                authenticated_sender: Some(Uuid::new_v4()),
                received_at_ms: self.context.recorded_at_ms + 5,
            },
        )
        .unwrap();
        tx.commit().unwrap();
        record
    }
    fn import(&self, r: PulledCommercialRecord) -> ImportOutcome {
        let mut c = self.raw();
        let tx = c
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let out = import_confirmed_action_in_tx(&tx, r).unwrap();
        tx.commit().unwrap();
        out
    }
    fn seed_note(&mut self, value: &str) -> (Uuid, Vec<PulledCommercialRecord>) {
        let a = self.record(CommercialCommand::RegisterCounter {
            binding: self.counter.clone(),
        });
        let register = self.ingest(a);
        let command = CommercialCommand::IssueCredit {
            expected_revision: 0,
            capture: self.credit(value),
        };
        let a = self.record(command);
        let id = a.issued_facts.documents[0].note_id;
        let issue = self.ingest(a);
        (id, vec![register, issue])
    }
    fn credit(&self, value: &str) -> CreditCapture {
        CreditCapture {
            document_id: Uuid::new_v4(),
            customer_party_id: Some(self.party),
            counter_id: Some(self.counter.counter_id),
            issue_date: "12/12/2026".into(),
            amount: value.into(),
            reason: "Synthetic commercial grant".into(),
        }
    }
    fn bill(&self) -> BillKey {
        BillKey {
            kind: BillKind::Sale,
            document_id: self.capture.document_id,
        }
    }
    fn add_bill(&mut self, total: &str) -> SaleCapture {
        let mut capture = self.capture.clone();
        capture.document_id = Uuid::new_v4();
        capture.sale_number = format!("SYNTHETIC-{}", Uuid::new_v4());
        capture.lines[0].line_id = Uuid::new_v5(&capture.document_id, &1_u64.to_be_bytes());
        capture.lines[0].selling_price = total.into();
        self.store
            .complete_sale_bill(CompleteSaleBill {
                command_id: Uuid::new_v4(),
                document_id: capture.document_id,
                expected_revision: 0,
                expected_completed_revision: 0,
                capture: capture.clone(),
                attribution: attribution(),
                payments: vec![],
                allow_duplicate_sale_number: false,
            })
            .unwrap();
        capture
    }
    fn settle(&self, note: Uuid, value: &str) -> CommercialCommand {
        CommercialCommand::SettleBill {
            bill: self.bill(),
            guard: self
                .store
                .commercial_bill_balance(self.bill(), Projection::LocalEffective)
                .unwrap()
                .guard,
            tenders: vec![SettlementTender::Credit {
                entry_id: Uuid::new_v4(),
                note_id: note,
                amount: value.into(),
                guard: self
                    .store
                    .commercial_credit_note(note, Projection::LocalEffective)
                    .unwrap()
                    .guard,
            }],
        }
    }
    fn reverse(&self, ids: Vec<Uuid>, money: bool) -> CommercialCommand {
        let mut keys = std::collections::BTreeSet::new();
        for id in &ids {
            keys.insert(commercial::entry_resource(*id));
            let raw:String=self.raw().query_row("SELECT claim_json FROM commercial_claims WHERE claim_id=?1 AND claim_kind IN ('credit','money')",[id.to_string()],|r|r.get(0)).unwrap();
            match serde_json::from_str::<CommercialClaim>(&raw)
                .unwrap()
                .effect
            {
                ClaimKind::MoneyAllocation { bill, .. } => {
                    keys.insert(commercial::bill_resource(&bill.bill));
                }
                ClaimKind::CreditAllocation { bill, note } => {
                    keys.insert(commercial::bill_resource(&bill.bill));
                    keys.insert(commercial::note_resource(note.note_id));
                }
                _ => panic!(),
            }
        }
        CommercialCommand::ReverseSettlement {
            entry_ids: ids,
            reason: "Synthetic reversal".into(),
            expected_resources: keys
                .iter()
                .map(|key| {
                    self.store
                        .commercial_resource_witness(key, Projection::LocalEffective)
                        .unwrap()
                })
                .collect(),
            money_reversal_confirmed: money,
        }
    }
    fn count(&self, table: &str) -> i64 {
        self.raw()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }
}

#[test]
fn canonical_vectors_are_sorted_framed_and_exact_not_normalized_requests() {
    let value = serde_json::json!({"z":[{"b":"01.00","a":null},3],"a":"₹"});
    assert_eq!(
        canonical(&value).unwrap(),
        "{\"a\":\"₹\",\"z\":[{\"a\":null,\"b\":\"01.00\"},3]}"
    );
    assert_eq!(
        content_hash("d", &serde_json::json!({"b":2,"a":1})).unwrap(),
        content_hash("d", &serde_json::json!({"a":1,"b":2})).unwrap()
    );
    assert_ne!(
        content_hash("d", &[1, 2]).unwrap(),
        content_hash("d", &[2, 1]).unwrap()
    );
    assert_ne!(
        content_hash("d", &1).unwrap(),
        content_hash("e", &1).unwrap()
    );
    assert!(canonical(&serde_json::json!({"bad":0.1})).is_err());
}

#[test]
fn draft_revision_issue_number_and_original_raw_identity_are_atomic_and_immutable() {
    let mut f = Fixture::new();
    let a = f.record(CommercialCommand::RegisterCounter {
        binding: f.counter.clone(),
    });
    f.ingest(a);
    let mut capture = f.credit("");
    let document = capture.document_id;
    f.record(CommercialCommand::SaveCreditDraft {
        expected_revision: 0,
        capture: capture.clone(),
    });
    capture.amount = " +100.00 ".into();
    f.record(CommercialCommand::SaveCreditDraft {
        expected_revision: 1,
        capture: capture.clone(),
    });
    assert_eq!(f.count("commercial_outbox"), 1);
    let request = f.request(CommercialCommand::IssueCredit {
        expected_revision: 2,
        capture,
    });
    let receipt = f
        .store
        .record_commercial_action(request.clone(), f.context.clone())
        .unwrap();
    let LocalResult::CreditIssued {
        issuance, number, ..
    } = &receipt.result
    else {
        panic!()
    };
    assert_eq!(issuance.origin_revision, 3);
    assert_eq!(issuance.document_id, document);
    assert_eq!(number, "CN/C1/26-27/00001");
    let before = f.count("commercial_operations");
    assert_eq!(
        f.store
            .record_commercial_action(
                request.clone(),
                RecordingContext {
                    recorded_at_ms: 99,
                    ..f.context.clone()
                }
            )
            .unwrap(),
        receipt
    );
    let mut changed = request.clone();
    if let CommercialCommand::IssueCredit { capture, .. } = &mut changed.command {
        capture.amount = "100".into();
    }
    assert!(matches!(
        f.store.record_commercial_action(changed, f.context.clone()),
        Err(CommercialError::CommandReused(_))
    ));
    assert_eq!(f.count("commercial_operations"), before);
    let action = f
        .store
        .load_commercial_action(receipt.command_id)
        .unwrap()
        .unwrap();
    assert!(action.raw_request_canonical.contains(" +100.00 "));
    assert_eq!(action.issued_facts.documents[0].amount, "100");
    let frozen = action.local_receipt.clone();
    let record = f.ingest(action.clone());
    assert!(
        record
            .replay_receipt
            .decisions
            .iter()
            .all(|d| d.disputed_amount == "0")
    );
    assert_eq!(
        f.store
            .load_commercial_action(receipt.command_id)
            .unwrap()
            .unwrap()
            .local_receipt,
        frozen
    );
    assert_eq!(f.import(record), ImportOutcome::AlreadyImported);
    assert!(
        f.store
            .record_commercial_action(
                f.request(CommercialCommand::SaveCreditDraft {
                    expected_revision: 3,
                    capture: f.credit("4")
                }),
                f.context.clone()
            )
            .is_err()
    );
}

#[test]
fn mixed_money_credit_settlement_and_disjoint_whole_entry_reversals_preserve_invoice() {
    let mut f = Fixture::new();
    let (note, _) = f.seed_note("100");
    let frozen = f
        .store
        .load_completed_sale_facts(f.capture.document_id, None)
        .unwrap();
    let view = f
        .store
        .commercial_bill_balance(f.bill(), Projection::LocalEffective)
        .unwrap();
    let guard = f
        .store
        .commercial_credit_note(note, Projection::LocalEffective)
        .unwrap()
        .guard;
    let money = Uuid::new_v4();
    let credit = Uuid::new_v4();
    let a = f.record(CommercialCommand::SettleBill {
        bill: f.bill(),
        guard: view.guard,
        tenders: vec![
            SettlementTender::Credit {
                entry_id: credit,
                note_id: note,
                amount: "70".into(),
                guard,
            },
            SettlementTender::Money {
                entry_id: money,
                method: TenderMethod::Upi,
                amount: "30".into(),
                reference: "Synthetic received transfer".into(),
            },
        ],
    });
    assert_eq!(
        f.store
            .commercial_bill_balance(f.bill(), Projection::Confirmed)
            .unwrap()
            .current_due,
        "200"
    );
    let local = f
        .store
        .commercial_bill_balance(f.bill(), Projection::LocalEffective)
        .unwrap();
    assert_eq!(local.current_due, "100");
    assert_eq!(local.pending_local_coverage, "100");
    f.ingest(a);
    assert_eq!(
        f.store
            .commercial_credit_note(note, Projection::Confirmed)
            .unwrap()
            .redeemable_amount,
        "30"
    );
    let r = f.record(f.reverse(vec![credit], false));
    f.ingest(r);
    assert_eq!(
        f.store
            .commercial_credit_note(note, Projection::Confirmed)
            .unwrap()
            .redeemable_amount,
        "100"
    );
    assert_eq!(
        f.store
            .commercial_bill_balance(f.bill(), Projection::Confirmed)
            .unwrap()
            .current_due,
        "170"
    );
    assert!(
        f.store
            .record_commercial_action(f.request(f.reverse(vec![money], false)), f.context.clone())
            .is_err()
    );
    let r = f.record(f.reverse(vec![money], true));
    f.ingest(r);
    assert_eq!(
        f.store
            .commercial_bill_balance(f.bill(), Projection::Confirmed)
            .unwrap()
            .current_due,
        "200"
    );
    assert_eq!(f.count("commercial_money_facts"), 2);
    assert_eq!(f.count("commercial_fact_links"), 2);
    assert_eq!(
        f.store
            .load_completed_sale_facts(f.capture.document_id, None)
            .unwrap(),
        frozen
    );
    assert!(
        f.store
            .record_commercial_action(f.request(f.reverse(vec![credit], false)), f.context.clone())
            .is_err()
    );
}

#[test]
fn local_overuse_wrong_party_duplicate_legs_and_stale_guards_never_commit() {
    let mut f = Fixture::new();
    let (note, _) = f.seed_note("100");
    let command = f.settle(note, "60");
    let mut duplicate = command.clone();
    if let CommercialCommand::SettleBill { tenders, .. } = &mut duplicate {
        let mut t = tenders[0].clone();
        if let SettlementTender::Credit { entry_id, .. } = &mut t {
            *entry_id = Uuid::new_v4();
        }
        tenders.push(t);
    }
    let before = f.count("commercial_operations");
    assert!(matches!(
        f.store
            .record_commercial_action(f.request(duplicate), f.context.clone()),
        Err(CommercialError::InsufficientCredit { .. })
    ));
    let a = f.record(command.clone());
    assert!(matches!(
        f.store
            .record_commercial_action(f.request(command), f.context.clone()),
        Err(CommercialError::StaleResource(_))
    ));
    assert_eq!(f.count("commercial_operations"), before + 1);
    f.ingest(a);
    let other = f
        .store
        .create_party(
            "Different party",
            None,
            None,
            None,
            None,
            AuditActor::default(),
        )
        .unwrap();
    f.capture.customer.party_id = Some(other);
    f.capture = f.add_bill("200");
    let bad = f.settle(note, "10");
    assert!(matches!(
        f.store
            .record_commercial_action(f.request(bad), f.context.clone()),
        Err(CommercialError::WrongPartyOrSide)
    ));
}

#[test]
fn tiny_late_write_failure_rolls_back_number_facts_receipt_and_projection() {
    let mut f = Fixture::new();
    let a = f.record(CommercialCommand::RegisterCounter {
        binding: f.counter.clone(),
    });
    f.ingest(a);
    let before = f.count("commercial_operations");
    f.raw().execute_batch("CREATE TRIGGER synthetic_fail BEFORE INSERT ON commercial_outbox BEGIN SELECT RAISE(ABORT,'synthetic late failure'); END;").unwrap();
    let command = CommercialCommand::IssueCredit {
        expected_revision: 0,
        capture: f.credit("100"),
    };
    let request = f.request(command);
    assert!(
        f.store
            .record_commercial_action(request.clone(), f.context.clone())
            .is_err()
    );
    assert_eq!(f.count("commercial_operations"), before);
    assert_eq!(f.count("commercial_promises"), 0);
    assert_eq!(f.count("commercial_number_sequences"), 0);
    assert_eq!(f.count("commercial_draft_documents"), 0);
    f.raw()
        .execute_batch("DROP TRIGGER synthetic_fail;")
        .unwrap();
    let receipt = f
        .store
        .record_commercial_action(request, f.context.clone())
        .unwrap();
    assert!(
        matches!(receipt.result,LocalResult::CreditIssued{number,..} if number=="CN/C1/26-27/00001")
    );
}

#[test]
fn two_offline_80_uses_keep_negative_recorded_balance_recognize_20_then_reverse_only_20() {
    let mut server = Fixture::new();
    let (note, _) = server.seed_note("100");
    let first_bill = server.add_bill("80");
    let second_bill = server.add_bill("80");
    server.capture = first_bill;
    let first_key = server.bill();
    let second_key = BillKey {
        kind: BillKind::Sale,
        document_id: second_bill.document_id,
    };
    let mut a = server.fork();
    let mut b = server.fork();
    let third = server.fork();
    b.capture = second_bill;
    let first = a.record(a.settle(note, "80"));
    let second = b.record(b.settle(note, "80"));
    let local_receipt = second.local_receipt.clone();
    let r1 = server.ingest(first.clone());
    let r2 = server.ingest(second.clone());
    assert_eq!(r2.replay_receipt.decisions[0].recognized_amount, "20");
    assert_eq!(r2.replay_receipt.decisions[0].disputed_amount, "60");
    for replica in [&a, &b, &third] {
        replica.import(r1.clone());
        replica.import(r2.clone());
    }
    for replica in [&server, &a, &b, &third] {
        let view = replica
            .store
            .commercial_credit_note(note, Projection::LocalEffective)
            .unwrap();
        assert_eq!(view.recorded_balance, "-60");
        assert_eq!(view.recognized_uses, "100");
        assert_eq!(view.disputed_amount, "60");
        assert_eq!(view.redeemable_amount, "0");
        assert!(!view.blocked_cases.is_empty());
        assert_eq!(
            replica
                .store
                .commercial_bill_balance(first_key.clone(), Projection::LocalEffective)
                .unwrap()
                .current_due,
            "0"
        );
        assert_eq!(
            replica
                .store
                .commercial_bill_balance(second_key.clone(), Projection::LocalEffective)
                .unwrap()
                .current_due,
            "60"
        );
    }
    assert_eq!(
        b.store
            .load_commercial_action(second.action_id)
            .unwrap()
            .unwrap()
            .local_receipt,
        local_receipt
    );
    let entry = second.issued_facts.claims[0].claim_id;
    let reversal = b.record(b.reverse(vec![entry], false));
    let rr = server.ingest(reversal);
    assert_eq!(rr.replay_receipt.decisions[0].recognized_amount, "20");
    assert_eq!(rr.replay_receipt.decisions[0].withdrawn_amount, "60");
    for replica in [&a, &b, &third] {
        replica.import(rr.clone());
    }
    for replica in [&server, &a, &b, &third] {
        let view = replica
            .store
            .commercial_credit_note(note, Projection::Confirmed)
            .unwrap();
        assert_eq!(view.recorded_balance, "20");
        assert_eq!(view.redeemable_amount, "20");
        assert!(view.blocked_cases.is_empty());
    }
    assert_eq!(server.count("commercial_claims"), 4); // funding, two uses, reversal
}

#[test]
fn confirmed_host_excludes_pending_and_rebases_losing_local_overlay() {
    let mut host = Fixture::new();
    let (note, _) = host.seed_note("100");
    let mut remote = host.fork();
    let pending = host.record(host.settle(note, "80"));
    let winner = remote.record(remote.settle(note, "80"));
    let r = host.ingest(winner);
    assert_eq!(r.replay_receipt.decisions[0].recognized_amount, "80");
    assert_eq!(
        host.store
            .commercial_credit_note(note, Projection::Confirmed)
            .unwrap()
            .recorded_balance,
        "20"
    );
    let effective = host
        .store
        .commercial_credit_note(note, Projection::LocalEffective)
        .unwrap();
    assert_eq!(effective.recorded_balance, "-60");
    assert_eq!(effective.pending_local_uses, "20");
    assert_eq!(effective.redeemable_amount, "0");
    let r = host.ingest(pending);
    assert_eq!(r.replay_receipt.decisions[0].recognized_amount, "20");
}

#[test]
fn safe_concurrent_30_and_40_fit_despite_changed_resource_witness() {
    let mut host = Fixture::new();
    let (note, _) = host.seed_note("100");
    let mut a = host.fork();
    let mut b = host.fork();
    let a = a.record(a.settle(note, "30"));
    let b = b.record(b.settle(note, "40"));
    host.ingest(a);
    let record = host.ingest(b);
    assert!(record.replay_receipt.opened_cases.is_empty());
    assert_eq!(
        host.store
            .commercial_credit_note(note, Projection::Confirmed)
            .unwrap()
            .redeemable_amount,
        "30"
    );
}

#[test]
fn colliding_document_number_and_missing_party_promises_survive_as_blocked_raw_evidence() {
    let mut host = Fixture::new();
    let (_, seed) = host.seed_note("100");
    let mut a = host.fork();
    let mut b = host.fork();
    let capture = a.credit("25");
    let first = a.record(CommercialCommand::IssueCredit {
        expected_revision: 0,
        capture: capture.clone(),
    });
    let second = b.record(CommercialCommand::IssueCredit {
        expected_revision: 0,
        capture,
    });
    assert_eq!(
        first.issued_facts.documents[0].number,
        second.issued_facts.documents[0].number
    );
    host.ingest(first);
    let r = host.ingest(second.clone());
    assert!(!r.replay_receipt.opened_cases.is_empty());
    assert_eq!(r.replay_receipt.decisions[0].recognized_amount, "0");
    assert_eq!(host.count("commercial_promises"), 3);
    assert_eq!(
        host.store
            .commercial_credit_note(
                second.issued_facts.documents[0].note_id,
                Projection::Confirmed
            )
            .unwrap()
            .redeemable_amount,
        "0"
    );
    // Remote no-draft issuance is self-contained, including actual origin revision.
    assert_eq!(host.count("commercial_draft_documents"), 1);
    let f = Fixture::new();
    let mut c = f.raw();
    let tx = c.transaction().unwrap();
    let unknown = seed[1].action.clone(); // valid evidence, but party/counter parents absent in this database
    let record = ingest_commercial_action_in_tx(
        &tx,
        unknown.clone(),
        ReplayContext {
            authority_id: unknown.authority_id,
            authenticated_sender: None,
            received_at_ms: 1,
        },
    )
    .unwrap();
    assert_eq!(record.replay_receipt.decisions[0].recognized_amount, "0");
    assert!(!record.replay_receipt.opened_cases.is_empty());
    tx.commit().unwrap();
    assert_eq!(f.count("commercial_promises"), 1);
    assert_eq!(f.count("commercial_money_facts"), 0);
}

#[test]
fn same_id_changed_action_sidecar_or_sender_never_rewrites_origin() {
    let mut f = Fixture::new();
    let (_, records) = f.seed_note("100");
    let action = records[1].action.clone();
    let replay = f.ingest(action.clone());
    assert_eq!(replay, records[1]);
    let mut changed = action.clone();
    changed.recorded_context.attribution.device_display_name = Some("Different sender".into());
    changed.local_receipt.attribution = changed.recorded_context.attribution.clone();
    let mut c = f.raw();
    let tx = c.transaction().unwrap();
    assert!(matches!(
        ingest_commercial_action_in_tx(
            &tx,
            changed,
            ReplayContext {
                authority_id: f.context.authority_id,
                authenticated_sender: None,
                received_at_ms: 7
            }
        ),
        Err(CommercialError::CommandReused(_))
    ));
    drop(tx);
    let mut bad = records[1].clone();
    bad.replay_receipt.replay_context.authenticated_sender = Some(Uuid::new_v4());
    bad.decision_hash =
        content_hash(commercial::DECISION_HASH_DOMAIN, &bad.replay_receipt).unwrap();
    let tx = c.transaction().unwrap();
    assert!(matches!(
        import_confirmed_action_in_tx(&tx, bad),
        Err(CommercialError::CommandReused(_))
    ));
    assert_eq!(
        f.store
            .load_commercial_action(action.action_id)
            .unwrap()
            .unwrap(),
        action
    );
}

#[test]
fn newer_incomplete_draft_does_not_contaminate_completed_due_and_legacy_recompletion_is_guarded() {
    let mut f = Fixture::new();
    let (note, _) = f.seed_note("100");
    let before = f
        .store
        .commercial_bill_balance(f.bill(), Projection::LocalEffective)
        .unwrap();
    f.capture.lines[0].selling_price = "".into();
    f.store
        .save_sale_capture(SaveSaleCapture {
            command_id: Uuid::new_v4(),
            expected_revision: 1,
            capture: f.capture.clone(),
            attribution: attribution(),
        })
        .unwrap();
    let current = f
        .store
        .commercial_bill_balance(f.bill(), Projection::LocalEffective)
        .unwrap();
    assert_eq!(current.basis.total, "200");
    assert_eq!(current.basis.revision_hash, before.basis.revision_hash);
    assert_eq!(current.guard.current_revision, 2);
    let a = f.record(f.settle(note, "50"));
    f.ingest(a);
    f.capture.lines[0].selling_price = "100".into();
    assert!(matches!(
        f.store.complete_sale_bill(CompleteSaleBill {
            command_id: Uuid::new_v4(),
            document_id: f.capture.document_id,
            expected_revision: 2,
            expected_completed_revision: 1,
            capture: f.capture.clone(),
            attribution: attribution(),
            payments: vec![],
            allow_duplicate_sale_number: false
        }),
        Err(StorageError::CommercialGuardRequired)
    ));
    assert_eq!(
        f.store
            .commercial_bill_balance(f.bill(), Projection::Confirmed)
            .unwrap()
            .current_due,
        "150"
    );
}

#[test]
fn target_revision_conflict_keeps_actual_money_unallocated_and_holds_credit_without_repricing() {
    let mut host = Fixture::new();
    let (note, _) = host.seed_note("100");
    let mut offline = host.fork();
    let money = Uuid::new_v4();
    let credit = Uuid::new_v4();
    let action = offline.record(CommercialCommand::SettleBill {
        bill: offline.bill(),
        guard: offline
            .store
            .commercial_bill_balance(offline.bill(), Projection::LocalEffective)
            .unwrap()
            .guard,
        tenders: vec![
            SettlementTender::Money {
                entry_id: money,
                method: TenderMethod::Cash,
                amount: "30".into(),
                reference: "Synthetic transfer occurred".into(),
            },
            SettlementTender::Credit {
                entry_id: credit,
                note_id: note,
                amount: "80".into(),
                guard: offline
                    .store
                    .commercial_credit_note(note, Projection::LocalEffective)
                    .unwrap()
                    .guard,
            },
        ],
    });
    host.capture.lines[0].selling_price = "250".into();
    host.store
        .complete_sale_bill(CompleteSaleBill {
            command_id: Uuid::new_v4(),
            document_id: host.capture.document_id,
            expected_revision: 1,
            expected_completed_revision: 1,
            capture: host.capture.clone(),
            attribution: attribution(),
            payments: vec![],
            allow_duplicate_sale_number: false,
        })
        .unwrap();
    let record = host.ingest(action.clone());
    assert!(
        record
            .replay_receipt
            .decisions
            .iter()
            .all(|d| d.recognized_amount == "0")
    );
    assert_eq!(record.replay_receipt.decisions[1].held_backed_amount, "80");
    assert_eq!(host.count("commercial_money_facts"), 1);
    let bill = host
        .store
        .commercial_bill_balance(host.bill(), Projection::Confirmed)
        .unwrap();
    assert_eq!(bill.current_due, "250");
    assert_eq!(bill.disputed_amount, "110");
    assert_eq!(bill.later_money_paid, "0");
    let note = host
        .store
        .commercial_credit_note(note, Projection::Confirmed)
        .unwrap();
    assert_eq!(note.held_amount, "80");
    assert_eq!(note.redeemable_amount, "0");
    assert_eq!(note.recorded_balance, "20");
    assert_eq!(host.ingest(action), record);
    assert_eq!(host.count("commercial_money_facts"), 1);
}

#[test]
fn concurrent_write_lock_prevents_double_commit_and_identical_retry_gets_original_receipt() {
    let mut f = Fixture::new();
    let (note, _) = f.seed_note("100");
    let request = f.request(f.settle(note, "80"));
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut threads = vec![];
    for _ in 0..2 {
        let path = f.path.clone();
        let request = request.clone();
        let context = f.context.clone();
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            let mut store = LocalStore::open(path).unwrap();
            barrier.wait();
            store.record_commercial_action(request, context).unwrap()
        }));
    }
    let first = threads.remove(0).join().unwrap();
    let second = threads.remove(0).join().unwrap();
    assert_eq!(first, second);
    assert_eq!(f.count("commercial_claims"), 2);
    assert_eq!(
        f.store
            .commercial_credit_note(note, Projection::LocalEffective)
            .unwrap()
            .recorded_balance,
        "20"
    );
}

#[test]
fn distinct_local_commands_racing_on_one_note_cannot_both_spend_the_old_balance() {
    let mut f = Fixture::new();
    let (note, _) = f.seed_note("100");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut threads = vec![];
    for _ in 0..2 {
        let path = f.path.clone();
        let request = f.request(f.settle(note, "80"));
        let context = f.context.clone();
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            let mut store = LocalStore::open(path).unwrap();
            barrier.wait();
            store.record_commercial_action(request, context)
        }));
    }
    let successes = threads
        .into_iter()
        .map(|t| t.join().unwrap().is_ok())
        .filter(|b| *b)
        .count();
    assert_eq!(successes, 1);
    assert_eq!(
        f.store
            .commercial_credit_note(note, Projection::LocalEffective)
            .unwrap()
            .recorded_balance,
        "20"
    );
}

#[test]
fn authoritative_late_publication_failure_rolls_back_raw_money_decisions_and_ingest_ordinal() {
    let mut host = Fixture::new();
    let (note, _) = host.seed_note("100");
    let mut remote = host.fork();
    let action = remote.record(remote.settle(note, "80"));
    let before = host.count("commercial_operations");
    let ordinal: i64 = host
        .raw()
        .query_row(
            "SELECT next_value FROM commercial_sequences WHERE name='authoritative_ingest'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    host.raw().execute_batch("CREATE TRIGGER synthetic_publish_fail BEFORE INSERT ON commercial_publish_outbox BEGIN SELECT RAISE(ABORT,'synthetic publish failure'); END;").unwrap();
    let mut c = host.raw();
    let tx = c.transaction().unwrap();
    assert!(
        ingest_commercial_action_in_tx(
            &tx,
            action.clone(),
            ReplayContext {
                authority_id: host.context.authority_id,
                authenticated_sender: None,
                received_at_ms: 1
            }
        )
        .is_err()
    );
    drop(tx);
    assert_eq!(host.count("commercial_operations"), before);
    assert_eq!(host.count("commercial_claims"), 1);
    assert_eq!(
        host.raw()
            .query_row(
                "SELECT next_value FROM commercial_sequences WHERE name='authoritative_ingest'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        ordinal
    );
    host.raw()
        .execute_batch("DROP TRIGGER synthetic_publish_fail;")
        .unwrap();
    assert_eq!(host.ingest(action).replay_receipt.ingest_ordinal, ordinal);
}

#[test]
fn registered_actor_is_only_recorded_metadata_and_replay_sender_is_a_separate_sidecar() {
    let mut f = Fixture::new();
    let user = Uuid::new_v4();
    let device = Uuid::new_v4();
    f.store
        .register_purchase_actor(user, "synthetic-operator", "Synthetic operator")
        .unwrap();
    f.store
        .register_purchase_device(device, "Synthetic origin device")
        .unwrap();
    let mut request = f.request(CommercialCommand::RegisterCounter {
        binding: f.counter.clone(),
    });
    request.context.attribution = PurchaseAttribution {
        user_id: Some(user),
        device_id: Some(device),
        client_ip: None,
    };
    let receipt = f
        .store
        .record_commercial_action(request, f.context.clone())
        .unwrap();
    let action = f
        .store
        .load_commercial_action(receipt.command_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        action.recorded_context.authentication_evidence,
        "recorded_only"
    );
    assert_eq!(
        receipt.attribution.user_display_name.as_deref(),
        Some("Synthetic operator")
    );
    assert_eq!(receipt.attribution.client_ip, None);
    let record = f.ingest(action.clone());
    assert_ne!(
        record.replay_receipt.replay_context.authenticated_sender,
        Some(user)
    );
    assert_eq!(record.action, action);
}

#[test]
fn remote_counter_installation_binding_is_not_permission_to_issue_locally() {
    let mut f = Fixture::new();
    let (note, _) = f.seed_note("100");
    let mut different = f.context.clone();
    different.issuer_instance_id = Uuid::new_v4();
    let req = f.request(CommercialCommand::IssueCredit {
        expected_revision: 0,
        capture: f.credit("10"),
    });
    assert!(
        f.store
            .record_commercial_action(req, different.clone())
            .is_err()
    );
    // Any independently provisioned counter may redeem cached credit. Its
    // installation is not ownership of that note or an online permission gate.
    let req = f.request(f.settle(note, "10"));
    assert!(f.store.record_commercial_action(req, different).is_ok());
}

#[test]
fn malformed_facts_never_mint_extra_money_and_bad_receipt_import_is_atomic() {
    let mut host = Fixture::new();
    let (note, _) = host.seed_note("100");
    let mut remote = host.fork();
    let mut action = remote.record(remote.settle(note, "40"));
    action.issued_facts.money.push(MoneyFact {
        fact_id: Uuid::new_v4(),
        entry_id: Uuid::new_v4(),
        direction: MoneyDirection::In,
        amount: "999".into(),
        method: TenderMethod::Cash,
        reference: "Invented extra fact".into(),
        party_id: None,
        compensates_fact_id: None,
    });
    let mut c = host.raw();
    let tx = c.transaction().unwrap();
    assert!(
        ingest_commercial_action_in_tx(
            &tx,
            action,
            ReplayContext {
                authority_id: host.context.authority_id,
                authenticated_sender: None,
                received_at_ms: 1
            }
        )
        .is_err()
    );
    drop(tx);
    assert_eq!(host.count("commercial_money_facts"), 0);
    let action = remote.record(remote.settle(note, "10"));
    let record = host.ingest(action);
    let peer = remote.fork();
    let mut bad = record.clone();
    bad.replay_receipt.decisions[0].recognized_amount = "1000".into();
    bad.decision_hash =
        content_hash(commercial::DECISION_HASH_DOMAIN, &bad.replay_receipt).unwrap();
    let before = peer.count("commercial_replay_receipts");
    let mut c = peer.raw();
    let tx = c.transaction().unwrap();
    assert!(import_confirmed_action_in_tx(&tx, bad).is_err());
    drop(tx);
    assert_eq!(peer.count("commercial_replay_receipts"), before);
}

#[test]
fn commercial_and_legacy_commands_cannot_reuse_each_others_transport_identity() {
    let mut f = Fixture::new();
    let legacy_ids = [
        "sale_commands",
        "sale_completion_commands",
        "purchase_item_commands",
    ]
    .map(|table| {
        let raw: String = f
            .raw()
            .query_row(
                &format!("SELECT command_id FROM {table} LIMIT 1"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        Uuid::parse_str(&raw).unwrap()
    });
    for id in legacy_ids {
        let mut request = f.request(CommercialCommand::RegisterCounter {
            binding: f.counter.clone(),
        });
        request.context.command_id = id;
        assert!(
            matches!(f.store.record_commercial_action(request, f.context.clone()), Err(CommercialError::CommandReused(actual)) if actual == id)
        );
    }
    assert_eq!(f.count("commercial_operations"), 0);
    let action = f.record(CommercialCommand::RegisterCounter {
        binding: f.counter.clone(),
    });
    let id = action.action_id;
    assert!(
        matches!(f.store.save_sale_capture(SaveSaleCapture { command_id: id, expected_revision: 1, capture: f.capture.clone(), attribution: attribution() }), Err(StorageError::CommandReused { command_id }) if command_id == id)
    );
    assert!(
        matches!(f.store.complete_sale_bill(CompleteSaleBill { command_id: id, document_id: f.capture.document_id, expected_revision: 1, expected_completed_revision: 1, capture: f.capture.clone(), attribution: attribution(), payments: vec![], allow_duplicate_sale_number: false }), Err(StorageError::CommandReused { command_id }) if command_id == id)
    );
    let device = Uuid::new_v4();
    f.store
        .register_purchase_device(device, "Synthetic ID guard")
        .unwrap();
    assert!(
        matches!(f.store.create_purchase_item_on_add(CreatePurchaseItemOnAdd { command_id: id, device_id: device, name: "Synthetic never inserted".into(), group_name: None, barcode: None, hsn_code: None }), Err(StorageError::CommandReused { command_id }) if command_id == id)
    );
    assert_eq!(f.count("sale_document_revisions"), 1);
    assert_eq!(f.count("items"), 1);
    assert_eq!(f.count("commercial_operations"), 1);

    // A remote envelope sharing an existing legacy operation ID also fails
    // before a receipt or raw action is inserted.
    let mut colliding = action;
    colliding.action_id = legacy_ids[0];
    colliding.request.context.command_id = legacy_ids[0];
    colliding.local_receipt.command_id = legacy_ids[0];
    colliding.raw_request_canonical = canonical(&colliding.request).unwrap();
    // Use the actual database with the colliding legacy ID, not an unrelated peer.
    let mut c = f.raw();
    let tx = c.transaction().unwrap();
    assert!(
        matches!(ingest_commercial_action_in_tx(&tx, colliding.clone(), ReplayContext { authority_id: colliding.authority_id, authenticated_sender: None, received_at_ms: 1 }), Err(CommercialError::CommandReused(actual)) if actual == legacy_ids[0])
    );
    drop(tx);
    assert_eq!(f.count("commercial_replay_receipts"), 0);
}
