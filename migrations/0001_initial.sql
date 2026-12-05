CREATE TABLE app_users (
    id TEXT PRIMARY KEY NOT NULL,
    login_name TEXT NOT NULL COLLATE NOCASE UNIQUE,
    display_name TEXT NOT NULL CHECK (length(trim(display_name)) > 0),
    is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE devices (
    id TEXT PRIMARY KEY NOT NULL,
    display_name TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    last_seen_at_ms INTEGER
);

CREATE TABLE stores (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE,
    is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE parties (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    address TEXT,
    phone TEXT,
    gstin TEXT,
    email TEXT,
    is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    created_by_user_id TEXT REFERENCES app_users(id),
    updated_by_user_id TEXT REFERENCES app_users(id)
);

CREATE INDEX parties_name_search ON parties(name COLLATE NOCASE);

CREATE TABLE item_groups (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE CHECK (length(trim(name)) > 0),
    is_builtin INTEGER NOT NULL DEFAULT 0 CHECK (is_builtin IN (0, 1)),
    is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    created_at_ms INTEGER NOT NULL,
    created_by_user_id TEXT REFERENCES app_users(id)
);

CREATE TABLE items (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    item_group_id TEXT REFERENCES item_groups(id),
    barcode TEXT COLLATE NOCASE UNIQUE,
    hsn_code TEXT,
    is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    created_by_user_id TEXT REFERENCES app_users(id),
    updated_by_user_id TEXT REFERENCES app_users(id)
);

CREATE INDEX items_name_search ON items(name COLLATE NOCASE);

CREATE TABLE purchase_bills (
    id TEXT PRIMARY KEY NOT NULL,
    store_id TEXT REFERENCES stores(id),
    supplier_party_id TEXT REFERENCES parties(id),
    supplier_invoice_number TEXT,
    bill_date TEXT,
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'posted')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    posted_at_ms INTEGER,
    created_by_user_id TEXT REFERENCES app_users(id),
    updated_by_user_id TEXT REFERENCES app_users(id),
    created_on_device_id TEXT REFERENCES devices(id),
    updated_on_device_id TEXT REFERENCES devices(id)
);

-- Deliberately non-unique: suppliers may reuse invoice numbers.
CREATE INDEX purchase_bills_invoice_search
    ON purchase_bills(supplier_invoice_number COLLATE NOCASE);
CREATE INDEX purchase_bills_supplier_search
    ON purchase_bills(supplier_party_id, supplier_invoice_number COLLATE NOCASE);

CREATE TABLE purchase_lines (
    id TEXT PRIMARY KEY NOT NULL,
    purchase_bill_id TEXT NOT NULL REFERENCES purchase_bills(id) ON DELETE CASCADE,
    line_number INTEGER NOT NULL CHECK (line_number > 0),
    item_id TEXT NOT NULL REFERENCES items(id),
    item_name_snapshot TEXT NOT NULL,
    barcode_snapshot TEXT,
    hsn_code_snapshot TEXT,
    quantity_input TEXT NOT NULL CHECK (length(trim(quantity_input)) > 0),
    sticker_quantity INTEGER CHECK (sticker_quantity IS NULL OR sticker_quantity >= 0),
    created_at_ms INTEGER NOT NULL,
    created_by_user_id TEXT REFERENCES app_users(id),
    UNIQUE (purchase_bill_id, line_number)
);

CREATE TABLE audit_events (
    id TEXT PRIMARY KEY NOT NULL,
    entity_type TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    details TEXT NOT NULL,
    occurred_at_ms INTEGER NOT NULL,
    actor_user_id TEXT REFERENCES app_users(id),
    device_id TEXT REFERENCES devices(id)
);

CREATE INDEX audit_events_entity_history
    ON audit_events(entity_type, entity_id, revision);

CREATE TABLE sync_outbox (
    id TEXT PRIMARY KEY NOT NULL,
    audit_event_id TEXT NOT NULL REFERENCES audit_events(id),
    created_at_ms INTEGER NOT NULL,
    acknowledged_at_ms INTEGER,
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    last_error TEXT
);

CREATE INDEX sync_outbox_pending ON sync_outbox(acknowledged_at_ms, created_at_ms);
