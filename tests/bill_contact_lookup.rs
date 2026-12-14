#[allow(dead_code)]
#[path = "invoice_support/mod.rs"]
mod support;

use jainam_inventory::purchase_document::PurchaseAttribution;
use jainam_inventory::storage::SaveSaleCapture;
use support::Fixture;
use uuid::Uuid;

#[test]
fn completed_phone_lookup_filters_drafts_before_the_result_limit() {
    let mut fixture = Fixture::new();
    fixture.complete();
    let original = fixture.capture.document_id;
    let mut draft = fixture.capture.clone();
    draft.document_id = Uuid::new_v4();
    draft.sale_number = "UNFINISHED".into();
    for line in &mut draft.lines {
        line.line_id = Uuid::new_v5(&draft.document_id, &line.seq.to_be_bytes());
    }
    fixture
        .store
        .save_sale_capture(SaveSaleCapture {
            command_id: Uuid::new_v4(),
            expected_revision: 0,
            capture: draft,
            attribution: PurchaseAttribution {
                user_id: None,
                device_id: None,
                client_ip: None,
            },
        })
        .unwrap();
    let rows = fixture
        .store
        .search_completed_sale_documents("9000000000", 1)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].document_id, original);
    let facts = fixture.facts(None).unwrap();
    assert_eq!(facts.capture.customer.contact, "9000000000");
}

#[test]
fn completed_phone_lookup_keeps_the_last_completion_with_a_newer_draft() {
    let mut fixture = Fixture::new();
    fixture.complete();
    fixture.capture.lines[0].quantity = "999".into();
    fixture.save(1);
    let rows = fixture
        .store
        .search_completed_sale_documents("9000000000", 10)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "draft_after_completion");
    assert_eq!(
        fixture.facts(None).unwrap().calculation.lines[0].quantity,
        "2"
    );
    assert!(
        fixture
            .store
            .search_completed_sale_documents("900%", 10)
            .unwrap()
            .is_empty()
    );
}
