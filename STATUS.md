# Jainam Book House — status, decisions and operating notes

Updated: 2026-12-10 · app version `1.0.1`

This file records the current plan and the answers already given by the owner so
work does not drift. It contains no business data.

## Current product boundary

Working locally, offline, with a native GPUI desktop UI:

- purchase entry, live exact pricing/GST, partial/split payments;
- sale entry with customers or walk-ins, GST-inclusive selling price, partial/split payments, and an explicit negative-stock confirmation;
- atomic **Complete bill** (stock, supplier payable/payment facts, recoverable
  input GST, item defaults, immutable revisions);
- sale completion that deducts stock atomically, records customer payments, and
  applies only the difference from the last completed revision;
- combined purchase-and-sale history with user-defined, persisted filter tabs;
- per-item stock view with quantity, last movement, and net-of-GST plus
  GST-inclusive valuation from the latest completed purchase;
- offline sync covering both purchases and sales;
- audited completion edits that apply only differences from the last completed
  revision;
- named drafts, reopen, invoice **or supplier** search (no recent-drafts panel);
- optional GSTIN/mobile/email validation;
- GSTIN is forced to capitals while typing and validated live by position;
- flexible day-first dates (two- or four-digit years; `26` → 2026);
- Ctrl+Backspace word deletion;
- field-aligned supplier/item/search popups;
- automatic supplier creation on completion (no name-based merging);
- automatic local database creation and in-place migration of known legacy
  layouts, including the obsolete barcode-reservation tables;
- dated diagnostic logs and headless `--db-check`.

Not implemented: full general-ledger/double-entry accounting, authentication,
remote sync/conflict review, label printing, undo, updater, code signing.
These are deliberately deferred, not forgotten.

## Owner decisions recorded

- Installer: **per-user**, no admin/UAC; default program directory
  `%LOCALAPPDATA%\Programs\Jainam Book House`; the installer offers a directory
  page.
- Data: default `%LOCALAPPDATA%\JainamBookHouse`; `JAINAM_DB_PATH` may override.
  Uninstall keeps data. This separation is required for safe updates.
- Database migration must preserve data; never reset or silently replace a file.
  Backups are mandatory before production updates; alpha currently carries no
  production data.
- Code signing: deferred. **Reminder: revisit before distributing outside the
  shop.** Unsigned installers trigger SmartScreen/antivirus warnings.
- Repository may be made public when needed for Actions/update feed. It is
  currently private. Only source, schema/migrations and synthetic tests are
  published—never shop databases, drafts, catalogs, exports, screenshots,
  credentials or local config.
- Windows builds happen **only on explicit request**, via a manual workflow—
  never on every push.
- Owner will perform visual/GPU/scanner testing; the agent must not automate GUI
  input or launch the owner's data.
- Logging must be sufficient for the owner to send failure logs.

## Required resources

### Local Windows VM (optional, recommended for manual testing)

QEMU/KVM is viable; Docker is **not** a substitute for a Windows GUI VM on Linux
(Windows containers need a Windows kernel/Hyper-V host).

Recommended host:

- 8 physical cores (4 minimum), 32 GB RAM (16 GB minimum);
- 100 GB free NVMe/SSD (70 GB minimum);
- KVM/VT-x enabled; Linux with `qemu-full`, `virt-manager`, `swtpm`,
  `edk2-ovmf`, `virtio-win`;
- second GPU only if GPU passthrough is required (complex, optional).

Windows guest:

- Windows 11: 4 vCPU, 8 GB RAM, 64 GB qcow2, UEFI (OVMF), TPM 2.0 via swtpm,
  virtio disk/net, SPICE display. Windows 10: 4 vCPU, 6–8 GB, 50 GB, no TPM.
- A licensed ISO is required.
- GPU: virtio-gpu/venus or software WARP may run GPUI, but performance/visual
  fidelity in a VM is not representative. Do not benchmark or judge animation
  smoothness there.
- Install Visual Studio Build Tools + Windows SDK (~15 GB) plus Rust MSVC for
  native Windows builds. Snapshot the clean VM before testing.

Minimum practical alternative: use the manual GitHub `windows-latest` runner for
reproducible native builds/installer smoke tests, and keep one physical Windows
machine for real use.

### GitHub

- Actions enabled for the repository.
- Private-repo Windows runner minutes (about 2× Linux cost) for each manual run.
- `contents: write` permission is granted inside the workflow for releases.

## Build/release path

1. Version in `Cargo.toml` must equal the workflow input (the workflow enforces
   this).
2. Run **Actions → Windows installer (manual) → Run workflow**. It never runs on
   push.
3. It runs the full test suite, builds natively (shaders embedded), performs a
   headless database create/migrate check, compiles the NSIS installer, silently
   installs/uninstalls it, verifies shortcuts and data retention, and publishes
   a prerelease when requested.
4. Assets: installer `.exe`, portable ZIP, standalone `.exe`,
   `SHA256SUMS.txt`, `latest.json`, release notes.

Local fallback: cross-compile with `scripts/windows/build-patched-preview.sh`
(temporary GPUI shader-path patch) and compile the installer under Wine with
`scripts/windows/installer.nsi`. This is slower and less representative; prefer
the Windows runner.

## Logs and diagnostics

- Logs: `%LOCALAPPDATA%\JainamBookHouse\logs\jainam-YYYY-MM-DD.log` on Windows;
  `$XDG_DATA_HOME/jainam-book-house/logs/` (or `~/.local/share/...`) on Linux.
- The UI's startup/build note shows the current log path.
- Headless:
  - `jainam-inventory.exe --version`
  - `jainam-inventory.exe --db-check [--db-path PATH]`
  - `--db-check` creates/migrates, prints schema and `PRAGMA integrity_check`,
    and exits without opening a window.
- Logs contain lifecycle events, paths, schema versions and error text—not bill
  contents, contacts or credentials.
- Newest 14 daily files are retained; panics include a backtrace.

If the app fails, send the newest log plus the exact on-screen message.

## GPUI position

- The app uses official `gpui` **0.2.2** directly. It is the newest version
  published on crates.io.
- Newer GPUI is only in Zed's git tree; GPUI Kit/`gpui-pre` is a community
  ecosystem built on a fork. Neither is a drop-in version bump.
- Migrating would rewrite UI APIs and the custom text input. Not started; no
  official newer release exists to target. Revisit as a separate, reviewed
  migration with a visual regression plan.

## Updater (next major phase)

Constraints already agreed:

- Replace/add code without touching business data.
- Run database migrations safely; back up first; roll back on failure.
- Keep working offline; check for updates only when connectivity exists.
- Later, an in-app notifier/checker consumes the same release manifest.

Design:

1. Installer/updater uses a stable application ID and install directory.
2. A small updater helper downloads the installer/exe and `latest.json`,
   verifies SHA-256 (and later a signature), then closes the app.
3. It replaces application files atomically (rename old → new), launches the new
   version, and retains the previous executable for rollback.
4. On launch, the app opens the database and applies forward-only migrations in
   one transaction, after a SQLite backup to a timestamped file. Failure restores
   the previous executable and leaves the database at its last good schema.
5. Downgrades over a newer schema are refused; the app already does this.
6. Keep N pre-update backups; never delete the last known-good backup.

Open decision: the repository is private, so release assets cannot be downloaded
anonymously. Either make the release feed public (owner permitted), host a
signed manifest/package elsewhere, or authenticate updates. Embedding a GitHub
token in the app is not acceptable.

## Immediate checklist

- [x] GSTIN caps + live format feedback.
- [x] Persistent logs, panic capture, headless DB check/migration.
- [x] Legacy database migration acceptance.
- [x] Per-user NSIS installer with directory page, shortcuts, uninstaller.
- [x] Manual-only Windows workflow.
- [x] Run workflow; installer/ZIP/exe verified by CI smoke test.
- [x] Rebuild Linux binaries with current fixes.
- [ ] Manual Windows GUI/scanner test by owner; collect logs if anything fails.
- [ ] Remove the `VCRUNTIME140.dll` external dependency (static CRT or bundled runtime).
- [ ] Decide whether to hide the console window for normal GUI launches.
- [ ] Resolve the extra Linux release asset described below.
- [ ] Updater helper + backup/migration/rollback.
- [ ] In-app update notifier/checker.
- [ ] Code-signing decision (REMINDER).
- [ ] Optional local Windows VM setup.
- [ ] Full accounting, authentication, sync, printing, undo (separate phases).

## Current release (v1.0.0)

Stable promotion of 0.1.0-alpha.9 — identical code, final version label. The
purchase-entry phase is complete; sale entry and the remaining pages continue
as 1.x releases.

Source changes since alpha.8 (all owner-reported):

- item renames: editing a linked row's name renames the catalog item (audited),
  so typed names stay; unlinked rows re-link by exact barcode on Update;
- quantity holds a real default of 1, replaced wholesale by the first typed
  digit (2, never 12) — Add item no longer demands a typed quantity;
- searchable dropdowns: ISBN/barcode and invoice-number fields list matches and
  autofill (invoice prefill brings the supplier identity); item selection
  prefills MRP/selling price from recorded master defaults;
- the saved-bill search popup reopens with cached results on click/Ctrl+F;
- duplicate supplier with identical details requires an explicit confirmation;
  completing a bill shows a saved-confirmation toast; live phone validation;
- the Save bill draft button was removed (path kept wired, unbound);
- storage: every schema upgrade writes a pre-migration snapshot named with the
  release version next to the static-named active database.

Linux release is built and headless-checked locally, then uploaded to the
release. The Windows workflow is run manually with `publish_release` enabled;
its run id and verified assets are recorded below after it completes.

Windows workflow run `48501597731` passed tests, native build, sync tool
builds, headless DB create/migrate, NSIS installer build, silent
install/uninstall smoke test and packaging. Its publish step failed on a
workflow scripting bug (empty `--prerelease` fallback for stable versions —
fixed in `3d35758`), so the verified artifacts from that run were published
manually as the full release `v1.0.0`. Linux was built locally,
`--db-check`-verified (schema 5, integrity ok) and uploaded.

Verified assets on `v1.0.0` (full release):

- `jainam-book-house-setup-1.0.0.exe` (installer)
- `jainam-book-house-portable-1.0.0.zip`
- `jainam-inventory-1.0.0.exe`
- `jainam-sync-1.0.0.exe`, `jainam-sync-server-1.0.0.exe`
- `jainam-linux-v1.0.0.tar.gz` (SHA-256
  `fda96a3973b9fc58953008ada8463aa2d8b5d1e1f872c8f647b0a14dc004014c`)
- `SHA256SUMS.txt`, `SHA256SUMS-linux.txt`, `latest.json`, `RELEASE-NOTES.md`

## Previous release (v0.1.0-alpha.9)

Source changes since alpha.8 (all owner-reported): item renames with barcode
re-linking, real quantity default, searchable ISBN/invoice dropdowns with
price prefill, search popup reopen, duplicate-supplier confirmation,
saved-bill toast, live phone validation, Save-draft button removed, and
pre-migration versioned database snapshots.

Windows workflow run `48495038816` passed tests, native build, sync tool
builds, headless DB create/migrate, NSIS installer build, silent
install/uninstall smoke test, packaging and prerelease publish. Linux was
built locally, `--db-check`-verified (schema 5, integrity ok) and uploaded.

Verified assets on `v0.1.0-alpha.9` (prerelease):

- `jainam-book-house-setup-0.1.0-alpha.9.exe` (installer)
- `jainam-book-house-portable-0.1.0-alpha.9.zip`
- `jainam-inventory-0.1.0-alpha.9.exe`
- `jainam-sync-0.1.0-alpha.9.exe`, `jainam-sync-server-0.1.0-alpha.9.exe`
- `jainam-linux-v0.1.0-alpha.9.tar.gz` (SHA-256
  `27177d9d0378a69bbb17dd4b3b74210d487ff201217c62d3fe3aab78c7aff239`)
- `SHA256SUMS.txt`, `SHA256SUMS-linux.txt`, `latest.json`, `RELEASE-NOTES.md`

## Previous release (v0.1.0-alpha.8)

Source fixes for the owner-reported UI issues:

- the bill date starts on the shop's local today for new bills;
- typing/scanning a barcode or ISBN that matches a stored item autofills the
  item fields immediately;
- payment rows start empty — no automatic full-cash row is created or restored,
  and the payment ✕ buttons work with several rows on screen;
- the saved-bill search popup closes with Escape and on a click outside.

Linux release was built and headless-checked locally. The Windows workflow is
run manually with `publish_release` enabled; its run id and verified assets
will be recorded after it completes.

## Previous release (v0.1.0-alpha.5)

Source fixes for the owner-reported UI issues:

- focused toggles activate once with Enter or Space (no key-up double-fire);
- **Save supplier now** shows a self-dismissing confirmation toast;
- the item rate is labelled **Purchase Rate**;
- saved-bill search loads today's bills 50 at a time, supports a From/To range,
  appends the next 50 near the end, and uses compact payment/party/invoice rows.

Manual Windows workflow run `47636360925` passed tests, native build, headless DB
create/migrate, NSIS installer build, silent install/uninstall smoke test,
packaging and release upload. Linux was built, `--db-check`-verified and uploaded
locally.

Verified assets:

- `jainam-book-house-setup-0.1.0-alpha.5.exe` (installer)
- `jainam-book-house-portable-0.1.0-alpha.5.zip`
- `jainam-inventory-0.1.0-alpha.5.exe`
- `jainam-linux-v0.1.0-alpha.5.tar.gz` (SHA-256 `abeb56679aef724cb6dd3af775a84246e6e6d65660913d796cd831945b918fa8`)
- `latest.json`, `SHA256SUMS.txt`, `RELEASE-NOTES.md`

The Windows executable imports `VCRUNTIME140.dll`; machines without the Visual
C++ 2015–2022 x64 redistributable must install it. The native build is
console-subsystem and is not code-signed, so SmartScreen may warn.

## Previous release (v0.1.0-alpha.4)

Manual Windows workflow run `47618020093` completed successfully: tests, native
build, headless DB create/migrate, NSIS build, silent install/uninstall smoke
test (shortcuts + retained data), packaging and release upload.

Verified assets:

- `jainam-book-house-setup-0.1.0-alpha.4.exe` (installer)
- `jainam-book-house-portable-0.1.0-alpha.4.zip`
- `jainam-inventory-0.1.0-alpha.4.exe`
- `jainam-linux-v0.1.0-alpha.4.tar.gz` (built and headless-checked locally)
- `latest.json`, `SHA256SUMS.txt`, release notes

The repository is now **public**, so release assets can be downloaded without a
GitHub account. The Windows executable imports `VCRUNTIME140.dll`; machines
without the Visual C++ 2015–2022 x64 redistributable must install it
(`https://aka.ms/vs/17/release/vc_redist.x64.exe`). A future build can remove this
external dependency by linking the MSVC CRT statically or bundling the runtime.
The native build is console-subsystem, so a console window accompanies the UI.

Linux direct asset:
`https://github.com/J-Suyash/jainam/releases/download/v0.1.0-alpha.4/jainam-linux-v0.1.0-alpha.4.tar.gz`
(SHA-256 `f0ac69fe1e92e8860b5594fbdb4e7236ccb834f5d7663136cd49c71d85e1b227`).

An additional asset, `jainam-linux-0.1.0-alpha.4-x86_64.tar.gz`, appeared from a
separate session/run. Its embedded binary has the same SHA-256 as the local
release binary, but its README claims a `JAINAM_LOG_DIR` override that this build
does **not** implement. Do not rely on that asset until the owner decides whether
to remove or replace it. A workflow run `47618688061` was also cancelled by that
other session; it produced no build.


## Known risks

- No physical Windows runtime validation yet; CI verifies packaging/migrations
  only.
- Unsigned binaries; SmartScreen/antivirus friction.
- Private release feed blocks anonymous in-app updates.
- Updater file-locking/rollback complexity on Windows.
- GPUI 0.2.2 is old and pinned; no official upgrade published.
- Printer transport is parked and not integrated; do not claim printing.
- Local completion is not full accounting; do not represent it as GL.
- Old Alpha.1–.3 Windows assets predate later fixes; use only current release
  assets.
