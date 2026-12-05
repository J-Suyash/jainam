-- Local completion facts, not a general ledger. Existing drafts are untouched.
ALTER TABLE purchase_documents ADD COLUMN current_completed_revision INTEGER;
ALTER TABLE items ADD COLUMN default_mrp TEXT;
ALTER TABLE items ADD COLUMN default_selling_price TEXT;

CREATE TABLE purchase_completions (
    document_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    base_completed_revision INTEGER,
    supplier_party_id TEXT NOT NULL REFERENCES parties(id),
    supplier_invoice_number TEXT NOT NULL,
    state_json TEXT NOT NULL,
    completed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (document_id, revision),
    FOREIGN KEY (document_id, revision) REFERENCES purchase_document_revisions(document_id, revision)
);
CREATE TABLE purchase_completion_commands (
    command_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL REFERENCES purchase_documents(id),
    request_canonical TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE item_stock (
    item_id TEXT PRIMARY KEY NOT NULL REFERENCES items(id),
    quantity TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE TABLE purchase_stock_movements (
    document_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    item_id TEXT NOT NULL REFERENCES items(id),
    quantity_delta TEXT NOT NULL,
    PRIMARY KEY (document_id, revision, item_id),
    FOREIGN KEY (document_id, revision) REFERENCES purchase_document_revisions(document_id, revision)
);
CREATE TABLE purchase_supplier_movements (
    document_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    party_id TEXT NOT NULL REFERENCES parties(id),
    payable_delta TEXT NOT NULL,
    paid_delta TEXT NOT NULL,
    PRIMARY KEY (document_id, revision, party_id),
    FOREIGN KEY (document_id, revision) REFERENCES purchase_document_revisions(document_id, revision)
);
CREATE TABLE purchase_payments (
    payment_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL REFERENCES purchase_documents(id),
    method TEXT NOT NULL,
    amount TEXT NOT NULL,
    reference TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('active', 'voided')),
    created_revision INTEGER NOT NULL,
    updated_revision INTEGER NOT NULL
);
CREATE TABLE purchase_gst_register (
    document_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    line_id TEXT NOT NULL,
    item_id TEXT NOT NULL REFERENCES items(id),
    taxable_total TEXT NOT NULL,
    cgst_total TEXT NOT NULL,
    sgst_total TEXT NOT NULL,
    igst_total TEXT NOT NULL,
    gst_total TEXT NOT NULL,
    PRIMARY KEY (document_id, revision, line_id),
    FOREIGN KEY (document_id, revision) REFERENCES purchase_document_revisions(document_id, revision)
);
