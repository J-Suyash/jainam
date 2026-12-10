-- Sale-document v6 storage. Additive only: every v1..v5 table and row created
-- by earlier migrations is preserved unchanged, and all purchase behavior,
-- tables and data are untouched.
--
-- v6 adds typed sale documents mirroring the purchase document seam, minus
-- GST: sale lines carry no GST fields (the line rate is the final
-- GST-inclusive selling price), there is no sale GST register, and bill totals
-- come from the shared pricing engine fed zero-GST line amounts.
--
-- Raw customer text stays on the document like supplier text does on
-- purchases; a nullable customer_party_id links a party only when explicitly
-- chosen, and walk-in sales record no party at all. Party contact details
-- remain live/current references, never historical snapshots.
--
-- Completion is the only point where stock changes: sale_stock_movements store
-- quantity_delta negative for sales. Selling below zero stock is allowed and
-- recorded as a completion warning, never blocked.

CREATE TABLE sale_documents (
    id TEXT PRIMARY KEY NOT NULL,
    customer_party_id TEXT REFERENCES parties(id),
    sale_number TEXT NOT NULL DEFAULT '',
    bill_date TEXT NOT NULL DEFAULT '',
    payment_mode TEXT NOT NULL CHECK (length(trim(payment_mode)) > 0),
    customer_name_text TEXT NOT NULL DEFAULT '',
    customer_contact_text TEXT NOT NULL DEFAULT '',
    customer_address_text TEXT NOT NULL DEFAULT '',
    customer_gstin_text TEXT NOT NULL DEFAULT '',
    customer_email_text TEXT NOT NULL DEFAULT '',
    current_revision INTEGER NOT NULL CHECK (current_revision >= 1),
    -- Frozen sale total of the current revision; NULL when that revision is
    -- incomplete. Advisory denormalisation for history/search only; the
    -- immutable revision snapshot remains the source of truth.
    saved_total TEXT,
    -- Set when the current (or an earlier) revision was completed; NULL while
    -- the bill has never been completed. Mirrors the purchase column that
    -- 0004 added to purchase_documents.
    current_completed_revision INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

-- Auto-generated sale number, editable before completion. Uniqueness is NOT
-- enforced at the schema level: duplicates are advisory, mirroring supplier
-- invoice numbers on purchases. Completion warns and the user may explicitly
-- continue (allow_duplicate_sale_number), and cross-device collisions remain
-- owner-managed per docs/sale-rules.md. Indexes below support lookup and
-- case-insensitive search only. A freshly created draft may sit blank until
-- allocation.
CREATE INDEX sale_documents_sale_number_search
    ON sale_documents(sale_number COLLATE NOCASE);

CREATE INDEX sale_documents_updated
    ON sale_documents(updated_at_ms);

-- Immutable per-revision capture and frozen derived values. Same shape and
-- semantics as the purchase revision table: capture_json is the canonical
-- serialization of the typed raw capture (entered text only); snapshot_json is
-- the frozen calculation snapshot or NULL when incomplete.
CREATE TABLE sale_document_revisions (
    document_id TEXT NOT NULL REFERENCES sale_documents(id) ON DELETE CASCADE,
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
CREATE TABLE sale_document_changes (
    change_id INTEGER PRIMARY KEY AUTOINCREMENT,
    document_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    scope TEXT NOT NULL CHECK (scope IN ('document', 'customer', 'adjustment', 'line')),
    line_id TEXT,
    field TEXT NOT NULL,
    before_value TEXT,
    after_value TEXT,
    FOREIGN KEY (document_id, revision)
        REFERENCES sale_document_revisions(document_id, revision) ON DELETE CASCADE
);

CREATE INDEX sale_document_changes_revision
    ON sale_document_changes(document_id, revision);

-- Command idempotency receipt. Same semantics as purchase_commands: a repeated
-- command with the same canonical request returns the original receipt; a
-- reused command with a different request is rejected.
CREATE TABLE sale_commands (
    command_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL REFERENCES sale_documents(id) ON DELETE CASCADE,
    request_canonical TEXT NOT NULL,
    result_revision INTEGER NOT NULL,
    local_sequence INTEGER NOT NULL,
    receipt_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

-- Serialized pending-operation record for the sale sync phase. Deliberately
-- distinct from the legacy sync_outbox markers, mirroring
-- purchase_pending_operations.
CREATE TABLE sale_pending_operations (
    operation_id TEXT PRIMARY KEY NOT NULL,
    local_sequence INTEGER NOT NULL UNIQUE CHECK (local_sequence >= 1),
    document_id TEXT NOT NULL REFERENCES sale_documents(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    base_revision INTEGER NOT NULL CHECK (base_revision >= 0),
    operation_kind TEXT NOT NULL,
    schema_marker TEXT NOT NULL,
    command_id TEXT NOT NULL,
    request_json TEXT NOT NULL,
    result_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

-- Dedicated counter row. It is updated inside the same IMMEDIATE transaction
-- as the save, so a rolled-back save leaves the counter unchanged. This is a
-- database-local order, not a global or cross-device order, mirroring
-- purchase_sequence_counters.
CREATE TABLE sale_sequence_counters (
    counter_name TEXT PRIMARY KEY NOT NULL,
    next_value INTEGER NOT NULL CHECK (next_value >= 1)
);

INSERT INTO sale_sequence_counters (counter_name, next_value)
VALUES ('sale_operation', 1);

-- Per (document, revision) frozen completion state. customer_party_id is
-- nullable because walk-in sales record no party; purchase_completions require
-- a supplier, sales do not.
CREATE TABLE sale_completions (
    document_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    base_completed_revision INTEGER,
    customer_party_id TEXT REFERENCES parties(id),
    sale_number TEXT NOT NULL,
    state_json TEXT NOT NULL,
    completed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (document_id, revision),
    FOREIGN KEY (document_id, revision) REFERENCES sale_document_revisions(document_id, revision)
);

CREATE TABLE sale_completion_commands (
    command_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL REFERENCES sale_documents(id),
    request_canonical TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

-- Bill-level customer payments. Same columns/semantics as purchase_payments:
-- edits replace the active set (void + reinsert), never append duplicates.
CREATE TABLE sale_payments (
    payment_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL REFERENCES sale_documents(id),
    method TEXT NOT NULL,
    amount TEXT NOT NULL,
    reference TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('active', 'voided')),
    created_revision INTEGER NOT NULL,
    updated_revision INTEGER NOT NULL
);

-- Per (document, revision, item) stock fact. quantity_delta is stored
-- NEGATIVE for sales (purchase_stock_movements store the positive increase),
-- so a re-completion applies only the difference from the last completed
-- revision.
CREATE TABLE sale_stock_movements (
    document_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    item_id TEXT NOT NULL REFERENCES items(id),
    quantity_delta TEXT NOT NULL,
    PRIMARY KEY (document_id, revision, item_id),
    FOREIGN KEY (document_id, revision) REFERENCES sale_document_revisions(document_id, revision)
);

-- User-defined history filter tabs (type/status/date-range/text filters as a
-- typed JSON payload). Device-local user preference persisted in the inventory
-- database. The implicit "All" tab is not stored and cannot be deleted;
-- invalid stored filter JSON falls back to "All" at read time.
CREATE TABLE history_tabs (
    id TEXT PRIMARY KEY NOT NULL,
    label TEXT NOT NULL CHECK (length(trim(label)) > 0),
    filter_json TEXT NOT NULL,
    position INTEGER NOT NULL CHECK (position >= 0),
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX history_tabs_position ON history_tabs(position);
