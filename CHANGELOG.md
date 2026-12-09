# Changelog

## 0.1.0-alpha.8

- **Bill date defaults to today:** a new bill (fresh start or **Start new bill**)
  fills the supplier bill date with the shop's local today (`dd/mm/yyyy`), so
  the date no longer has to be typed. Reopened bills keep their stored date.
- **Barcode / ISBN autofill:** typing or scanning a barcode that exactly matches
  a stored catalog item immediately fills the item name, barcode, HSN and group
  on the line editor. Unknown codes leave everything untouched.
- **No automatic Cash payment row:** payment rows now start empty (zero paid /
  credit). The untouched default Cash row is no longer re-created on a new bill,
  a mode switch or reopening a draft, and old sessions' untouched auto row is
  dropped once. Add rows explicitly with **Add payment source**.
- **Payment row remove fixed:** every payment ✕ button now has its own element
  id, so removing a row works even with several payment rows on screen.
- **Search popup closes properly:** Escape and a click anywhere outside now
  dismiss the saved-bill search popup; clicks inside still open bills and use
  the date-range buttons as before.

Validation: all isolated tests pass; Linux debug and release builds pass; the
release binary reports version 0.1.0-alpha.8. Windows installer build is
handled by the workflow with the matching release label.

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
