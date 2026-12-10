# Jainam Book House inventory

Native Rust/GPUI inventory application for Jainam Book House — purchase entry, sale entry, combined transaction history, and stock views — laid out for approximately 1366×768 desktop monitors.

The page has editable supplier and item details, percentage or per-unit rupee discounts, mirrored SGST/CGST or exclusive IGST, separate manual MRP/selling price, and immediate price previews. Bill adjustments do not change item rates. Raw session inputs are saved in a separate local UI-draft SQLite database; named typed purchase drafts can be saved to and reopened from the inventory database. Neither draft save posts stock or accounts. New items are created only on explicit Add; blank local barcodes use the next `J` + six-digit code beginning at `J100000`.

The **sale entry** page mirrors purchase entry for the customer side: customer search or walk-in sales, selling-price lines that are already GST-inclusive (no tax math), item and bill discounts, freight and round-off, and partial/split payments, with its own local draft database. Completing a sale deducts stock atomically and records customer payments; the page warns (never blocks) when a sale would take an item below zero. A combined **History** page lists purchase and sale bills together with user-defined filter tabs, and a **Stock** page shows quantity, last movement, and valuation both net of GST and GST-inclusive. A left sidebar and the top tabs switch between the four pages without losing in-progress drafts.

**Complete bill** atomically saves a frozen purchase revision, updates local stock, records supplier payable/payments and recoverable input GST, and updates item HSN/MRP/selling defaults. Cash defaults fully paid and Credit unpaid; partial and split-source payments are editable. Completed bills can be revised: only differences from the last completion affect stock/balances, and prior revisions remain in History. Duplicate invoices require confirmation. Full accounting is marked **pending**; no server is required.

New suppliers are saved and linked automatically inside bill completion; the separate supplier-save button is optional. Existing suppliers must be selected explicitly rather than merged by name. Nonblank GSTIN, 10-digit Indian mobile number, and email are validated on supplier save/completion; all three are optional. GSTIN is trimmed/uppercased and checked against the required format, not verified online or checked against a checksum algorithm. Dates accept day-first dotted/slashed two- or four-digit years; `26` means `2026` (two-digit years map to 2000–2099). Autocomplete popups align to their own input; saved bills are searched by invoice or supplier, without a recent-drafts list.

## Run

```sh
cargo run --features desktop
```

### Windows

Requirements:

- Windows 10 or 11, 64-bit, with a working Direct3D 11 GPU driver.
- Microsoft Visual C++ 2015–2022 Redistributable (x64) if
  `VCRUNTIME140.dll` is not already installed:
  <https://aka.ms/vs/17/release/vc_redist.x64.exe>.
- No Python, Node.js, .NET, Rust toolchain, SDK, or separate shader files are
  needed for the packaged build.

Recommended: run `jainam-book-house-setup-<version>.exe` from the GitHub
release. It is per-user (no admin), lets you choose the install folder, creates
Desktop and Start-menu shortcuts, and includes an uninstaller. The build is not
code-signed, so SmartScreen may show “Unknown publisher”; choose **More info →
Run anyway** only if you downloaded it from this repository.

Portable alternative: extract `jainam-book-house-portable-<version>.zip` and run
`jainam-inventory.exe`. The standalone `jainam-inventory-<version>.exe` also runs
without installation.

The Windows build is a console-subsystem executable, so a console window
accompanies the UI; closing it closes the application. Uninstalling keeps your
database.

### Linux

Download `jainam-linux-v<version>.tar.gz`, then:

```sh
tar -xzf jainam-linux-v<version>.tar.gz
./jainam-linux-v<version>/jainam-inventory
```

Requirements: 64-bit Linux with X11/XCB, `xkbcommon`, and a GPU driver supported
by GPUI. No root installation is needed.

### Diagnostics

Logs are written under the data directory in `logs/`. Headless checks do not open
a window:

```sh
jainam-inventory --version
jainam-inventory --db-check
jainam-inventory --db-check --db-path /path/to/inventory.sqlite3
```

The local database and missing parent directories are created automatically in the platform's app-data directory. Set `JAINAM_DB_PATH` to reuse a particular existing file. An open failure shows the exact error/path with **Retry local database**; it never resets the file or silently switches to another database. Raw session autosave is a separate sibling SQLite file.

## Diagnostics and headless mode

- Logs: `<data directory>/logs/jainam-YYYY-MM-DD.log` (Windows:
  `%LOCALAPPDATA%\JainamBookHouse\logs`). Set `JAINAM_LOG_DIR` to override.
  Startup, database open/migration, schema and integrity results, completion
  errors and panics are recorded. No bill contents, contacts or credentials are logged.
- `jainam-inventory --version`
- `jainam-inventory --db-check [--db-path PATH]` — creates/migrates and verifies a
  database, prints schema and integrity, exits without opening a window.
- `jainam-inventory --help`

Windows builds/installers are produced by the manually triggered
`.github/workflows/windows-release.yml` workflow, never by a push. The installer
is per-user, offers an install-location page, creates Desktop and Start-menu
shortcuts, keeps business data on uninstall, and is smoke-tested silently in CI.

Run the storage, exact-money, and pricing tests without desktop system dependencies:

```sh
cargo test --lib
```

## Keyboard

- `Tab` / `Shift+Tab`: move between inputs and controls.
- `Enter` in barcode: move to item name, never add or post automatically.
- `Ctrl+Enter`: explicitly add the current item.
- `Ctrl+F`: invoice search. `Ctrl+S`: save the local draft.
- `Ctrl+Backspace`: delete the previous word (or selection). `Ctrl+A`, then Backspace: clear the field.
- Normal typing, minus signs, decimal points, arrows, selection and clipboard shortcuts remain text-editing operations.

## Still unfinished

Full double-entry accounting/opening balances, user-facing undo, multi-device conflict review UI, GUI login, and label printing are not implemented. The master sync server/client foundation (PIN auth, ordered operation log, stale-branch rejection) is available behind the `sync`/`sync-server` features. Supplier balances currently cover this app's completed purchases/payments only, not opening balances or a full general ledger. Payment edits in an unfinished bill remain in raw session autosave until completion; named draft save does not yet include payment preparation. Cross-device duplicate barcodes are handled by the owner. Windows packages are compile-verified, not Windows runtime-tested; GUI/input testing is manual.

## Sync server

The offline-first master sync foundation is in [SYNC.md](SYNC.md). Build the server/client with:

```sh
cargo build --release --features sync-server --bin jainam-sync-server
cargo build --release --features sync --bin jainam-sync
```

The same desktop app can also host the server: the **Server** panel configures bind IP, HTTP/discovery ports and database paths, starts/stops the listener, and adds/revokes users. On startup, a client with no saved server broadcasts on UDP `8788` to find one; if none answers, the Sync panel opens for manual IP/port entry. The server inventory defaults to the host app's local database, so the host can still create and edit purchases; the host must sync to its own server to publish those changes to other counters.

## Repository privacy and releases

Only application source, schema/migrations, build helpers and synthetic tests are published. No SQLite files, session drafts, shop records, exports, reference catalogs, screenshots or credentials are included. The [migrations](migrations/) create a fresh local database; they do not contain shop data. Local planning documents and agent settings are not published.

Releases carry the version label they were validated under (pre-1.0 releases
were prereleases; 1.0.0 is the first stable label). Windows builds are made **only on explicit request**, never automatically on push or release. The current source release does not bundle an older Windows binary.
