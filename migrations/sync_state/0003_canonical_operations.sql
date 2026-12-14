-- Sync AUTH/LOG database only. Inventory migrations have a separate owner.
-- Preserve every historical payload, origin, receive time and server sequence.
-- Canonical envelope identities are backfilled and checked by the v3 runner.
ALTER TABLE sync_operations ADD COLUMN operation_canonical TEXT;
ALTER TABLE sync_operations ADD COLUMN operation_hash TEXT;
-- Opaque transport extensions preserve future sidecars without guessing their
-- financial schema. The current server writes no commercial sidecars/capability.
ALTER TABLE sync_operations ADD COLUMN envelope_extensions_json TEXT NOT NULL DEFAULT '{}';
PRAGMA user_version = 3;
