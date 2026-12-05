-- Purchase v3 storage. Additive only: every v1 and v2 table and row is preserved
-- unchanged. v3 adds exactly one table, the explicit Add-item command receipt.
--
-- No catalog master is written by draft save/autosave. A master is created only
-- by the explicit Add command handled in storage.rs, which records one receipt
-- here and one audit event in the same immediate transaction.
--
-- Barcode allocation is deliberately local-only: a blank barcode asks storage to
-- pick the next local sequential `J` + six-digit code from the items table. There
-- is no server, network, device reservation or cross-device coordination; the
-- owner accepted responsibility for duplicate codes across devices. The existing
-- `items.barcode UNIQUE` constraint still prevents duplicates inside one
-- database.

CREATE TABLE purchase_item_commands (
    command_id TEXT PRIMARY KEY NOT NULL,
    request_canonical TEXT NOT NULL,
    item_id TEXT NOT NULL REFERENCES items(id),
    receipt_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
