# Changelog

## 1.0.2

**Ledger, item search, fiscal-year sale numbering, and the navigation fix.**
Everything remains local-first and offline. The database migrates to schema 7.

- **Ledger page**: one combined book derived from completed purchases and credit
  sales only, with bill totals, per-entry payments, paid and unpaid balance, and
  a running balance per party. Walk-in cash sales never appear. Existing
  completed bills are picked up automatically; no manual backfill is needed.
- **Item search page**: find an item by name substring or barcode prefix and open
  its stock position plus every purchase/sale movement behind it. Each movement
  opens the owning document.
- **Stock page**: adds Purchased, On hand and Sold columns. Rows are clickable and
  open the document behind the item's latest stock movement.
- **History page**: adds a payment-method filter and a sale fiscal-period filter
  (`25-26 · Q1`). The Draft filter and the custom filter-tab UI are hidden while
  their storage remains intact.
- **Sale invoice numbering**: a blank sale number is allocated on completion as
  `JBH/YY-YY/NNNNN`, resetting each Indian fiscal year (April–March) and
  continuing across quarters. While the field is blank the form shows a
  read-only `Next invoice:` hint; the number is only consumed when the sale is
  saved, so abandoned drafts leave no gaps. Typed numbers are preserved.
- **Fiscal quarter** (Q1–Q4) is internal filtering metadata only; it never appears
  in an invoice number or any printed string.
- **Completion diagnostics**: the bill is now validated before payments, so an
  invalid bill (for example a bill discount larger than the items total) reports
  its real reason instead of the misleading "add a priced item" message. Payment
  validation only runs once a valid bill total exists.
- **Party saves**: a successful save turns the button solid green and reverts on
  any identity-field edit. Repeating a save links or reuses the existing party
  instead of creating duplicates. Toasts are larger elevated overlays.
- **Dates** default from the live local clock and roll forward past midnight for
  untouched purchase/sale forms and saved date ranges; edited or loaded dates are
  never overwritten.
- **Rows** are numbered compactly 1..n in the visible table order; the stable
  internal `seq` used by drafts and sync is unchanged.
- **Scrolling**: removes the nested vertical scroll on purchase and sale so the
  wheel drives a single container.
- **Barcodes** continue to auto-generate `J100000`–`J999999` when left blank.
- **Navigation sidebar** slides in again instead of taking permanent space. The
  shell owns a single sidebar listing Purchase entry, Sale entry, History, Stock,
  Ledger and Item search, plus Sync and Server while Purchase is active.
- Schema 7 adds nullable sale fiscal-period columns and a filtering index, and
  backfills them from each stored bill date inside the migration transaction.

## 1.0.1

**Sale entry, combined transaction history, and stock views.** Purchases still
increase stock; sales now decrease it. Everything remains local-first and offline.

- **Sale entry page** mirrors the purchase page: customer search (walk-in sales
  keep no party), selling-price lines that are GST-inclusive with no tax math,
  item and bill discounts, signed freight, round-off, and partial/split
  payments. Cash defaults fully paid and Credit unpaid. Drafts autosave to their
  own local UI-draft database. Completing a sale deducts stock atomically,
  records customer payments, and updates the item's selling-price default only
  when the rate was explicitly changed. Sale numbers are auto-generated and
  remain editable; duplicates are advisory and require explicit confirmation.
- **Selling below zero is allowed.** Before completion the page projects each
  item's resulting quantity and asks for an explicit "Sell anyway" when any
  item would go negative; the completion receipt also reports those items by
  name. The backend stays authoritative and never blocks the sale.
- **Combined history** lists purchase and sale bills together, newest first,
  with kind/status/date/text filters and user-defined filter tabs persisted in
  the inventory database. The built-in "All" tab cannot be deleted, and a
  corrupt saved tab falls back to All with a visible warning. Clicking a row
  opens the owning bill.
- **Stock view** shows each item's current quantity, last movement, and
  valuation in two columns — net of GST and GST-inclusive — taken from the
  frozen snapshot of the item's latest completed purchase. Never-priced items
  show "—" and a negative quantity yields a negative value.
- **Navigation**: a mouse-only app sidebar lists the four pages (Purchase entry,
  Sale entry, History, Stock) alongside the existing top tabs. The Purchase
  tab always opens the entry workspace (previously it could land on the
  Sync/Server panels when no server was configured). Switching pages keeps
  in-progress purchase and sale drafts alive.
- **Sync** now carries sales like purchases: sale drafts and completions
  produce pending operations and new sale wire kinds, so replicas apply the
  origin device's allocated sale number instead of allocating their own.
- **Database** schema migrates to version 6 (sale documents/revisions/commands,
  sale completions, payments, stock movements, and history tabs). Every client
  process on the host migrates on open, always writes a version-named
  pre-migration backup first (refusing to migrate if the backup cannot be
  written), and keeps the main database filename static.

## 1.0.0

**First stable release.** The purchase-entry workflow — supplier and item
catalogs, bill entry with live exact pricing/GST, partial payments, atomic
completion with stock and supplier facts, offline sync with an embedded LAN
server, printing history and label infrastructure — is final and validated
through the 0.1.0-alpha.1 … alpha.9 series on real usage.

Contains everything listed under **0.1.0-alpha.9** below (item renames,
quantity default, searchable dropdowns, pre-migration database snapshots,
duplicate-supplier confirmation, saved-bill toast, live phone validation).
Future feature work — sale entry and the remaining pages — continues as 1.x
releases.

## 0.1.0-alpha.9

- **Renaming an item renames the catalog record:** editing the item name on a
  linked row and pressing Update row now renames the item master itself (with
  an audit event), so the name you typed stays. Historical rows keep their
  recorded names; renaming onto another item's name is rejected. The
  barcode-based re-link still applies to unlinked rows.

- **Row edits re-link by barcode:** renaming a row in the editor deliberately
  drops its catalog link (free-typed text is a new identity), which made
  Complete bill refuse with "Item #1 is not linked". Pressing Update row now
  re-links automatically when the row's barcode still exactly matches a stored
  item — the name snaps back to the master's canonical name and the completion
  errors name the offending row ("Item #1 (…) is not linked…").

- **Quantity defaults to a real 1:** the quantity field now genuinely holds 1
  (it was an empty field that only displayed "1", so Add item failed with a
  positive-number error). Typing 2 replaces the default wholesale — `2`, never
  `12` — and blank still prices as 1. Unit-tested in the text input's
  pristine-default replacement rules.

- **Pre-migration database snapshots:** every release that upgrades the schema
  first writes a full copy of the existing database next to it, named with the
  release version doing the upgrade (for example
  `inventory.backup-v0.1.0-alpha.8.sqlite3`), then migrates the active file in
  place. The active file keeps its static name; repeated migrations keep
  separate numbered copies; a failed snapshot refuses to migrate; foreign or
  newer databases are still rejected without mutation. Verified by a new
  storage test.
- **Duplicate-supplier confirmation:** "Save supplier now" pauses with a
  confirmation panel when a catalog party with the same name *and* the same
  contact details (phone, GSTIN, email, address) already exists; saving
  proceeds only via "Save duplicate anyway". Escape cancels.
- **Saved-bill confirmation toast:** completing a purchase bill now shows a
  self-dismissing "Bill saved · payable · paid · outstanding" confirmation in
  addition to the persistent status line.
- **Live phone validation:** the phone field shows "10 digits, starting 6–9"
  progress/validity while typing, using the same rule as save-time validation
  (which was always active and is unchanged).
- **Save bill draft button removed** from the toolbar by request. The whole
  save-draft path stays wired (action, handler, draft persistence) but has no
  trigger — the Ctrl+S binding was removed with the button — so it cannot fire
  accidentally and can be re-added without new plumbing.
- **Search field reopens after dismissal:** clicking the top search field or
  pressing Ctrl+F shows the previous results again instead of an empty popup
  that required retyping.
- **ISBN/barcode dropdown:** the barcode/ISBN field now offers the same
  suggestion dropdown as the item-name field (arrow keys, Enter, click).
  Selecting one fills name, barcode, HSN and group; an exactly stored barcode
  still autofills immediately.
- **Item price prefill:** selecting an item suggestion (from either field)
  also prefills MRP and selling price from the master defaults recorded on
  that item's last completed bill. Blank defaults never overwrite typed
  values. GST percentages are not stored per item, so they still come from
  the bill's tax inputs.
- **Invoice-number dropdown:** typing in the supplier invoice-number field
  lists saved bills matching the fragment (party, invoice, date, payment
  mode). Picking one prefills the invoice number and the supplier identity
  (party link, name, phone, GSTIN, email, address) without touching the
  current bill's items, date or payments.

Validation: all isolated tests pass (purchase, storage, printing and the sync
suites); Linux debug and release builds pass; the release binary reports
version 0.1.0-alpha.9. Windows installer build is handled by the workflow with
the matching release label.

## 0.1.0-alpha.8 (master-slave-sync merged)

- **Offline sync and embedded server (from the sync line):** background sync
  client with a connect/sign-in screen, an embedded sync server with LAN
  discovery, and dedicated Sync and Server pages reached from a collapsible
  left sidebar (edge-reveal or ☰ pin). Inventory schema moves to version 5;
  databases from older builds migrate in place.
- **Invoice date defaults to today:** a new bill opens with the bill date set
  to the local database's today (dd/mm/yyyy); every new bill resets it.
- **Barcode/ISBN autofill:** typing or scanning a stored barcode/ISBN into the
  barcode field queries the item master immediately and fills the pending
  line's name, group and HSN. Rate and quantity are never guessed.
- **No automatic cash payment:** new bills start with an empty payment set.
  Rows are added only via "Add payment source" and can all be removed; an
  empty set is treated as an unpaid bill.
- **Search popup dismissal:** the saved-bill search popup closes on Escape and
  on any click outside it. Clicks inside the popup (date fields, Apply/Today/
  All dates, result rows) keep it open.
- **Payment row remove fixed:** every payment ✕ button now has its own element
  id, so removing a row works even with several payment rows on screen.

Validation: all isolated tests pass (purchase, storage, printing and the new
sync suites); Linux debug and release builds pass; the release binary reports
version 0.1.0-alpha.8. Windows installer build is handled by the workflow with
the matching release label.

## 0.1.0-alpha.7 (master-slave-sync)

- **Connect/sign-in screen:** with no configured sync server the app opens on
  the Sync page (server URL discovery, sign-in, device name) instead of the
  workspace. Escape or "Close sync" returns to Purchases, and a successful
  sign-in lands there automatically.
- **Left sidebar navigation:** a collapsible rail on the left lists the pages
  (Purchases, Sync, Server). It slides out when the cursor reaches the window's
  left edge and hides once the cursor moves into the content; the ☰ button in
  the top bar pins it open. Clicking ☰ again hides it until the edge is
  hovered again.
- **Sync and Server are separate pages:** the sync login/server forms and the
  embedded server controls (start/stop, add/revoke user) no longer push the
  purchase workspace down. They fill the main area on their own page, reached
  from the sidebar; Escape or the page's close button returns to Purchases.
- **Quieter auto-discovery:** automatic server discovery on first focus no
  longer opens the sync page; the result appears in the top-bar subtitle.
>>>>>>> feature/master-slave-sync

## 0.1.0-alpha.5

- **Fixed toggle reversion:** focused buttons now rely on GPUI's single
  Enter/Space key-up activation, so clicking/keying "Hide contact" and other
  toggles no longer flips twice. Both Enter and Space activate every button.
- **Supplier save confirmation:** saving a supplier with **Save supplier now**
  shows a self-dismissing confirmation toast as well as the persistent status.
- **Field rename:** the item-rate label and its validation message now read
  **Purchase Rate**.
- **Paged bill search:** the search dropdown opens with today's bills, loads 50
  rows at a time and appends the next 50 when the last 10 rows are reached.
  From/To plus **Apply** sets a date range; **Today** and **All dates** reset it.
  Rows are compact one-liners showing payment type, party name and invoice
  number.

## 0.1.0-alpha.4

- **GSTIN block letters:** the GSTIN field uppercases ASCII input while typing;
  restored values are normalized too.
- **Live GSTIN validation:** position-aware feedback while typing
  (progress count, immediate wrong-character error, valid/invalid at 15 chars).
- **Diagnostics:** dated log files beside the database, panic capture with
  backtrace, log-path visibility and automatic old-log pruning.
- **Headless modes:** `--version` and `--db-check` create/migrate a database,
  print schema/integrity and exit without opening a window.
- **Windows installer:** per-user NSIS setup with install-location page,
  Desktop/Start-menu shortcuts, uninstaller and data-retention protection.
- **Manual Windows workflow:** `workflow_dispatch` only; tests, native build,
  headless DB check, installer build, silent install/uninstall smoke test,
  checksums, manifest and optional prerelease publishing. Never runs on push.
- Windows build is native, so GPU shaders are embedded; no runtime shaders
  folder is required in the installed build.
- Version alignment: `Cargo.toml` is now `0.1.0-alpha.4`; the workflow refuses a
  release label that does not match.
- Includes the legacy-database migration fix from alpha.3 and all alpha.2
  validation/date/dropdown/supplier changes.

Validation: 244 isolated tests pass; Linux debug/release builds pass; the NSIS
script compiles under NSIS 3.11; headless create/migrate check passes on Linux.
The Windows runner and physical Windows GUI test remain pending.

## 0.1.0-alpha.3

Fixes the local database rejection reported on Linux:

- Databases stamped with a known older schema are now recognised even when they
  still contain obsolete barcode-reservation tables from an earlier build.
  They are migrated in place to schema 4; existing rows are preserved and the
  file is never reset or replaced.
- Verified against a copy of the real affected database: migration to schema 4,
  new completion tables present, obsolete tables retained, `integrity_check`
  returned `ok`, and a second open succeeded. The original file was not touched.
- Added a regression test for this exact legacy layout and reopen path.

Validation: 240 isolated tests pass, formatting is clean, and Linux debug/release
builds succeed. Adds a rebuilt **Linux x86-64** binary asset. **Windows was not
rebuilt** because builds are made only on explicit request; the alpha.2 Windows
binary predates this migration fix and should not be used with an older database.
Full accounting, authentication, remote sync, printing and undo remain deferred.

## 0.1.0-alpha.2

Adds prebuilt binaries for the validated alpha.1 source:

- **Windows x86-64**: portable release ZIP with the executable plus the required
  `runtime-shaders/` folder. Temporary isolated GPUI shader-path patch; Windows
  compile/PE/package verified, not runtime-tested on Windows.
- **Linux x86-64**: optimized release tarball. ELF/format and dynamic
  dependencies checked; this exact package was not launched during packaging.

Both binaries contain program code only. No shop database, UI drafts, catalogs,
exports, screenshots or credentials are included. SHA-256 hashes are listed in
the release notes and package `BUILD-INFO.txt`.

Windows will be rebuilt only when explicitly requested; this request is that
exception. Further pushes/releases remain source-only unless a new binary is
asked for.

Validation remains 239 passing isolated tests, clean formatting and a successful
Linux desktop build. Manual GUI/scanner checks and independent backups of real
data are still required. Full accounting, authentication, remote sync, label
printing and undo remain deferred.

## 0.1.0-alpha.1

- Native offline purchase entry with atomic completion, stock differences,
  supplier payable/payment facts, recoverable input GST and immutable revisions.
- Optional GSTIN-format, Indian mobile-number and email-syntax validation.
- Day-first dotted/slashed dates with two- or four-digit years (00–99 map to
  2000–2099), retaining legacy four-digit ISO dates.
- Ctrl+Backspace word deletion; field-aligned supplier/item/bill-search popups.
- Automatic new-supplier creation on completion, with no name-based merging.
- Invoice/supplier bill search without an automatic recent-drafts panel.
- Source and schema only: no shop databases, drafts, catalogs, exports,
  screenshots, local configuration or credentials are published.

Validation: 239 isolated tests pass; Linux desktop build and formatting checks
pass. GUI/input/scanner behavior remains for manual review. This is a source-only
prerelease, not a production certification. No new Windows build was requested or
made for this release. Full GL accounting, authentication, remote sync, printing
and undo remain deferred; unfinished payment preparation is session-autosaved
rather than included in named draft captures.
