-- Purchase sync storage v5. Additive only: every v1..v4 table and row is
-- preserved unchanged.
--
-- `sync_seen_ops` records operations already applied locally (or accepted by
-- the server) so replays are idempotent and never re-enter the pending queue.
-- `sync_conflicts` keeps one replayable reason per rejected operation while
-- leaving the original pending row intact. `sync_state` is a small key/value
-- store for the pull cursor and other non-schema sync bookkeeping.
CREATE TABLE sync_seen_ops (
    op_id TEXT PRIMARY KEY NOT NULL,
    server_seq INTEGER NOT NULL,
    applied_at_ms INTEGER NOT NULL
);

CREATE TABLE sync_conflicts (
    op_id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    reason TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    document_id TEXT,
    current_revision INTEGER,
    current_completed_revision INTEGER
);

CREATE TABLE sync_state (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
