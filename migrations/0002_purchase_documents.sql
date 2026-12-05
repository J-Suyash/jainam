-- Purchase-document v2 storage. Additive only: every v1 table and row created
-- by 0001_initial.sql is preserved unchanged, and legacy v1 APIs keep working.
--
-- v2 adds typed purchase documents with immutable revisions, grouped
-- before/after changes, command idempotency receipts, a dedicated local
-- operation sequence and one serialized pending-operation record per save.
-- Nullable item/party catalog links live on the captured line/supplier; saving a
-- document never creates or updates an item or party master row.

CREATE TABLE purchase_documents (
    id TEXT PRIMARY KEY NOT NULL,
    supplier_party_id TEXT REFERENCES parties(id),
    supplier_invoice_number TEXT NOT NULL DEFAULT '',
    bill_date TEXT NOT NULL DEFAULT '',
    payment_mode TEXT NOT NULL CHECK (length(trim(payment_mode)) > 0),
    supplier_name_text TEXT NOT NULL DEFAULT '',
    supplier_contact_text TEXT NOT NULL DEFAULT '',
    supplier_address_text TEXT NOT NULL DEFAULT '',
    supplier_gstin_text TEXT NOT NULL DEFAULT '',
    supplier_email_text TEXT NOT NULL DEFAULT '',
    current_revision INTEGER NOT NULL CHECK (current_revision >= 1),
    -- Frozen payable of the current revision; NULL when that revision is
    -- incomplete. Advisory denormalisation for search only; the immutable
    -- revision snapshot remains the source of truth.
    saved_payable TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX purchase_documents_invoice_search
    ON purchase_documents(supplier_invoice_number COLLATE NOCASE);

CREATE INDEX purchase_documents_updated
    ON purchase_documents(updated_at_ms);

-- Immutable per-revision capture and frozen derived values. capture_json is the
-- canonical serialization of the typed raw capture (entered text only);
-- snapshot_json is the frozen calculation snapshot or NULL when incomplete.
CREATE TABLE purchase_document_revisions (
    document_id TEXT NOT NULL REFERENCES purchase_documents(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    parent_revision INTEGER,
    capture_json TEXT NOT NULL,
    snapshot_json TEXT,
    issues_json TEXT NOT NULL,
    policy_version INTEGER,
    saved_at_ms INTEGER NOT NULL,
    actor_user_id TEXT REFERENCES app_users(id),
    actor_display_name TEXT,
    device_id TEXT REFERENCES devices(id),
    device_display_name TEXT,
    client_ip TEXT,
    PRIMARY KEY (document_id, revision),
    CHECK (parent_revision IS NULL OR parent_revision < revision)
);

-- Nested child before/after changes, grouped per saved operation (revision).
CREATE TABLE purchase_document_changes (
    change_id INTEGER PRIMARY KEY AUTOINCREMENT,
    document_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    scope TEXT NOT NULL CHECK (scope IN ('document', 'supplier', 'adjustment', 'line')),
    line_id TEXT,
    field TEXT NOT NULL,
    before_value TEXT,
    after_value TEXT,
    FOREIGN KEY (document_id, revision)
        REFERENCES purchase_document_revisions(document_id, revision) ON DELETE CASCADE
);

CREATE INDEX purchase_document_changes_revision
    ON purchase_document_changes(document_id, revision);

-- Command idempotency receipt. A repeated command with the same canonical
-- request returns result receipt_json without a second effect; a reused command
-- with a different request is rejected.
CREATE TABLE purchase_commands (
    command_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL REFERENCES purchase_documents(id) ON DELETE CASCADE,
    request_canonical TEXT NOT NULL,
    result_revision INTEGER NOT NULL,
    local_sequence INTEGER NOT NULL,
    receipt_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

-- Serialized pending-operation record for a later, separately-reviewed sync
-- phase. Deliberately distinct from the legacy sync_outbox markers.
CREATE TABLE purchase_pending_operations (
    operation_id TEXT PRIMARY KEY NOT NULL,
    local_sequence INTEGER NOT NULL UNIQUE CHECK (local_sequence >= 1),
    document_id TEXT NOT NULL REFERENCES purchase_documents(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    base_revision INTEGER NOT NULL CHECK (base_revision >= 0),
    operation_kind TEXT NOT NULL,
    schema_marker TEXT NOT NULL,
    command_id TEXT NOT NULL,
    request_json TEXT NOT NULL,
    result_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

-- Dedicated counter row. It is updated inside the same IMMEDIATE transaction as
-- the save, so a rolled-back save leaves the counter unchanged and the next
-- successful save receives the next committed sequence. This is a database-local
-- order, not a global or cross-device order.
CREATE TABLE purchase_sequence_counters (
    counter_name TEXT PRIMARY KEY NOT NULL,
    next_value INTEGER NOT NULL CHECK (next_value >= 1)
);

INSERT INTO purchase_sequence_counters (counter_name, next_value)
VALUES ('purchase_operation', 1);
