//! Frozen invoice Phase A only. Every database is new and synthetic; no shop
//! data, compiler, renderer, viewer, GUI or printer is opened by these tests.

mod invoice_support;

use invoice_support::{Fixture, payment, snapshot};
use jainam_inventory::invoice::{CompletedSaleFacts, adapter};
use jainam_inventory::sale_document::{IdentityResolution, SaleCalculationSnapshot};
use jainam_inventory::storage::{AuditActor, InvoiceReader};
use rusqlite::params;
use rust_decimal::Decimal;
use uuid::Uuid;

fn summary_sum(dto: &adapter::Invoice) -> Decimal {
    dto.summary_rows
        .iter()
        .map(|row| Decimal::from_str_exact(&row.amount.replace('−', "-")).unwrap())
        .sum()
}

#[test]
fn actual_completion_maps_frozen_net_rate_not_entered_price() {
    let mut f = Fixture::new();
    let receipt = f.complete();
    let facts = f.facts(None).unwrap();
    assert_eq!(facts.document_id, receipt.document_id);
    assert_eq!(facts.revision, receipt.completed_revision);
    assert_eq!(facts.capture.sale_number, "JBH/26-27/00001");
    assert_eq!(facts.capture.sale_number, receipt.sale_number);
    assert_eq!(facts.capture.lines[0].selling_price, "100");
    assert_eq!(facts.calculation, receipt.snapshot);
    let before = facts.clone();
    let dto = adapter::prepare(&facts).unwrap();
    assert_eq!(facts, before);
    assert_eq!(dto.items[0].rate, "90.00");
    assert_eq!(dto.items[0].amount, "180.00");
    assert_eq!(dto.items[0].mrp, "120.00");
    assert_eq!(dto.quantity_total, "5");
    assert_eq!(
        (dto.total.as_str(), dto.paid.as_str(), dto.balance.as_str()),
        ("355.00", "150.00", "205.00")
    );
    assert_eq!(dto.payments[0].method, "UPI");
    assert_eq!(dto.payments[0].reference, "SYNTHETIC-ONLY");
    assert_eq!(dto.date, "12/12/2026");
    assert_eq!(dto.customer.phone, "9000000000");
    assert_eq!(summary_sum(&dto), adapter::decimal("355").unwrap());
    assert!(dto.sample && dto.time.is_empty() && dto.tax_summary.is_empty());
    assert!(dto.items.iter().all(|item| item.hsn.is_empty()));
    assert_eq!(dto.copy_label, "SAMPLE — NOT FOR ISSUE");
    assert!(dto.note.contains("Shop settings are unconfirmed"));
    assert!(dto.note.contains("before later adjustments"));
}

#[test]
fn draft_only_cannot_be_read_even_when_priced() {
    for incomplete in [false, true] {
        let mut f = Fixture::new();
        if incomplete {
            f.capture.lines[0].selling_price.clear();
        }
        let saved = f.save(0);
        assert_eq!(saved.issues.is_empty(), !incomplete);
        let before = snapshot(&f.database);
        for revision in [None, Some(1), Some(2)] {
            assert!(
                f.facts(revision)
                    .unwrap_err()
                    .to_string()
                    .contains("completed sale")
            );
        }
        assert_eq!(before, snapshot(&f.database));
    }
}

#[test]
fn newer_changed_incomplete_or_corrupt_draft_never_blocks_completed_read() {
    for draft_kind in ["changed", "incomplete", "corrupt"] {
        let mut f = Fixture::new();
        let completed = f.complete();
        let original = f.facts(None).unwrap();
        f.capture.customer.name = "NEWER DRAFT NOT FOR INVOICE".into();
        f.capture.sale_number = "DRAFT-NUMBER".into();
        f.capture.bill_date.clear();
        f.capture.lines[0].selling_price = if draft_kind == "incomplete" {
            String::new()
        } else {
            "500".into()
        };
        f.save(completed.revision);
        if draft_kind == "corrupt" {
            f.raw()
                .execute(
                    "UPDATE sale_document_revisions SET capture_json='not-json',
                    snapshot_json='not-json', issues_json='not-json'
                 WHERE document_id=?1 AND revision=2",
                    [f.capture.document_id.to_string()],
                )
                .unwrap();
        }
        let before = snapshot(&f.database);
        let facts = f.facts(None).unwrap();
        assert_eq!(facts, original, "draft {draft_kind} leaked");
        assert_eq!(f.facts(Some(1)).unwrap(), original);
        assert!(f.facts(Some(2)).is_err());
        let dto = adapter::prepare(&facts).unwrap();
        assert_eq!(dto.customer.name, "Synthetic Customer");
        assert_eq!(dto.number, completed.sale_number);
        assert_eq!(dto.total, "355.00");
        assert_eq!(before, snapshot(&f.database));
    }
}

#[test]
fn historical_completions_keep_capture_snapshot_and_old_payments() {
    let mut f = Fixture::new();
    let old = f.complete();
    let original = f.facts(Some(1)).unwrap();
    f.capture.sale_number = old.sale_number;
    f.capture.lines[0].quantity = "3".into();
    f.capture.customer.name = "Second completed customer text".into();
    let latest = f.store.complete_sale_bill(f.request(1, 1, "200")).unwrap();
    // Active payment records no longer represent revision 1.
    let raw = f.raw();
    let active: String = raw
        .query_row(
            "SELECT amount FROM sale_payments WHERE status='active'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(active, "200");
    assert_eq!(f.facts(Some(1)).unwrap(), original);
    assert_eq!(f.facts(None).unwrap().revision, latest.completed_revision);
    let before = snapshot(&f.database);
    let old = adapter::prepare(&f.facts(Some(1)).unwrap()).unwrap();
    let new = adapter::prepare(&f.facts(Some(2)).unwrap()).unwrap();
    assert_eq!(
        (old.total.as_str(), old.paid.as_str(), old.balance.as_str()),
        ("355.00", "150.00", "205.00")
    );
    assert_eq!(
        (new.total.as_str(), new.paid.as_str(), new.balance.as_str()),
        ("445.00", "200.00", "245.00")
    );
    assert_eq!(old.customer.name, "Synthetic Customer");
    assert_eq!(new.customer.name, "Second completed customer text");
    assert_ne!(old.payments, new.payments);
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn changed_live_party_catalog_defaults_and_current_payments_are_never_sources() {
    let mut f = Fixture::new();
    let party = f
        .store
        .create_party(
            "Live master before invoice",
            Some("Master address"),
            Some("9111111111"),
            None,
            None,
            AuditActor::default(),
        )
        .unwrap();
    f.capture.customer.party_id = Some(party);
    f.complete();
    let original = f.facts(None).unwrap();
    let raw = f.raw();
    raw.execute(
        "UPDATE parties SET name='Changed master',address='Changed address',
          phone='9222222222',gstin='Changed master GSTIN' WHERE id=?1",
        [party.to_string()],
    )
    .unwrap();
    raw.execute(
        "UPDATE items SET name='Changed catalog item',default_selling_price='999',
           default_mrp='1200',hsn_code='9999' WHERE id=?1",
        [f.capture.lines[0].item_id.unwrap().to_string()],
    )
    .unwrap();
    raw.execute(
        "UPDATE sale_payments SET amount='1',method='Changed method',reference='Changed ref'",
        [],
    )
    .unwrap();
    let before = snapshot(&f.database);
    assert_eq!(f.facts(None).unwrap(), original);
    let dto = adapter::prepare(&f.facts(None).unwrap()).unwrap();
    assert_eq!(dto.customer.name, "Synthetic Customer");
    assert_eq!(dto.customer.phone, "9000000000");
    assert_eq!(
        dto.customer.address,
        ["Synthetic address", "Synthetic town"]
    );
    assert!(dto.customer.gstin.is_empty());
    assert_eq!(dto.items[0].description, "Sample notebook");
    assert_eq!(dto.items[0].rate, "90.00");
    assert_eq!(dto.items[0].mrp, "120.00");
    assert!(dto.items[0].hsn.is_empty());
    assert_eq!(dto.payments[0].method, "UPI");
    assert_eq!(dto.payments[0].amount, "150.00");
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn repeated_reads_preparation_and_replayed_completion_make_no_changes() {
    let mut f = Fixture::new();
    let request = f.request(0, 0, "150");
    let first = f.store.complete_sale_bill(request.clone()).unwrap();
    let before = snapshot(&f.database);
    for _ in 0..3 {
        adapter::prepare(&f.facts(None).unwrap()).unwrap();
        adapter::prepare(&f.facts(Some(1)).unwrap()).unwrap();
        assert!(f.facts(Some(2)).is_err());
        assert!(
            f.store
                .load_completed_sale_facts(Uuid::new_v4(), None)
                .is_err()
        );
    }
    assert_eq!(before, snapshot(&f.database));
    // Completion replay is independently idempotent; invoice code does not
    // invoke it. Its real stock/payment facts still occur exactly once.
    assert_eq!(f.store.complete_sale_bill(request).unwrap(), first);
    assert_eq!(before, snapshot(&f.database));
    assert_eq!(
        f.store
            .item_stock_quantity(f.capture.lines[0].item_id.unwrap())
            .unwrap(),
        "-2"
    );
    assert_eq!(
        f.store
            .item_stock_quantity(f.capture.lines[1].item_id.unwrap())
            .unwrap(),
        "-3"
    );
}

#[test]
fn unpaid_and_free_zero_total_sales_are_supported_without_invented_payments() {
    for free in [false, true] {
        let mut f = Fixture::new();
        if free {
            for line in &mut f.capture.lines {
                line.selling_price = "0".into();
                line.item_discount_value = "0".into();
            }
            f.capture.adjustment.discount_value = "0".into();
            f.capture.adjustment.freight = "0".into();
        }
        f.store.complete_sale_bill(f.request(0, 0, "0")).unwrap();
        let dto = adapter::prepare(&f.facts(None).unwrap()).unwrap();
        assert!(dto.payments.is_empty());
        assert_eq!(dto.paid, "0.00");
        assert_eq!(dto.total, if free { "0.00" } else { "355.00" });
        assert_eq!(dto.balance, dto.total);
        if free {
            assert_eq!(dto.amount_in_words, "Zero Rupees Only");
        }
    }
}

#[test]
fn split_payments_preserve_frozen_method_amount_and_reference_order() {
    let mut f = Fixture::new();
    let mut request = f.request(0, 0, "0");
    request.payments = vec![
        payment(" Cash ", "100"),
        payment("card", "200"),
        payment("bank", "55"),
    ];
    request.payments[1].reference = "SYNTHETIC-CARD".into();
    f.store.complete_sale_bill(request).unwrap();
    let dto = adapter::prepare(&f.facts(None).unwrap()).unwrap();
    assert_eq!(
        dto.payments
            .iter()
            .map(|p| p.method.as_str())
            .collect::<Vec<_>>(),
        ["Cash", "Card", "Bank"]
    );
    assert_eq!(
        dto.payments
            .iter()
            .map(|p| p.amount.as_str())
            .collect::<Vec<_>>(),
        ["100.00", "200.00", "55.00"]
    );
    assert_eq!(dto.payments[1].reference, "SYNTHETIC-CARD");
    assert_eq!(dto.paid, "355.00");
    assert_eq!(dto.balance, "0.00");
}

#[test]
fn fractional_quantity_keeps_exact_frozen_amount_independent_of_printed_rate() {
    let mut f = Fixture::new();
    f.capture.lines.truncate(1);
    f.capture.lines[0].quantity = "2.5".into();
    f.capture.lines[0].selling_price = "1.005".into();
    f.capture.lines[0].item_discount_value = "0".into();
    f.capture.adjustment.discount_value = "0".into();
    f.capture.adjustment.freight = "0".into();
    f.store.complete_sale_bill(f.request(0, 0, "0")).unwrap();
    let facts = f.facts(None).unwrap();
    assert_eq!(facts.calculation.lines[0].total, "2.5125");
    let dto = adapter::prepare(&facts).unwrap();
    assert_eq!(dto.items[0].quantity, "2.5");
    assert_eq!(dto.quantity_total, "2.5");
    assert_eq!(dto.items[0].rate, "1.01");
    assert_eq!(dto.items[0].amount, "2.51");
    assert!(dto.items[0].note.contains("1.005"));
    assert!(dto.items[0].note.contains("2.5125"));
    assert_eq!(summary_sum(&dto), adapter::decimal("2.51").unwrap());
}

#[test]
fn subpaise_display_reconciliation_does_not_change_stored_precision_adjustment() {
    let mut f = Fixture::new();
    f.capture.lines.truncate(1);
    f.capture.lines[0].selling_price = "0.045".into();
    f.capture.lines[0].quantity = "3".into();
    f.capture.lines[0].item_discount_value = "0".into();
    f.capture.adjustment.discount_value = "0".into();
    f.capture.adjustment.freight = "0".into();
    f.store.complete_sale_bill(f.request(0, 0, "0")).unwrap();
    let facts = f.facts(None).unwrap();
    assert_eq!(facts.calculation.bill.precision_adjustment, "0.005");
    let before = snapshot(&f.database);
    let dto = adapter::prepare(&facts).unwrap();
    assert_eq!(dto.total, "0.14");
    assert!(dto.items[0].note.contains("0.045"));
    assert_eq!(summary_sum(&dto), adapter::decimal("0.14").unwrap());
    assert!(
        dto.summary_rows
            .iter()
            .any(|row| row.label == "Precision adjustment" && row.amount == "0.01")
    );
    assert!(
        dto.summary_rows
            .iter()
            .any(|row| row.label == "Display rounding reconciliation" && row.amount == "−0.01")
    );
    assert_eq!(
        f.facts(None).unwrap().calculation.bill.precision_adjustment,
        "0.005"
    );
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn multiple_rounded_lines_and_signed_adjustments_add_to_frozen_payable() {
    let mut f = Fixture::new();
    for line in &mut f.capture.lines {
        line.selling_price = "0.045".into();
        line.quantity = "3".into();
        line.item_discount_value = "0".into();
    }
    f.capture.adjustment.discount_value = "0.005".into();
    f.capture.adjustment.freight = "-0.005".into();
    f.capture.adjustment.roundoff = "0".into();
    f.store.complete_sale_bill(f.request(0, 0, "0")).unwrap();
    let facts = f.facts(None).unwrap();
    assert_eq!(facts.calculation.bill.items_total, "0.27");
    assert_eq!(facts.calculation.bill.payable, "0.26");
    let dto = adapter::prepare(&facts).unwrap();
    assert_eq!(summary_sum(&dto), adapter::decimal("0.26").unwrap());
    assert!(
        dto.summary_rows
            .iter()
            .any(|row| row.label == "Bill discount" && row.amount == "−0.01")
    );
    assert!(
        dto.summary_rows
            .iter()
            .any(|row| row.label == "Freight" && row.amount == "−0.01")
    );
}

#[test]
fn blank_auto_roundoff_and_manual_zero_remain_distinct_frozen_facts() {
    for (raw, total, label) in [
        ("", "10.00", "Round-off"),
        ("0", "10.14", "Precision adjustment"),
    ] {
        let mut f = Fixture::new();
        f.capture.lines.truncate(1);
        f.capture.lines[0].selling_price = "10.135".into();
        f.capture.lines[0].quantity = "1".into();
        f.capture.lines[0].item_discount_value = "0".into();
        f.capture.adjustment.discount_value = "0".into();
        f.capture.adjustment.freight = "0".into();
        f.capture.adjustment.roundoff = raw.into();
        f.store.complete_sale_bill(f.request(0, 0, "0")).unwrap();
        let facts = f.facts(None).unwrap();
        assert_eq!(facts.capture.adjustment.roundoff, raw);
        let dto = adapter::prepare(&facts).unwrap();
        assert_eq!(dto.total, total);
        assert!(dto.summary_rows.iter().any(|row| row.label == label));
        assert_eq!(summary_sum(&dto), Decimal::from_str_exact(total).unwrap());
    }
}

#[test]
fn calculations_are_joined_by_line_id_and_output_follows_sequence_not_vector_order() {
    let mut f = Fixture::new();
    f.complete();
    let mut facts = f.facts(None).unwrap();
    facts.calculation.lines.reverse();
    facts.completion.snapshot = facts.calculation.clone();
    facts.capture.lines.reverse();
    let dto = adapter::prepare(&facts).unwrap();
    assert_eq!(dto.items[0].description, "Sample notebook");
    assert_eq!(dto.items[0].rate, "90.00");
    assert_eq!(dto.items[0].amount, "180.00");
    assert_eq!(dto.items[1].amount, "195.00");
}

#[test]
fn duplicate_catalog_item_on_distinct_lines_does_not_conflate_prices() {
    let mut f = Fixture::new();
    f.capture.lines[1].item_id = f.capture.lines[0].item_id;
    f.complete();
    let dto = adapter::prepare(&f.facts(None).unwrap()).unwrap();
    assert_eq!(dto.items.len(), 2);
    assert_eq!(dto.items[0].rate, "90.00");
    assert_eq!(dto.items[1].rate, "65.00");
    assert_eq!(dto.items[0].amount, "180.00");
    assert_eq!(dto.items[1].amount, "195.00");
}

#[test]
fn invalid_identity_snapshot_tax_and_payment_facts_are_rejected() {
    let mut f = Fixture::new();
    f.complete();
    let facts = f.facts(None).unwrap();
    type Mutation = (&'static str, fn(&mut CompletedSaleFacts));
    let mutations: &[Mutation] = &[
        ("nil requested document", |v| v.document_id = Uuid::nil()),
        ("different document", |v| v.document_id = Uuid::new_v4()),
        ("different captured document", |v| {
            v.capture.document_id = Uuid::new_v4()
        }),
        ("zero revision", |v| v.revision = 0),
        ("different completed revision", |v| {
            v.completion.completed_revision += 1
        }),
        ("missing completion timestamp", |v| {
            v.completion.completed_at_ms = 0
        }),
        ("nil party", |v| {
            v.capture.customer.party_id = Some(Uuid::nil())
        }),
        ("missing number", |v| v.capture.sale_number.clear()),
        ("unknown policy", |v| {
            v.calculation.policy_version = 9;
            v.completion.snapshot = v.calculation.clone();
        }),
        ("snapshot mismatch", |v| {
            v.completion.snapshot.bill.payable = "1".into()
        }),
        ("nil captured line", |v| {
            v.capture.lines[0].line_id = Uuid::nil()
        }),
        ("duplicate captured line", |v| {
            v.capture.lines[1].line_id = v.capture.lines[0].line_id
        }),
        ("duplicate sequence", |v| {
            v.capture.lines[1].seq = v.capture.lines[0].seq
        }),
        ("zero sequence", |v| v.capture.lines[0].seq = 0),
        ("nil item", |v| {
            v.capture.lines[0].item_id = Some(Uuid::nil())
        }),
        ("unlinked line", |v| {
            v.capture.lines[0].item_id = None;
            v.capture.lines[0].identity_resolution = IdentityResolution::Unresolved;
        }),
        ("inconsistent item identity", |v| {
            v.capture.lines[0].identity_resolution = IdentityResolution::Unresolved
        }),
        ("missing calculated line", |v| {
            v.calculation.lines.pop();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("different calculated ID", |v| {
            v.calculation.lines[0].line_id = Uuid::new_v4();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("duplicate calculated ID", |v| {
            v.calculation.lines[1].line_id = v.calculation.lines[0].line_id;
            v.completion.snapshot = v.calculation.clone();
        }),
        ("negative quantity", |v| {
            v.calculation.lines[0].quantity = "-1".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("zero quantity", |v| {
            v.calculation.lines[0].quantity = "0".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("noncanonical rate", |v| {
            v.calculation.lines[0].unit_after_discount = "90.00".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("negative rate", |v| {
            v.calculation.lines[0].unit_after_discount = "-1".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("line tax", |v| {
            v.calculation.lines[0].gst_total = "1".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("unit tax", |v| {
            v.calculation.lines[0].unit_gst = "1".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("tax-inclusive rate mismatch", |v| {
            v.calculation.lines[0].unit_including_gst = "91".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("taxable amount mismatch", |v| {
            v.calculation.lines[0].taxable_total = "181".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("line sum mismatch", |v| {
            v.calculation.bill.items_total = "376".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("bill tax", |v| {
            v.calculation.bill.item_gst = "1".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("over discount", |v| {
            v.calculation.bill.bill_discount = "376".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("payable mismatch", |v| {
            v.calculation.bill.freight = "6".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("noncanonical adjustment", |v| {
            v.calculation.bill.roundoff = "0.00".into();
            v.completion.snapshot = v.calculation.clone();
        }),
        ("completion total", |v| v.completion.total = "356".into()),
        ("paid mismatch", |v| v.completion.paid = "149".into()),
        ("balance mismatch", |v| v.completion.balance = "204".into()),
        ("subpaise paid", |v| v.completion.paid = "150.001".into()),
        ("negative balance", |v| v.completion.balance = "-1".into()),
        ("payment sum", |v| {
            v.completion.payments[0].amount = "149".into()
        }),
        ("subpaise payment", |v| {
            v.completion.payments[0].amount = "150.001".into()
        }),
        ("zero payment", |v| {
            v.completion.payments[0].amount = "0".into()
        }),
        ("negative payment", |v| {
            v.completion.payments[0].amount = "-1".into()
        }),
        ("duplicate payment", |v| {
            v.completion.payments.push(v.completion.payments[0].clone())
        }),
        ("nil payment", |v| {
            v.completion.payments[0].payment_id = Uuid::nil()
        }),
        ("missing payment method", |v| {
            v.completion.payments[0].method.clear()
        }),
        ("control payment reference", |v| {
            v.completion.payments[0].reference = "bad\nreference".into()
        }),
        ("missing date", |v| v.capture.bill_date.clear()),
        ("invalid date", |v| {
            v.capture.bill_date = "31/02/2026".into()
        }),
        ("long name", |v| v.capture.customer.name = "x".repeat(101)),
        ("bidi description", |v| {
            v.capture.lines[0].item_name = "bad\u{202e} text".into()
        }),
        ("blank description", |v| {
            v.capture.lines[0].item_name.clear()
        }),
        ("control phone", |v| {
            v.capture.customer.contact = "bad\tcontact".into()
        }),
        ("too many address lines", |v| {
            v.capture.customer.address = "1\n2\n3\n4\n5".into()
        }),
    ];
    let before = snapshot(&f.database);
    for (name, mutate) in mutations {
        let mut invalid = facts.clone();
        mutate(&mut invalid);
        assert!(
            adapter::validate_facts(&invalid).is_err(),
            "accepted {name}"
        );
        assert!(adapter::prepare(&invalid).is_err(), "prepared {name}");
    }
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn malformed_or_mismatched_selected_storage_fails_without_fallback_or_repair() {
    let mut f = Fixture::new();
    let first = f.complete();
    f.capture.sale_number = first.sale_number;
    f.capture.lines[0].quantity = "3".into();
    f.store.complete_sale_bill(f.request(1, 1, "200")).unwrap();
    let old = f.facts(Some(1)).unwrap();
    let raw = f.raw();
    let original: (String, String, String, String, i32, String, i64) = raw
        .query_row(
            "SELECT r.capture_json,r.snapshot_json,r.issues_json,c.state_json,
             r.policy_version,c.sale_number,c.completed_at_ms
         FROM sale_document_revisions r JOIN sale_completions c
           ON c.document_id=r.document_id AND c.revision=r.revision
         WHERE r.document_id=?1 AND r.revision=2",
            [f.capture.document_id.to_string()],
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
        .unwrap();
    let cases = [
        (
            "capture JSON",
            "UPDATE sale_document_revisions SET capture_json='not-json' WHERE revision=2",
        ),
        (
            "capture shape",
            "UPDATE sale_document_revisions SET capture_json='{}' WHERE revision=2",
        ),
        (
            "snapshot JSON",
            "UPDATE sale_document_revisions SET snapshot_json='not-json' WHERE revision=2",
        ),
        (
            "missing snapshot",
            "UPDATE sale_document_revisions SET snapshot_json=NULL WHERE revision=2",
        ),
        (
            "issues JSON",
            "UPDATE sale_document_revisions SET issues_json='not-json' WHERE revision=2",
        ),
        (
            "issues shape",
            "UPDATE sale_document_revisions SET issues_json='null' WHERE revision=2",
        ),
        (
            "unresolved issues",
            "UPDATE sale_document_revisions SET issues_json='[{}]' WHERE revision=2",
        ),
        (
            "state JSON",
            "UPDATE sale_completions SET state_json='not-json' WHERE revision=2",
        ),
        (
            "state shape",
            "UPDATE sale_completions SET state_json='{}' WHERE revision=2",
        ),
        (
            "number mismatch",
            "UPDATE sale_completions SET sale_number='DIFFERENT' WHERE revision=2",
        ),
        (
            "policy column mismatch",
            "UPDATE sale_document_revisions SET policy_version=9 WHERE revision=2",
        ),
        (
            "missing policy column",
            "UPDATE sale_document_revisions SET policy_version=NULL WHERE revision=2",
        ),
        (
            "timestamp mismatch",
            "UPDATE sale_completions SET completed_at_ms=1 WHERE revision=2",
        ),
    ];
    for (name, sql) in cases {
        raw.execute(sql, []).unwrap();
        let before = snapshot(&f.database);
        assert!(f.facts(None).is_err(), "accepted {name}");
        assert!(f.facts(Some(2)).is_err(), "accepted explicit {name}");
        assert_eq!(
            f.facts(Some(1)).unwrap(),
            old,
            "older completion blocked by {name}"
        );
        assert_eq!(before, snapshot(&f.database), "read repaired {name}");
        raw.execute(
            "UPDATE sale_document_revisions SET capture_json=?1,snapshot_json=?2,
              issues_json=?3,policy_version=?4 WHERE revision=2",
            params![original.0, original.1, original.2, original.4],
        )
        .unwrap();
        raw.execute(
            "UPDATE sale_completions SET state_json=?1,sale_number=?2,completed_at_ms=?3 WHERE revision=2",
            params![original.3,original.5,original.6],
        ).unwrap();
        assert!(f.facts(None).is_ok());
    }
}

#[test]
fn persisted_wrong_document_revision_line_or_customer_identity_is_rejected() {
    let mut f = Fixture::new();
    f.complete();
    let facts = f.facts(None).unwrap();
    let raw = f.raw();
    let mut wrong_capture = facts.capture.clone();
    wrong_capture.document_id = Uuid::new_v4();
    raw.execute(
        "UPDATE sale_document_revisions SET capture_json=?1",
        [serde_json::to_string(&wrong_capture).unwrap()],
    )
    .unwrap();
    assert!(
        f.facts(None)
            .unwrap_err()
            .to_string()
            .contains("document identity")
    );
    raw.execute(
        "UPDATE sale_document_revisions SET capture_json=?1",
        [serde_json::to_string(&facts.capture).unwrap()],
    )
    .unwrap();
    let mut wrong_state = facts.completion.clone();
    wrong_state.completed_revision = 2;
    raw.execute(
        "UPDATE sale_completions SET state_json=?1",
        [serde_json::to_string(&wrong_state).unwrap()],
    )
    .unwrap();
    assert!(
        f.facts(None)
            .unwrap_err()
            .to_string()
            .contains("completed revision")
    );
    let mut wrong_snapshot = facts.calculation.clone();
    wrong_snapshot.lines[0].line_id = Uuid::new_v4();
    wrong_state = facts.completion.clone();
    wrong_state.snapshot = wrong_snapshot.clone();
    raw.execute(
        "UPDATE sale_document_revisions SET snapshot_json=?1",
        [serde_json::to_string(&wrong_snapshot).unwrap()],
    )
    .unwrap();
    raw.execute(
        "UPDATE sale_completions SET state_json=?1",
        [serde_json::to_string(&wrong_state).unwrap()],
    )
    .unwrap();
    assert!(
        f.facts(None)
            .unwrap_err()
            .to_string()
            .contains("calculated line")
    );
    raw.execute(
        "UPDATE sale_document_revisions SET snapshot_json=?1",
        [serde_json::to_string(&facts.calculation).unwrap()],
    )
    .unwrap();
    raw.execute(
        "UPDATE sale_completions SET state_json=?1",
        [serde_json::to_string(&facts.completion).unwrap()],
    )
    .unwrap();
    let party = f
        .store
        .create_party(
            "Synthetic other party",
            None,
            None,
            None,
            None,
            AuditActor::default(),
        )
        .unwrap();
    raw.execute(
        "UPDATE sale_completions SET customer_party_id=?1",
        [party.to_string()],
    )
    .unwrap();
    let before = snapshot(&f.database);
    assert!(
        f.facts(None)
            .unwrap_err()
            .to_string()
            .contains("customer identity")
    );
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn invalid_requests_and_missing_joined_completion_never_select_another_revision() {
    let mut f = Fixture::new();
    f.complete();
    let before = snapshot(&f.database);
    assert!(
        f.store
            .load_completed_sale_facts(Uuid::nil(), None)
            .is_err()
    );
    assert!(
        f.store
            .load_completed_sale_facts(Uuid::new_v4(), None)
            .is_err()
    );
    for revision in [Some(0), Some(-1), Some(2), Some(i64::MAX)] {
        assert!(f.facts(revision).is_err());
    }
    assert_eq!(before, snapshot(&f.database));
    let raw = f.raw();
    // A corrupt current pointer is not permission to silently choose max().
    raw.execute("UPDATE sale_documents SET current_completed_revision=2", [])
        .unwrap();
    let before = snapshot(&f.database);
    assert!(f.facts(None).is_err());
    assert_eq!(f.facts(Some(1)).unwrap().revision, 1);
    assert_eq!(before, snapshot(&f.database));
    raw.execute("DELETE FROM sale_completions", []).unwrap();
    let before = snapshot(&f.database);
    assert!(f.facts(Some(1)).is_err());
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn private_read_only_invoice_reader_is_send_pinned_and_reports_heads_without_decoding_draft() {
    fn assert_send<T: Send>() {}
    assert_send::<InvoiceReader>();

    let mut f = Fixture::new();
    let completed = f.complete();
    f.capture.customer.name = "Malformed newer draft is not parsed".into();
    f.save(completed.revision);
    f.raw()
        .execute(
            "UPDATE sale_document_revisions SET capture_json='not-json',
             snapshot_json='not-json', issues_json='not-json'
             WHERE document_id=?1 AND revision=2",
            [f.capture.document_id.to_string()],
        )
        .unwrap();

    let before = snapshot(&f.database);
    let reader = InvoiceReader::open_existing(&f.database).unwrap();
    let document_id = f.capture.document_id;
    let (reader, selection) = std::thread::spawn(move || {
        let selection = reader.load_completed_sale(document_id, None).unwrap();
        (reader, selection)
    })
    .join()
    .unwrap();
    assert_eq!(selection.facts.revision, completed.completed_revision);
    assert_eq!(selection.facts.capture.customer.name, "Synthetic Customer");
    assert_eq!(
        selection.heads,
        Some(jainam_inventory::invoice::SaleRevisionHeads {
            current_saved_revision: 2,
            current_completed_revision: 1,
        })
    );
    assert_eq!(before, snapshot(&f.database));
    drop(reader);

    let missing = f.database.with_file_name("must-not-be-created.sqlite3");
    assert!(InvoiceReader::open_existing(&missing).is_err());
    assert!(!missing.exists());
}

#[test]
fn corrupt_head_metadata_does_not_invalidate_an_exact_completed_source() {
    let mut f = Fixture::new();
    let completed = f.complete();
    f.raw()
        .execute("UPDATE sale_documents SET current_completed_revision=2", [])
        .unwrap();
    let reader = InvoiceReader::open_existing(&f.database).unwrap();
    let selection = reader
        .load_completed_sale(f.capture.document_id, Some(completed.completed_revision))
        .unwrap();
    assert_eq!(selection.facts.revision, completed.completed_revision);
    assert_eq!(selection.heads, None);

    f.raw()
        .execute(
            "UPDATE sale_documents SET current_revision='invalid-head'",
            [],
        )
        .unwrap();
    let selection = reader
        .load_completed_sale(f.capture.document_id, Some(completed.completed_revision))
        .unwrap();
    assert_eq!(selection.facts.revision, completed.completed_revision);
    assert_eq!(selection.heads, None);
}

#[test]
fn invoice_reader_refuses_old_future_foreign_unstamped_and_nonfile_sources_without_mutation() {
    let f = Fixture::new();
    let raw = f.raw();
    for stamp in [0, 7, 999] {
        raw.execute_batch(&format!("PRAGMA user_version = {stamp}"))
            .unwrap();
        let before = snapshot(&f.database);
        assert!(InvoiceReader::open_existing(&f.database).is_err());
        assert_eq!(before, snapshot(&f.database));
    }
    raw.execute_batch("PRAGMA user_version=8; DROP TABLE commercial_counters")
        .unwrap();
    let before = snapshot(&f.database);
    assert!(InvoiceReader::open_existing(&f.database).is_err());
    assert_eq!(before, snapshot(&f.database));
    assert!(InvoiceReader::open_existing(f.database.parent().unwrap()).is_err());
    assert!(InvoiceReader::open_existing(":memory:").is_err());
    assert!(InvoiceReader::open_existing("relative.sqlite3").is_err());
    assert!(
        std::fs::read_dir(f.database.parent().unwrap())
            .unwrap()
            .all(|entry| {
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("backup")
            })
    );
}

#[cfg(unix)]
#[test]
fn invoice_reader_refuses_final_symlink_without_following_or_mutating_target() {
    let mut f = Fixture::new();
    f.complete();
    let link = f.database.with_file_name("linked.sqlite3");
    std::os::unix::fs::symlink(&f.database, &link).unwrap();
    let before = snapshot(&f.database);
    assert!(InvoiceReader::open_existing(&link).is_err());
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn idle_invoice_reader_releases_locks_and_keeps_explicit_pin_across_new_completion() {
    let mut f = Fixture::new();
    let completed = f.complete();
    let raw = f.raw();
    let reader = InvoiceReader::open_existing(&f.database).unwrap();
    let selected = reader
        .load_completed_sale(f.capture.document_id, None)
        .unwrap();
    // A retained read transaction would hold the WAL checkpoint horizon open.
    let (busy, _wal_frames, _checkpointed): (i64, i64, i64) = raw
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(busy, 0);
    f.capture.sale_number = completed.sale_number;
    f.capture.lines[0].quantity = "3".into();
    let latest = f.store.complete_sale_bill(f.request(1, 1, "200")).unwrap();
    assert_eq!(
        reader
            .load_completed_sale(f.capture.document_id, Some(selected.facts.revision))
            .unwrap()
            .facts,
        selected.facts
    );
    let current = reader
        .load_completed_sale(f.capture.document_id, None)
        .unwrap();
    assert_eq!(current.facts.revision, latest.completed_revision);
    let old = reader
        .load_completed_sale(f.capture.document_id, Some(selected.facts.revision))
        .unwrap();
    assert_eq!(old.heads, current.heads);
    assert_eq!(old.heads.unwrap().current_completed_revision, 2);
}

#[test]
fn decimal_and_inr_words_are_exact_bounded_and_reject_ambiguous_input() {
    for bad in [
        "",
        ".",
        "NaN",
        "1e3",
        "1_000",
        "1,000",
        "+1",
        " 1",
        "1 ",
        "1.00",
        "01",
        "-0",
        "-0.0",
        ".1",
        "1.",
        "--1",
        "1..2",
        "0.00000000000000000000000000001",
        "999999999",
        "10000000",
        "-10000000",
    ] {
        assert!(adapter::decimal(bad).is_err(), "accepted {bad}");
    }
    for (amount, expected) in [
        ("0", "Zero Rupees Only"),
        ("0.01", "Zero Rupees and One Paise Only"),
        ("100.01", "One Hundred Rupees and One Paise Only"),
        ("1000", "One Thousand Rupees Only"),
        ("100000", "One Lakh Rupees Only"),
        (
            "1234567.89",
            "Twelve Lakh Thirty Four Thousand Five Hundred Sixty Seven Rupees and Eighty Nine Paise Only",
        ),
        (
            "9999999",
            "Ninety Nine Lakh Ninety Nine Thousand Nine Hundred Ninety Nine Rupees Only",
        ),
    ] {
        assert_eq!(
            adapter::words(adapter::decimal(amount).unwrap()).unwrap(),
            expected
        );
    }
    for invalid in ["-1", "0.001", "10000000"] {
        assert!(adapter::words(Decimal::from_str_exact(invalid).unwrap()).is_err());
    }
    assert_eq!(adapter::money(adapter::decimal("-0.005").unwrap()), "−0.01");
    assert_eq!(adapter::money(adapter::decimal("0.005").unwrap()), "0.01");
    assert_eq!(adapter::money(adapter::decimal("-0.004").unwrap()), "0.00");
}

#[test]
fn blank_walkin_and_invalid_reference_only_mrp_are_not_filled_from_catalog() {
    for mrp in ["", "not a valid MRP", "-1", "10000000"] {
        let mut f = Fixture::new();
        f.capture.customer.name.clear();
        f.capture.customer.contact.clear();
        f.capture.lines[0].mrp = mrp.into();
        f.complete();
        let facts = f.facts(None).unwrap();
        assert_eq!(facts.capture.customer.party_id, None);
        let dto = adapter::prepare(&facts).unwrap();
        assert!(dto.customer.name.is_empty() && dto.customer.phone.is_empty());
        assert!(dto.items[0].mrp.is_empty());
        assert_eq!(dto.total, "355.00");
    }
}

#[test]
fn template_like_text_remains_literal_and_dto_and_facts_roundtrip() {
    let mut f = Fixture::new();
    f.capture.customer.name = "#panic(\"not code\") [literal]".into();
    f.capture.customer.address = "First line\r\nSecond line".into();
    f.complete();
    let facts = f.facts(None).unwrap();
    let dto = adapter::prepare(&facts).unwrap();
    assert_eq!(dto.customer.name, facts.capture.customer.name);
    assert_eq!(dto.customer.address, ["First line", "Second line"]);
    let encoded = serde_json::to_string(&dto).unwrap();
    assert!(encoded.contains("panic"));
    assert_eq!(
        serde_json::from_str::<adapter::Invoice>(&encoded).unwrap(),
        dto
    );
    let encoded = serde_json::to_string(&facts).unwrap();
    assert_eq!(
        serde_json::from_str::<CompletedSaleFacts>(&encoded).unwrap(),
        facts
    );
}

#[test]
fn layout_limits_reject_excess_items_payments_quantity_and_amount_without_truncation() {
    let mut f = Fixture::new();
    f.complete();
    let facts = f.facts(None).unwrap();
    let mut invalid = facts.clone();
    invalid.capture.lines = (1..=101)
        .map(|seq| {
            let mut line = facts.capture.lines[0].clone();
            line.line_id = Uuid::new_v4();
            line.seq = seq;
            line
        })
        .collect();
    assert!(
        adapter::prepare(&invalid)
            .unwrap_err()
            .to_string()
            .contains("item count")
    );
    let mut invalid = facts.clone();
    invalid.completion.payments = (0..9).map(|_| payment("cash", "1")).collect();
    assert!(
        adapter::prepare(&invalid)
            .unwrap_err()
            .to_string()
            .contains("payment rows")
    );
    let mut invalid = facts.clone();
    invalid.calculation.lines[0].quantity = "99999.99999".into();
    invalid.completion.snapshot = invalid.calculation.clone();
    assert!(
        adapter::prepare(&invalid)
            .unwrap_err()
            .to_string()
            .contains("quantity exceeds")
    );
    let mut invalid = facts.clone();
    invalid.calculation.lines[0].unit_after_discount = "10000000".into();
    invalid.completion.snapshot = invalid.calculation.clone();
    assert!(
        adapter::prepare(&invalid)
            .unwrap_err()
            .to_string()
            .contains("layout range")
    );
    let mut invalid = facts.clone();
    invalid.capture.customer.address = "x".repeat(81);
    assert!(
        adapter::prepare(&invalid)
            .unwrap_err()
            .to_string()
            .contains("customer address")
    );
}

#[test]
fn persisted_different_snapshot_is_not_recomputed_or_silently_repaired() {
    let mut f = Fixture::new();
    f.complete();
    let facts = f.facts(None).unwrap();
    let mut changed: SaleCalculationSnapshot = facts.calculation;
    changed.bill.payable = "1".into();
    f.raw()
        .execute(
            "UPDATE sale_document_revisions SET snapshot_json=?1",
            [serde_json::to_string(&changed).unwrap()],
        )
        .unwrap();
    let before = snapshot(&f.database);
    assert!(
        f.facts(None)
            .unwrap_err()
            .to_string()
            .contains("calculation/completion mismatch")
    );
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn malformed_state_diagnostics_do_not_echo_captured_customer_or_payment_text() {
    let mut f = Fixture::new();
    f.complete();
    let mut state = serde_json::to_value(&f.facts(None).unwrap().completion).unwrap();
    // An invalid type/UUID can make a raw deserializer diagnostic quote input.
    state["payments"][0]["payment_id"] = "SYNTHETIC-PRIVATE-PAYMENT-TEXT".into();
    f.raw()
        .execute(
            "UPDATE sale_completions SET state_json=?1",
            [serde_json::to_string(&state).unwrap()],
        )
        .unwrap();
    let before = snapshot(&f.database);
    let error = f.facts(None).unwrap_err().to_string();
    assert_eq!(error, "completed state is not valid JSON");
    assert!(!error.contains("PRIVATE-PAYMENT"));
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn persisted_payment_math_corruption_errors_without_changing_frozen_or_active_facts() {
    let mut f = Fixture::new();
    f.complete();
    let original = f.facts(None).unwrap().completion;
    let raw = f.raw();
    for kind in ["balance", "payment", "total", "subpaise"] {
        let mut state = original.clone();
        match kind {
            "balance" => state.balance = "204".into(),
            "payment" => state.payments[0].amount = "149".into(),
            "total" => state.total = "356".into(),
            "subpaise" => state.payments[0].amount = "150.001".into(),
            _ => unreachable!(),
        }
        raw.execute(
            "UPDATE sale_completions SET state_json=?1",
            [serde_json::to_string(&state).unwrap()],
        )
        .unwrap();
        let before = snapshot(&f.database);
        assert!(f.facts(None).is_err(), "accepted corrupt {kind}");
        assert_eq!(before, snapshot(&f.database));
    }
}

#[test]
fn supported_item_and_payment_count_boundaries_are_not_truncated() {
    let mut f = Fixture::new();
    let line = f.capture.lines[0].clone();
    let document_id = f.capture.document_id;
    f.capture.lines = (1u64..=100)
        .map(|seq| {
            let mut line = line.clone();
            line.line_id = Uuid::new_v5(&document_id, &seq.to_be_bytes());
            line.seq = seq;
            line.quantity = "1".into();
            line.selling_price = "1".into();
            line.item_discount_value = "0".into();
            line
        })
        .collect();
    f.capture.adjustment.discount_value = "0".into();
    f.capture.adjustment.freight = "0".into();
    let mut request = f.request(0, 0, "0");
    request.payments = (0..8).map(|_| payment("cash", "12.5")).collect();
    f.store.complete_sale_bill(request).unwrap();
    let before = snapshot(&f.database);
    let dto = adapter::prepare(&f.facts(None).unwrap()).unwrap();
    assert_eq!(dto.items.len(), 100);
    assert_eq!(dto.payments.len(), 8);
    assert_eq!(dto.total, "100.00");
    assert_eq!(dto.paid, "100.00");
    assert_eq!(dto.quantity_total, "100");
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn matched_snapshots_cannot_hide_corrupt_frozen_line_arithmetic_or_capture_quantity() {
    let mut f = Fixture::new();
    f.complete();
    let original = f.facts(None).unwrap();
    let raw = f.raw();
    for kind in ["unit", "quantity", "capture"] {
        let mut invalid = original.clone();
        match kind {
            "unit" => {
                invalid.calculation.lines[0].unit_after_discount = "91".into();
                invalid.calculation.lines[0].unit_including_gst = "91".into();
            }
            "quantity" => {
                invalid.calculation.lines[0].quantity = "3".into();
                invalid.capture.lines[0].quantity = "3".into();
            }
            "capture" => invalid.capture.lines[0].quantity = "3".into(),
            _ => unreachable!(),
        }
        invalid.completion.snapshot = invalid.calculation.clone();
        assert!(
            adapter::validate_facts(&invalid).is_err(),
            "accepted {kind}"
        );
        assert!(adapter::prepare(&invalid).is_err(), "prepared {kind}");
        raw.execute(
            "UPDATE sale_document_revisions SET capture_json=?1,snapshot_json=?2",
            params![
                serde_json::to_string(&invalid.capture).unwrap(),
                serde_json::to_string(&invalid.calculation).unwrap()
            ],
        )
        .unwrap();
        raw.execute(
            "UPDATE sale_completions SET state_json=?1",
            [serde_json::to_string(&invalid.completion).unwrap()],
        )
        .unwrap();
        let before = snapshot(&f.database);
        assert!(f.facts(None).is_err(), "read persisted {kind}");
        assert_eq!(before, snapshot(&f.database));
    }
}

#[test]
fn exact_entered_fractional_quantity_and_free_lines_remain_valid() {
    let mut f = Fixture::new();
    f.capture.lines[0].quantity = " +002.500 ".into();
    f.capture.lines[1].selling_price = "0".into();
    f.capture.adjustment.discount_value = "0".into();
    f.store.complete_sale_bill(f.request(0, 0, "0")).unwrap();
    let facts = f.facts(None).unwrap();
    assert_eq!(facts.calculation.lines[0].quantity, "2.5");
    assert_eq!(facts.calculation.lines[1].total, "0");
    assert!(adapter::prepare(&facts).is_ok());
}

#[test]
fn all_displayed_text_fields_reject_bidi_marks_embeddings_and_isolates() {
    let mut f = Fixture::new();
    f.complete();
    let facts = f.facts(None).unwrap();
    for control in [
        '\u{061c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}',
    ] {
        for field in [
            "number",
            "customer",
            "contact",
            "address",
            "gstin",
            "item",
            "method",
            "reference",
        ] {
            let mut invalid = facts.clone();
            let value = format!("text{control}text");
            match field {
                "number" => invalid.capture.sale_number = value,
                "customer" => invalid.capture.customer.name = value,
                "contact" => invalid.capture.customer.contact = value,
                "address" => invalid.capture.customer.address = value,
                "gstin" => invalid.capture.customer.gstin = value,
                "item" => invalid.capture.lines[0].item_name = value,
                "method" => invalid.completion.payments[0].method = value,
                "reference" => invalid.completion.payments[0].reference = value,
                _ => unreachable!(),
            }
            assert!(
                adapter::prepare(&invalid).is_err(),
                "accepted {field} U+{:04X}",
                control as u32
            );
        }
    }
}
