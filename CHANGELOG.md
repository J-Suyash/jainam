# Changelog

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
