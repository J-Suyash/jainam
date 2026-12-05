//! Pure domain tests for raw capture, the fixture bridge, frozen pricing
//! snapshots and grouped change history. No database, file, GUI or preview.

use jainam_inventory::purchase_document::{
    BillAdjustmentCapture, CaptureError, ChangeScope, DiscountMode, GstMode, IdentityIssueKind,
    IdentityResolution, PaymentMode, PurchaseCapture, SupplierCapture,
    capture_bridge_from_ui_snapshot, capture_from_ui_snapshot, compute_calculation,
    document_changes, parse_canonical,
};
use rust_decimal::Decimal;
use serde_json::json;
use uuid::Uuid;

fn supplier() -> serde_json::Value {
    json!({
        "invoice_number": "INV-1",
        "bill_date": "2026-12-05",
        "payment_mode": "cash",
        "supplier_name": "Vendor",
        "contact": "",
        "gstin": "",
        "email": "",
        "address": ""
    })
}

fn bill() -> serde_json::Value {
    json!({
        "discount_mode": "percent",
        "discount_value": "0",
        "freight": "0",
        "roundoff": ""
    })
}

fn own_line(seq: u64, name: &str, size: &str, rate: &str) -> serde_json::Value {
    json!({
        "seq": seq,
        "barcode": format!("BC-{seq}"),
        "item_name": name,
        "group": "uniforms",
        "size": size,
        "hsn": "6109",
        "qty": "1",
        "rate": rate,
        "discount_mode": "percent",
        "discount_value": "0",
        "tax_mode": "sgst_cgst",
        "sgst": "6",
        "cgst": "6",
        "igst": "0",
        "mrp": "999",
        "selling_price": "950",
        "stickers": ""
    })
}

/// The bridge derives line UUIDs from the document UUID and the sequence's
/// big-endian bytes, keeps array order, and is stable across re-capture.
#[test]
fn bridge_derives_stable_ids_from_document_and_sequence() {
    let document_id = Uuid::new_v4();
    let snapshot = json!({
        "supplier": supplier(),
        "bill": bill(),
        "lines": [own_line(7, "B", "M", "10"), own_line(3, "A", "L", "10")]
    });

    let first = capture_from_ui_snapshot(document_id, &snapshot).unwrap();
    let second = capture_from_ui_snapshot(document_id, &snapshot).unwrap();

    assert_eq!(first, second);
    assert_eq!(first.lines[0].seq, 7);
    assert_eq!(first.lines[1].seq, 3);
    assert_eq!(
        first.lines[0].line_id,
        Uuid::new_v5(&document_id, &7u64.to_be_bytes())
    );
    assert_eq!(
        first.lines[1].line_id,
        Uuid::new_v5(&document_id, &3u64.to_be_bytes())
    );
    assert_ne!(first.lines[0].line_id, first.lines[1].line_id);

    let other_document = capture_from_ui_snapshot(Uuid::new_v4(), &snapshot).unwrap();
    assert_ne!(other_document.lines[0].line_id, first.lines[0].line_id);
    assert_eq!(first.payment_mode, PaymentMode::Cash);
    assert_eq!(first.adjustment.discount_mode, DiscountMode::Percent);
}

#[test]
fn bridge_rejects_missing_zero_duplicate_and_invalid_sequences() {
    let document_id = Uuid::new_v4();

    let missing = json!({"supplier": supplier(), "bill": bill(), "lines": [{"item_name": "A"}]});
    assert_eq!(
        capture_from_ui_snapshot(document_id, &missing).unwrap_err(),
        CaptureError::MissingLineSequence { index: 0 }
    );

    let null_sequence = json!({"lines": [{"seq": null, "item_name": "A"}]});
    assert_eq!(
        capture_from_ui_snapshot(document_id, &null_sequence).unwrap_err(),
        CaptureError::MissingLineSequence { index: 0 }
    );

    let zero = json!({"lines": [{"seq": 0, "item_name": "A"}]});
    assert_eq!(
        capture_from_ui_snapshot(document_id, &zero).unwrap_err(),
        CaptureError::ZeroLineSequence { index: 0 }
    );

    let duplicate = json!({"lines": [{"seq": 1}, {"seq": 1}]});
    assert_eq!(
        capture_from_ui_snapshot(document_id, &duplicate).unwrap_err(),
        CaptureError::DuplicateLineSequence { seq: 1 }
    );

    for invalid in [json!(-1), json!("1"), json!(1.5), json!([1])] {
        let snapshot = json!({"lines": [{"seq": invalid}]});
        assert_eq!(
            capture_from_ui_snapshot(document_id, &snapshot).unwrap_err(),
            CaptureError::InvalidLineSequence { index: 0 }
        );
    }

    assert_eq!(
        capture_from_ui_snapshot(Uuid::nil(), &missing).unwrap_err(),
        CaptureError::NilDocumentId
    );
}

#[test]
fn bridge_keeps_uniform_sizes_distinct_and_reports_unresolved_identities() {
    let document_id = Uuid::new_v4();
    let snapshot = json!({
        "supplier": supplier(),
        "bill": bill(),
        "lines": [own_line(1, "School Shirt", "M", "100"), own_line(2, "School Shirt", "L", "100")]
    });

    let capture = capture_from_ui_snapshot(document_id, &snapshot).unwrap();

    assert_eq!(capture.lines[0].item_name, capture.lines[1].item_name);
    assert_eq!(capture.lines[0].size, "M");
    assert_eq!(capture.lines[1].size, "L");
    assert_ne!(capture.lines[0].barcode, capture.lines[1].barcode);
    assert_ne!(capture.lines[0].line_id, capture.lines[1].line_id);

    let unresolved = capture.identity_issues();
    assert_eq!(unresolved.len(), 2);
    assert!(
        unresolved
            .iter()
            .all(|issue| issue.item_name == "School Shirt")
    );
}

/// Blank, zero and partially typed numeric text survive capture unchanged.
#[test]
fn partial_text_capture_roundtrips_blank_zero_and_partial_values() {
    let document_id = Uuid::new_v4();
    let snapshot = json!({
        "supplier": {
            "invoice_number": "",
            "bill_date": "",
            "payment_mode": "credit",
            "supplier_name": "   ",
            "contact": "",
            "gstin": "",
            "email": "",
            "address": ""
        },
        "bill": {"discount_mode": "rupees", "discount_value": "", "freight": "-10.5", "roundoff": "0"},
        "lines": [{
            "seq": 3,
            "item_name": "Partial",
            "qty": "",
            "rate": "",
            "discount_mode": "rupees",
            "discount_value": "",
            "tax_mode": "igst",
            "igst": "",
            "sgst": "0",
            "cgst": "0",
            "mrp": "",
            "selling_price": "",
            "stickers": "4"
        }]
    });

    let capture = capture_from_ui_snapshot(document_id, &snapshot).unwrap();

    assert_eq!(capture.supplier.name, "   ");
    assert_eq!(capture.supplier_invoice_number, "");
    assert_eq!(capture.bill_date, "");
    assert_eq!(capture.lines[0].quantity, "");
    assert_eq!(capture.lines[0].vendor_rate, "");
    assert_eq!(capture.lines[0].sgst, "0");
    assert_eq!(capture.lines[0].sticker_quantity, "4");
    assert_eq!(capture.adjustment.roundoff, "0");
    assert_eq!(capture.payment_mode, PaymentMode::Credit);
    assert_eq!(capture.adjustment.discount_mode, DiscountMode::Rupees);
    assert_eq!(capture.lines[0].gst_mode, GstMode::Igst);

    // Incomplete pricing yields named issues, never a fabricated zero total.
    let issues = compute_calculation(&capture).unwrap_err();
    assert!(!issues.is_empty());

    // Blank round-off is a distinct capture value from an explicit zero.
    let blank_roundoff = json!({
        "supplier": supplier(),
        "bill": {"discount_mode": "percent", "discount_value": "0", "freight": "0", "roundoff": ""},
        "lines": [own_line(1, "A", "M", "1")]
    });
    let blank = capture_from_ui_snapshot(document_id, &blank_roundoff).unwrap();
    assert_ne!(blank.adjustment.roundoff, capture.adjustment.roundoff);
    assert_eq!(blank.adjustment.roundoff, "");
}

/// A complete capture prices exactly through the existing engine and the stored
/// canonical decimals round-trip without float conversion.
#[test]
fn compute_snapshot_is_exact_and_canonical() {
    let document_id = Uuid::new_v4();
    let mut line = own_line(1, "Book", "-", "200");
    line["qty"] = json!("5");
    line["discount_mode"] = json!("percent");
    line["discount_value"] = json!("25");
    let snapshot = json!({
        "supplier": supplier(),
        "bill": bill(),
        "lines": [line]
    });

    let capture = capture_from_ui_snapshot(document_id, &snapshot).unwrap();
    let priced = compute_calculation(&capture).unwrap();

    assert_eq!(priced.policy_version, 1);
    assert_eq!(priced.lines[0].unit_after_discount, "150");
    assert_eq!(priced.lines[0].unit_gst, "18");
    assert_eq!(priced.lines[0].unit_including_gst, "168");
    assert_eq!(priced.lines[0].quantity, "5");
    assert_eq!(priced.lines[0].taxable_total, "750");
    assert_eq!(priced.lines[0].gst_total, "90");
    assert_eq!(priced.lines[0].total, "840");
    assert_eq!(priced.bill.items_total, "840");
    assert_eq!(priced.bill.item_gst, "90");
    assert_eq!(priced.bill.payable, "840");

    assert_eq!(
        parse_canonical(&priced.bill.payable).unwrap(),
        Decimal::from(840)
    );
}

/// Empty captures are incomplete rather than a zero-value bill.
#[test]
fn empty_capture_is_incomplete_not_zero_priced() {
    let document_id = Uuid::new_v4();
    let snapshot = json!({"supplier": supplier(), "bill": bill(), "lines": []});
    let capture = capture_from_ui_snapshot(document_id, &snapshot).unwrap();
    let issues = compute_calculation(&capture).unwrap_err();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].field, "lines");
}

#[test]
fn change_diff_groups_child_changes_for_edits_and_creates() {
    let document_id = Uuid::new_v4();
    let before_snapshot = json!({
        "supplier": supplier(),
        "bill": bill(),
        "lines": [own_line(1, "Book", "M", "100")]
    });
    let before = capture_from_ui_snapshot(document_id, &before_snapshot).unwrap();

    let mut after_snapshot = before_snapshot.clone();
    after_snapshot["supplier"]["contact"] = json!("999");
    after_snapshot["lines"][0]["rate"] = json!("120");
    after_snapshot["lines"]
        .as_array_mut()
        .unwrap()
        .push(own_line(2, "New", "L", "50"));
    let after = capture_from_ui_snapshot(document_id, &after_snapshot).unwrap();

    let changes = document_changes(Some(&before), &after);
    assert!(changes.iter().any(|change| {
        change.scope == ChangeScope::Supplier
            && change.field == "contact"
            && change.before.as_deref() == Some("")
            && change.after.as_deref() == Some("999")
    }));
    assert!(changes.iter().any(|change| {
        change.scope == ChangeScope::Line
            && change.field == "vendor_rate"
            && change.before.as_deref() == Some("100")
            && change.after.as_deref() == Some("120")
    }));
    assert!(
        changes.iter().any(|change| {
            change.field == "line_added" && change.after.as_deref() == Some("New")
        })
    );

    // Removing the second line emits one grouped removal.
    let removed = document_changes(Some(&after), &before);
    assert!(removed.iter().any(|change| {
        change.field == "line_removed" && change.before.as_deref() == Some("New")
    }));

    // Creation has no before values.
    let created = document_changes(None, &before);
    assert!(created.iter().any(|change| change.field == "line_added"));
    assert!(created.iter().all(|change| change.before.is_none()));
}

/// A caller may provide explicit nullable item/party links, but a duplicate
/// name is never turned into one and a resolved link must be consistent.
#[test]
fn bridge_accepts_explicit_links_and_rejects_inconsistent_ones() {
    let document_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();
    let mut line = own_line(1, "Book", "M", "10");
    line["item_id"] = json!(item_id.to_string());
    line["identity_resolution"] = json!("exact_barcode");
    let snapshot = json!({"supplier": supplier(), "bill": bill(), "lines": [line]});

    let capture = capture_from_ui_snapshot(document_id, &snapshot).unwrap();
    assert_eq!(capture.lines[0].item_id, Some(item_id));
    assert_eq!(
        capture.lines[0].identity_resolution,
        IdentityResolution::ExactBarcode
    );
    assert!(capture.identity_issues().is_empty());

    let mut inconsistent = own_line(1, "Book", "M", "10");
    inconsistent["item_id"] = json!(item_id.to_string());
    inconsistent["identity_resolution"] = json!("unresolved");
    let snapshot = json!({"supplier": supplier(), "bill": bill(), "lines": [inconsistent]});
    assert!(matches!(
        capture_from_ui_snapshot(document_id, &snapshot),
        Err(CaptureError::InconsistentIdentity { .. })
    ));
}

/// Sanity: the raw capture type can be built directly without trusted totals.
#[test]
fn capture_type_has_no_trusted_total_field() {
    let capture = PurchaseCapture {
        document_id: Uuid::new_v4(),
        supplier: SupplierCapture {
            party_id: None,
            name: "V".into(),
            contact: String::new(),
            address: String::new(),
            gstin: String::new(),
            email: String::new(),
        },
        supplier_invoice_number: "INV".into(),
        bill_date: String::new(),
        payment_mode: PaymentMode::Cash,
        lines: Vec::new(),
        adjustment: BillAdjustmentCapture {
            discount_mode: DiscountMode::Percent,
            discount_value: "0".into(),
            freight: "0".into(),
            roundoff: String::new(),
        },
    };
    // Only structural validation exists on the capture itself.
    assert!(capture.validate().is_ok());
    // Serialized capture JSON contains only entered values.
    let json = serde_json::to_string(&capture).unwrap();
    assert!(json.contains("\"supplier_invoice_number\":\"INV\""));
    assert!(!json.contains("payable"));
}

#[test]
fn bridge_helper_reports_unresolved_and_new_candidate_identities() {
    let document_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();
    let mut candidate = own_line(2, "Candidate", "L", "1");
    candidate["identity_resolution"] = json!("new_catalog_candidate");
    let mut created = own_line(3, "Created", "S", "1");
    created["item_id"] = json!(item_id.to_string());
    created["identity_resolution"] = json!("created_on_add");
    let snapshot = json!({
        "supplier": supplier(),
        "bill": bill(),
        "lines": [own_line(1, "Plain", "M", "1"), candidate, created]
    });

    // The additive helper keeps the existing bare-capture function unchanged.
    let bridge = capture_bridge_from_ui_snapshot(document_id, &snapshot).unwrap();
    assert_eq!(
        bridge.capture,
        capture_from_ui_snapshot(document_id, &snapshot).unwrap()
    );
    assert_eq!(bridge.capture.lines.len(), 3);
    assert_eq!(bridge.identity_issues.len(), 2);
    assert!(bridge.identity_issues.iter().any(|issue| {
        issue.kind == IdentityIssueKind::Unresolved && issue.item_name == "Plain"
    }));
    assert!(bridge.identity_issues.iter().any(|issue| {
        issue.kind == IdentityIssueKind::NewCandidate && issue.item_name == "Candidate"
    }));
    // CreatedOnAdd is a resolved identity, never reported as an issue.
    assert!(
        !bridge
            .identity_issues
            .iter()
            .any(|issue| issue.item_name == "Created")
    );
}

#[test]
fn created_on_add_requires_a_linked_item() {
    let document_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();
    let mut linked = own_line(1, "Added", "M", "1");
    linked["item_id"] = json!(item_id.to_string());
    linked["identity_resolution"] = json!("created_on_add");
    let ok = json!({"supplier": supplier(), "bill": bill(), "lines": [linked]});
    let capture = capture_from_ui_snapshot(document_id, &ok).unwrap();
    assert_eq!(
        capture.lines[0].identity_resolution,
        IdentityResolution::CreatedOnAdd
    );
    assert!(capture.identity_issues().is_empty());

    // Without an item link the identity is inconsistent and rejected.
    let mut unlinked = own_line(1, "Added", "M", "1");
    unlinked["identity_resolution"] = json!("created_on_add");
    let bad = json!({"supplier": supplier(), "bill": bill(), "lines": [unlinked]});
    assert!(matches!(
        capture_from_ui_snapshot(document_id, &bad),
        Err(CaptureError::InconsistentIdentity { .. })
    ));
}
