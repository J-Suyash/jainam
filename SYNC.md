# Master sync server

Status: **implemented foundation**. This is an offline-first, server-ordered
replication design, not a read-only slave app. Devices keep working without a
server; the server orders operations and is the canonical authority.

## Why this model

The shop requires offline bill completion, so a strict read-only slave cannot
work. Each device is a full replica that creates explicit operations offline.
On reconnect it pushes queued operations and pulls the server's ordered log.
The server never silently overwrites a conflicting device: stale operations are
rejected and the local values remain.

## Topology

```text
 counter A ── HTTP/JSON ──┐
 counter B ── HTTP/JSON ──┼── master sync server ── sync-state.sqlite3
 counter C ── HTTP/JSON ──┘                        └── inventory.sqlite3
```

- `sync-state.sqlite3`: users, devices, hashed tokens, login attempts, immutable
  operation log, and the server sequence.
- `inventory.sqlite3`: authoritative business database using the same schema and
  completion logic as the desktop app.
- Both files are business data. Never commit them or place them on a network
  share.

## What is replicated

- Explicit typed drafts (`document.create`, `document.edit`)
- Completed purchases (`purchase.complete`, `purchase.completed_edit`)
- Parties and items referenced by those operations, ensured with their original
  UUIDs
- Audit attribution from the authenticated user/device

Derived facts are replayed through the same `LocalStore` transaction, never
copied as counters:

- stock quantities/movements
- supplier payable and payment facts
- recoverable input GST register
- item HSN/MRP/selling defaults

Not replicated: raw keystroke autosave, print history, local UI settings,
passwords/PINs, binaries, or any shop data in the repository.

Drafts are included so document revision numbers stay aligned after a completed
bill is edited and completed again. Raw autosave remains local-only.

## Protocol

Base path: `/v1`. JSON over HTTP/1.1. `jainam.sync.v1`.

| Endpoint | Auth | Purpose |
|---|---|---|
| `GET /health` | no | liveness |
| `POST /v1/login` | no | login + device registration |
| `POST /v1/push` | bearer | push up to 200 operations |
| `GET /v1/pull?after=N&limit=200` | bearer | pull ordered operations |
| `GET /v1/status` | bearer | server sequence and counts |

An operation is immutable:

```json
{"op_id":"UUID","kind":"purchase.complete","payload":{ }}
```

- `op_id` is the existing command UUID and is unique server-wide.
- Same id + same payload is idempotent.
- Same id + different payload is rejected.
- Each operation carries the content hash of the revision it was based on, so a
  matching revision number with different content is rejected.
- The server assigns `server_seq`; client timestamps are advisory only.
- Push returns per-operation `accepted` or `conflicts`.
- Pull replays operations in `server_seq` order and pages by both count and
  response bytes.

## Authentication

- Login name + 6–12 digit PIN.
- PIN hashed with PBKDF2-HMAC-SHA256 (210,000 iterations), random per-user salt.
- Opaque 32-byte bearer token, stored hashed, device-bound, 30-day expiry.
- Five failed attempts within 15 minutes lock that login temporarily.
- No default account. Create users with `add-user`.
- Revocation is enforced at sync time; local changes are never deleted.
- Plain HTTP is for a trusted LAN only. Put Caddy/nginx TLS in front before using
  any untrusted network.

The desktop app remains usable offline. Sync authentication does not gate local
entry.

## Conflicts

- Server checks the expected revision **and a content hash of the base revision**.
  A stale operation is rejected with `stale_revision`, `stale_completion` or
  `stale_base` and the current server revision. Nothing is written.
- Once one operation for a document conflicts, every later operation for that
  document is quarantined until the user clears/retries that document. A second
  edit with a matching revision number cannot overwrite the other branch.
- The client records the conflict, keeps local input, and excludes the whole
  document branch from automatic retries.
- Pulled operations that cannot apply are also recorded with their full payload
  and origin. `retry-conflicts` re-applies them after review.
- Barcode owned by another item is a `catalog_conflict`; no automatic rename or
  merge.
- There is no last-write-wins and no automatic three-way merge yet. The server
  and clients retain history needed for a later review UI; the conflict list
  shows the server's current revisions.

## Desktop server host and discovery

The same desktop application hosts the server:

- **Server** in the navigation bar opens bind IP, HTTP port, discovery port,
  server name, state DB and inventory DB settings.
- **Start server** runs the HTTP listener and LAN discovery in the background.
  The inventory path defaults to this app's local database, so the same page can
  continue creating and editing purchases.
- **Add user** and **Revoke user** manage server logins while it is running.
  PINs are hashed by the server and cleared from the form.
- **Stop server** stops both listeners; local data is unchanged.

The host's own purchases reach other counters only after the host client syncs
to its own server (the Server panel fills the local Sync URL; sign in and press
Sync now). Remote operations applied by the server become visible in the host
page after reopening/searching the bill.

On startup, if no server is saved, the client broadcasts on UDP discovery port
**8788**. A running server replies with its name and HTTP port; the Sync panel is
opened with the address prefilled and the user continues with the PIN. If no
server answers, the panel opens with manual IP/port entry. **Find server** reruns
discovery at any time. A server using a non-default discovery port must be
entered manually.

## Desktop sync panel

The purchase page has a **Sync** button in the navigation bar. It opens an
inline panel for server URL, user ID, PIN, and device name.

- **Sign in** authenticates and caches only the device token; the PIN is cleared
  from the field and never written to SQLite or the raw draft snapshot.
- **Sync now** uses the cached token when valid, otherwise the entered PIN.
- **Sign out** clears the token but keeps all local bills, drafts, pending
  operations and conflicts.
- **Retry conflicts** reapplies reviewed pulled operations; it never claims a
  three-way merge.
- Login/sync run on GPUI's background executor. The open bill is not silently
  replaced; reopen/search bills to see remote changes.
- The navigation subtitle shows cached signed-in/expired/signed-out state plus
  pending and conflict counts.

Local app use remains unauthenticated by design until the separate offline PIN
verifier/login gate is implemented.

## Setup

Build the server and client:

```sh
cargo build --release --features sync-server --bin jainam-sync-server
cargo build --release --features sync --bin jainam-sync
```

Create a user on the server machine. Prefer the environment variable so the PIN
does not appear in shell history:

```sh
read -rsp "Server PIN: " JAINAM_SYNC_PIN; echo
./jainam-sync-server \
  --state /srv/jainam/sync-state.sqlite3 \
  --inventory /srv/jainam/inventory.sqlite3 \
  add-user owner --display "Shop owner"
unset JAINAM_SYNC_PIN
```

Run the server:

```sh
./jainam-sync-server \
  --state /srv/jainam/sync-state.sqlite3 \
  --inventory /srv/jainam/inventory.sqlite3 \
  serve --bind 0.0.0.0:8787
```

`0.0.0.0` exposes the service on the LAN; restrict it with a firewall. The
default bind is `127.0.0.1:8787`.

Sync a device:

```sh
read -rsp "Server PIN: " JAINAM_SYNC_PIN; echo
./jainam-sync \
  --db ~/.local/share/jainam-book-house/inventory.sqlite3 \
  --server http://192.168.1.10:8787 \
  --login owner \
  sync
unset JAINAM_SYNC_PIN
```

Other commands: `login`, `status`, `conflicts`, `retry-conflicts`, `clear-conflict OP_ID`.

`retry-conflicts` re-applies pulled operations whose local conflict has been
resolved. Push-side conflicts contain a local request that the server rejected;
they must be reviewed and resolved locally before clearing and re-syncing.
`clear-conflict` refuses pulled conflicts because their stored payload is the
only local copy; use `retry-conflicts` for those. Clearing a push conflict
unblocks that document branch for a deliberate retry.

Create/revoke users on the server:

```sh
./jainam-sync-server --state ... --inventory ... revoke-user owner
```

Revocation deactivates the user and invalidates active tokens; already queued
local operations are retained.

`jainam-sync` stores the bearer token and device UUID in the local inventory
database's `sync_state` table. It never stores the PIN. The default server URL
and login can be stored there after the first run.

## Bootstrap and recovery

- A new device starts at cursor 0 and replays the full server log. This rebuilds
  the business database from immutable operations.
- Keep independent backups of both server SQLite files. Synced replicas are not
  backups.
- The operation log grows forever in this foundation. Snapshot/compaction is a
  later optimisation before very large histories.
- The operation log is append-only through the API but is not cryptographically
  tamper-proof. Protect the server machine and backups.
- If the server is unavailable, devices continue locally and queue operations.
- The inventory effect and the server operation log are separate SQLite files, so
  they cannot commit atomically. A crash between them can leave the effect
  applied but unlogged; the client still has the pending operation and retrying
  heals it because command IDs and seen markers are idempotent. Back up both
  files together.

## Limits

- 16 MiB request body; 4 MiB per operation; 8 MiB soft pull page.
- 8 KiB per HTTP line, 64 KiB total headers, 64 concurrent connections.
- 30-second socket timeouts.
- 6–12 digit PIN, 210k PBKDF2 iterations, five failures per login in 15
  minutes, opaque 30-day device-bound tokens.
- Server state/inventory files are set to mode 0600 on Unix; the client inventory
  is also 0600 when opened by the library.
- Login hashing is serialized with the server's single write lock, and the
  per-login lockout can itself be abused for availability. Keep this on the
  trusted shop LAN; add per-IP throttling and a larger deployment before exposing
  it further.

## Deliberate limits of this increment

- CLI first; the GPUI sync/login panel, offline local PIN verifier and three-way
  conflict review are not yet wired.
- TLS termination is external.
- No role-based access: every authenticated shop user may sync all data.
- No standalone catalog-only sync yet; parties/items are synced when referenced
  by a saved draft or completion.
- A new device replays the whole log; there is no snapshot bootstrap yet.
- Completions created before this sync increment may have a stored canonical
  request without the deterministic supplier id. New completions include it;
  only a retry of an old completed command on the same device can report a
  command-reuse error.
- Full GL accounting, printing, undo and independent backups remain deferred.
- No Windows build is produced by this feature.
