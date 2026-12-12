-- Sale-number fiscal period metadata (v7). Additive only: the v6 tables and
-- every stored row are preserved unchanged.
--
-- Sale numbers become a fiscal-year invoice number, `JBH/YY-YY/NNNNN`, where
-- the Indian fiscal year runs 1 April through 31 March. The per-fiscal-year
-- sequence lives in the existing `sale_sequence_counters` table under a
-- per-year counter name (`sale_number:25-26`); no new counter table is needed.
--
-- The fiscal quarter (Q1 = Apr–Jun, Q2 = Jul–Sep, Q3 = Oct–Dec, Q4 = Jan–Mar)
-- is INTERNAL filtering metadata. It is deliberately NOT part of the sale
-- number and must never appear in a printed or user-facing invoice string.
--
-- Both columns are nullable so pre-v7 rows and drafts with a blank/unparseable
-- bill date stay valid; `search_history` only applies period filters when the
-- caller supplies them, so NULL rows remain visible. A Rust backfill in the
-- migration runner fills these from the stored bill-date text for existing
-- completed sales, and every later save/completion writes them from the bill
-- date.

ALTER TABLE sale_documents ADD COLUMN fiscal_year_start INTEGER;

ALTER TABLE sale_documents ADD COLUMN fiscal_quarter INTEGER;

-- Supports filtering sale history by fiscal year and quarter. The leading
-- fiscal-year column also serves a fiscal-year-only filter.
CREATE INDEX sale_documents_fiscal_period
    ON sale_documents(fiscal_year_start, fiscal_quarter);
