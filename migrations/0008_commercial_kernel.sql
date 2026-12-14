-- Internal commercial kernel. ADDITIVE ONLY; no inferred returns, cash, notes,
-- authentication or revaluation of any legacy invoice/price/payment/stock.
-- Raw executed evidence is addressable by ACTION, not strict document/number
-- identity: collisions/unresolved FKs must survive authoritative ingestion.
-- Financial eligibility is separate, immutable recognition plus projections.

CREATE TABLE commercial_operations (
    action_id TEXT PRIMARY KEY NOT NULL,
    authority_id TEXT NOT NULL,
    operation_kind TEXT NOT NULL,
    request_canonical TEXT NOT NULL,
    action_canonical TEXT NOT NULL,
    action_hash TEXT NOT NULL,
    local_receipt_json TEXT NOT NULL,
    recorded_context_json TEXT NOT NULL,
    local_sequence INTEGER UNIQUE,
    locally_recorded INTEGER NOT NULL CHECK (locally_recorded IN (0,1)),
    recorded_at_ms INTEGER NOT NULL,
    CHECK (local_sequence IS NULL OR local_sequence >= 1)
);

CREATE TABLE commercial_sequences (
    name TEXT PRIMARY KEY NOT NULL,
    next_value INTEGER NOT NULL CHECK (next_value >= 1)
);
INSERT INTO commercial_sequences VALUES ('local_action',1), ('authoritative_ingest',1);

-- Never overwrite the origin receipt with this sidecar, including origin pull.
CREATE TABLE commercial_replay_receipts (
    action_id TEXT PRIMARY KEY NOT NULL REFERENCES commercial_operations(action_id),
    action_hash TEXT NOT NULL,
    receipt_canonical TEXT NOT NULL,
    decision_hash TEXT NOT NULL,
    ingest_ordinal INTEGER NOT NULL UNIQUE CHECK (ingest_ordinal >= 1)
);

CREATE TABLE commercial_draft_documents (
    document_id TEXT PRIMARY KEY NOT NULL,
    current_revision INTEGER NOT NULL CHECK (current_revision >= 1),
    issued_action_id TEXT REFERENCES commercial_operations(action_id)
);
CREATE TABLE commercial_draft_revisions (
    document_id TEXT NOT NULL REFERENCES commercial_draft_documents(document_id),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    action_id TEXT NOT NULL UNIQUE REFERENCES commercial_operations(action_id),
    capture_json TEXT NOT NULL,
    PRIMARY KEY (document_id, revision)
);

CREATE TABLE commercial_promises (
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    promise_id TEXT NOT NULL,
    document_id TEXT NOT NULL,
    note_id TEXT NOT NULL,
    origin_revision INTEGER NOT NULL CHECK (origin_revision >= 1),
    issuance_hash TEXT NOT NULL,
    number_text TEXT NOT NULL,
    party_id TEXT NOT NULL,
    amount TEXT NOT NULL,
    promise_json TEXT NOT NULL,
    PRIMARY KEY (action_id, promise_id)
);
CREATE INDEX commercial_promises_note ON commercial_promises(note_id);
CREATE INDEX commercial_promises_document ON commercial_promises(document_id);
CREATE INDEX commercial_promises_number ON commercial_promises(number_text);

CREATE TABLE commercial_money_facts (
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    fact_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    fact_json TEXT NOT NULL,
    PRIMARY KEY (action_id, fact_id)
);
CREATE INDEX commercial_money_entry ON commercial_money_facts(entry_id);

CREATE TABLE commercial_claims (
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    claim_id TEXT NOT NULL,
    claim_kind TEXT NOT NULL,
    bill_kind TEXT,
    bill_document_id TEXT,
    note_id TEXT,
    reverses_entry_id TEXT,
    requested_amount TEXT NOT NULL,
    claim_json TEXT NOT NULL,
    PRIMARY KEY (action_id, claim_id)
);
CREATE INDEX commercial_claims_bill ON commercial_claims(bill_kind,bill_document_id);
CREATE INDEX commercial_claims_note ON commercial_claims(note_id);
CREATE INDEX commercial_claims_reversal ON commercial_claims(reverses_entry_id);

-- Stable mapping permits later legacy completion execution reports to dedupe by
-- ORIGINAL operation/effect, not report or transport action ID. No legacy backfill.
CREATE TABLE commercial_fact_links (
    original_operation_id TEXT NOT NULL,
    effect_key TEXT NOT NULL,
    fact_id TEXT NOT NULL UNIQUE,
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    PRIMARY KEY (original_operation_id,effect_key)
);

-- Confirmed decisions and local provisional recognition coexist. Import retires
-- only its action's provisional rows; server reads confirmed rows exclusively.
CREATE TABLE commercial_claim_decisions (
    action_id TEXT NOT NULL,
    claim_id TEXT NOT NULL,
    projection TEXT NOT NULL CHECK (projection IN ('confirmed','provisional')),
    recognized_amount TEXT NOT NULL,
    disputed_amount TEXT NOT NULL,
    held_backed_amount TEXT NOT NULL,
    capacity_excess_amount TEXT NOT NULL,
    decision_json TEXT NOT NULL,
    PRIMARY KEY (action_id,claim_id,projection),
    FOREIGN KEY (action_id,claim_id) REFERENCES commercial_claims(action_id,claim_id)
);

-- Strict REGISTRIES below never block storage of colliding RAW promises/claims.
CREATE TABLE commercial_recognized_notes (
    projection TEXT NOT NULL CHECK (projection IN ('confirmed','provisional')),
    note_id TEXT NOT NULL,
    document_id TEXT NOT NULL,
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    issuance_hash TEXT NOT NULL,
    PRIMARY KEY (projection,note_id),
    UNIQUE (projection,document_id)
);
CREATE TABLE commercial_recognized_numbers (
    projection TEXT NOT NULL CHECK (projection IN ('confirmed','provisional')),
    authority_id TEXT NOT NULL,
    rendered_number TEXT NOT NULL,
    counter_id TEXT NOT NULL,
    fiscal_year_start INTEGER NOT NULL,
    serial INTEGER NOT NULL,
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    PRIMARY KEY (projection,authority_id,rendered_number),
    UNIQUE (projection,counter_id,fiscal_year_start,serial)
);
CREATE TABLE commercial_recognized_entries (
    projection TEXT NOT NULL CHECK (projection IN ('confirmed','provisional')),
    entry_id TEXT NOT NULL,
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    PRIMARY KEY (projection,entry_id)
);
CREATE TABLE commercial_recognized_reversals (
    projection TEXT NOT NULL CHECK (projection IN ('confirmed','provisional')),
    original_entry_id TEXT NOT NULL,
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    PRIMARY KEY (projection,original_entry_id)
);
-- Adjustment cancellation identity is intentionally NOT settlement reversal or
-- a disputed case withdrawal. Whole-entry subsets may be reversed separately.
CREATE TABLE commercial_adjustment_cancellations (
    projection TEXT NOT NULL CHECK (projection IN ('confirmed','provisional')),
    issuance_action_id TEXT NOT NULL,
    cancellation_action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    PRIMARY KEY (projection,issuance_action_id)
);

CREATE TABLE commercial_counters (
    projection TEXT NOT NULL CHECK (projection IN ('confirmed','provisional')),
    counter_id TEXT NOT NULL,
    authority_id TEXT NOT NULL,
    issuer_instance_id TEXT NOT NULL,
    code TEXT NOT NULL,
    binding_json TEXT NOT NULL,
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    PRIMARY KEY (projection,counter_id),
    UNIQUE (projection,authority_id,code)
);
CREATE TABLE commercial_number_sequences (
    counter_id TEXT NOT NULL,
    fiscal_year_start INTEGER NOT NULL,
    next_value INTEGER NOT NULL CHECK (next_value >= 1 AND next_value <= 100000),
    PRIMARY KEY (counter_id,fiscal_year_start)
);

CREATE TABLE commercial_action_dependencies (
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    parent_action_id TEXT NOT NULL,
    parent_hash TEXT NOT NULL,
    PRIMARY KEY (action_id,parent_action_id)
);
CREATE TABLE commercial_action_resources (
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    resource_key TEXT NOT NULL,
    observed_basis_hash TEXT,
    PRIMARY KEY (action_id,resource_key)
);
CREATE INDEX commercial_resource_actions ON commercial_action_resources(resource_key,action_id);
CREATE TABLE commercial_resource_heads (
    projection TEXT NOT NULL CHECK (projection IN ('confirmed','provisional')),
    resource_key TEXT NOT NULL,
    basis_hash TEXT NOT NULL,
    PRIMARY KEY (projection,resource_key)
);
CREATE TABLE commercial_cases (
    projection TEXT NOT NULL CHECK (projection IN ('confirmed','provisional')),
    case_id TEXT NOT NULL,
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    case_json TEXT NOT NULL,
    closed_by_action_id TEXT REFERENCES commercial_operations(action_id),
    PRIMARY KEY (projection,case_id)
);
CREATE TABLE commercial_case_resources (
    projection TEXT NOT NULL,
    case_id TEXT NOT NULL,
    resource_key TEXT NOT NULL,
    PRIMARY KEY (projection,case_id,resource_key),
    FOREIGN KEY (projection,case_id) REFERENCES commercial_cases(projection,case_id)
);
CREATE INDEX commercial_blocked_resources ON commercial_case_resources(projection,resource_key,case_id);
CREATE TABLE commercial_case_events (
    action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    case_id TEXT NOT NULL,
    event_kind TEXT NOT NULL,
    event_json TEXT NOT NULL,
    PRIMARY KEY (action_id,case_id,event_kind)
);

-- Sync transport owns reads/writes to these delivery relations, NOT arithmetic.
-- ACK delivery does not mean authoritative financial recognition.
CREATE TABLE commercial_outbox (
    action_id TEXT PRIMARY KEY NOT NULL REFERENCES commercial_operations(action_id),
    enqueue_ordinal INTEGER NOT NULL UNIQUE,
    delivered_at_ms INTEGER
);
CREATE TABLE commercial_publish_outbox (
    action_id TEXT PRIMARY KEY NOT NULL REFERENCES commercial_operations(action_id),
    ingest_ordinal INTEGER NOT NULL UNIQUE,
    record_canonical TEXT NOT NULL,
    published_server_sequence INTEGER
);
CREATE TABLE commercial_inbox (
    server_sequence INTEGER PRIMARY KEY NOT NULL,
    action_id TEXT NOT NULL UNIQUE,
    envelope_canonical TEXT NOT NULL,
    envelope_hash TEXT NOT NULL,
    received_at_ms INTEGER NOT NULL,
    applied_at_ms INTEGER,
    error_code TEXT
);
CREATE TABLE commercial_transport_progress (
    progress_key TEXT PRIMARY KEY NOT NULL,
    progress_value INTEGER NOT NULL
);
CREATE TABLE commercial_bundles (
    parent_action_id TEXT NOT NULL REFERENCES commercial_operations(action_id),
    child_command_id TEXT NOT NULL UNIQUE,
    child_kind TEXT NOT NULL,
    PRIMARY KEY (parent_action_id,child_command_id)
);

-- Ordinary purchase/sale transport journal owned by sync. Identity-only queue,
-- immutable publication/inbox evidence and full-envelope progress live here;
-- financial projections remain in the commercial kernel and are never inferred
-- from an envelope. No FK to strict commercial registries: unsupported sidecars
-- must remain durable without executing a financial projection.
CREATE TABLE sync_transport_queue (
    enqueue_ordinal INTEGER PRIMARY KEY AUTOINCREMENT,
    op_id TEXT NOT NULL UNIQUE,
    source TEXT NOT NULL CHECK (source IN ('purchase','sale')),
    document_id TEXT NOT NULL,
    result_revision INTEGER NOT NULL CHECK (result_revision >= 1),
    operation_canonical TEXT,
    operation_hash TEXT,
    dependencies_frozen INTEGER NOT NULL DEFAULT 0 CHECK (dependencies_frozen IN (0,1)),
    error_code TEXT,
    UNIQUE(source, document_id, result_revision),
    CHECK ((operation_canonical IS NULL) = (operation_hash IS NULL))
);
CREATE TABLE sync_transport_dependencies (
    op_id TEXT NOT NULL REFERENCES sync_transport_queue(op_id),
    parent_op_id TEXT NOT NULL,
    parent_operation_hash TEXT NOT NULL,
    PRIMARY KEY(op_id,parent_op_id)
);
CREATE TABLE sync_transport_publications (
    publication_ordinal INTEGER PRIMARY KEY AUTOINCREMENT,
    op_id TEXT NOT NULL UNIQUE,
    operation_canonical TEXT NOT NULL,
    operation_hash TEXT NOT NULL,
    origin_json TEXT NOT NULL,
    received_at_ms INTEGER NOT NULL,
    extensions_json TEXT NOT NULL DEFAULT '{}',
    published_server_seq INTEGER UNIQUE CHECK (published_server_seq > 0)
);
CREATE TABLE sync_transport_inbox (
    server_seq INTEGER PRIMARY KEY CHECK (server_seq > 0),
    op_id TEXT NOT NULL UNIQUE,
    envelope_canonical TEXT NOT NULL,
    envelope_hash TEXT NOT NULL,
    received_at_ms INTEGER NOT NULL,
    applied_at_ms INTEGER,
    error_code TEXT
);
CREATE TABLE sync_transport_progress (
    progress_key TEXT PRIMARY KEY NOT NULL CHECK (progress_key IN ('received','applied')),
    progress_value INTEGER NOT NULL CHECK (progress_value >= 0)
);
INSERT INTO sync_transport_progress VALUES ('received',0),('applied',0);

-- Backfill existing pending ordinary operations by the migration tie-break
-- order. This captures identity/ordinal only; sync freezes the canonical
-- operation and hashed causal parents later from immutable revision rows.
-- The old per-family local sequences remain intact and are never compared for
-- new entries; enqueue_ordinal is the shared database order from now on.
INSERT INTO sync_transport_queue(op_id,source,document_id,result_revision)
SELECT op_id,source,document_id,result_revision FROM (
    SELECT command_id AS op_id,
           created_at_ms AS created_at,
           local_sequence AS local_seq,
           'purchase' AS source,
           document_id AS document_id,
           revision AS result_revision
      FROM purchase_pending_operations
    UNION ALL
    SELECT command_id,
           created_at_ms,
           local_sequence,
           'sale',
           document_id,
           revision
      FROM sale_pending_operations
)
ORDER BY created_at, source, local_seq, op_id;

-- Every locally written pending row takes the next shared enqueue ordinal in
-- the SAME transaction as its draft/completion write. Rollback removes both.
CREATE TRIGGER sync_transport_enqueue_purchase
AFTER INSERT ON purchase_pending_operations
BEGIN
    INSERT INTO sync_transport_queue(op_id,source,document_id,result_revision)
    VALUES(NEW.command_id,'purchase',NEW.document_id,NEW.revision);
END;
CREATE TRIGGER sync_transport_enqueue_sale
AFTER INSERT ON sale_pending_operations
BEGIN
    INSERT INTO sync_transport_queue(op_id,source,document_id,result_revision)
    VALUES(NEW.command_id,'sale',NEW.document_id,NEW.revision);
END;
