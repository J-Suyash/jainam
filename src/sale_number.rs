//! Fiscal-year sale numbering for sale bills.
//!
//! A sale number is `JBH/YY-YY/NNNNN`: the literal house prefix `JBH`, the
//! Indian fiscal year as two two-digit years separated by `-`, and a five-digit
//! zero-padded sequence, for example `JBH/25-26/00001`.
//!
//! The Indian fiscal year runs 1 April through 31 March. A fiscal year that
//! starts in April 2025 is labelled `25-26`; April 2026 starts `26-27`. The
//! sequence is per fiscal year and continuous across quarters: it never resets
//! at a quarter boundary, only when the fiscal year changes. Different fiscal
//! years keep independent counters.
//!
//! The fiscal **quarter** (Q1 = Apr–Jun, Q2 = Jul–Sep, Q3 = Oct–Dec,
//! Q4 = Jan–Mar) is internal tagging metadata used for history filtering. It is
//! deliberately *not* part of the sale number and never appears in any
//! user-facing invoice string.
//!
//! This module is pure: it has no GPUI, SQLite or clock dependency beyond the
//! supplied values. Storage owns allocation and persistence.

use std::fmt;

use crate::purchase_date::CivilDate;

/// Literal prefix carried by every generated sale number.
pub const SALE_NUMBER_PREFIX: &str = "JBH";

/// Highest sequence a sale number may carry (`00001`..=`99999`).
pub const MAX_SALE_SEQUENCE: i64 = 99_999;

/// A fiscal-year/quarter pair. `start_year` is the Gregorian year in which the
/// fiscal year starts (April); `quarter` is `1..=4` in Indian fiscal order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FiscalPeriod {
    pub start_year: i32,
    pub quarter: u8,
}

impl FiscalPeriod {
    /// The two-year fiscal label, for example `25-26`.
    pub fn fiscal_year_label(self) -> String {
        fiscal_year_label(self.start_year)
    }

    /// The internal quarter tag, for example `Q1`. Never part of a number.
    pub fn quarter_label(self) -> &'static str {
        quarter_label(self.quarter)
    }
}

/// One parsed generated sale number.
///
/// The quarter is intentionally absent: it is metadata, not part of the
/// number, and must be derived from the bill date instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedSaleNumber {
    /// Gregorian year in which the fiscal year starts (April).
    pub fiscal_year_start: i32,
    /// Sequence within that fiscal year (`1..=99999`).
    pub sequence: i64,
}

impl ParsedSaleNumber {
    /// The two-year fiscal label this number carries, for example `25-26`.
    pub fn fiscal_year_label(self) -> String {
        fiscal_year_label(self.fiscal_year_start)
    }
}

/// Why a sale-number string or sequence was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaleNumberError {
    /// The input was blank.
    Blank,
    /// The `JBH/` prefix is missing or misspelled.
    BadPrefix,
    /// The number does not have exactly three `/`-separated components.
    BadFormat,
    /// The fiscal year component is not `YY-YY` with consecutive years.
    BadFiscalYear,
    /// The sequence component is not exactly five digits in `00001..=99999`.
    BadSequence,
    /// A sequence outside `1..=99999` cannot be formatted.
    SequenceOutOfRange,
}

impl fmt::Display for SaleNumberError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blank => formatter.write_str("sale number is blank"),
            Self::BadPrefix => formatter.write_str("sale number must start with \"JBH/\""),
            Self::BadFormat => formatter.write_str("sale number must be JBH/YY-YY/NNNNN"),
            Self::BadFiscalYear => formatter
                .write_str("sale number fiscal year must be two consecutive two-digit years"),
            Self::BadSequence => formatter
                .write_str("sale number sequence must be five digits between 00001 and 99999"),
            Self::SequenceOutOfRange => {
                formatter.write_str("sale sequence must be between 1 and 99999")
            }
        }
    }
}

impl std::error::Error for SaleNumberError {}

/// Fiscal year start (the Gregorian year of the April the fiscal year opens in)
/// for a calendar date.
pub fn fiscal_year_start(date: CivilDate) -> i32 {
    fiscal_year_start_for(date.year, date.month)
}

/// Fiscal year start for a year/month pair. Months April–December belong to
/// that year; January–March belong to the previous year.
pub fn fiscal_year_start_for(year: i32, month: u32) -> i32 {
    if month >= 4 { year } else { year - 1 }
}

/// Two-year fiscal label for a fiscal-year start, for example `25-26` for 2025.
/// Uses Euclidean remainders so the `99-00` century wrap stays two digits.
pub fn fiscal_year_label(start_year: i32) -> String {
    format!(
        "{:02}-{:02}",
        start_year.rem_euclid(100),
        (start_year + 1).rem_euclid(100)
    )
}

/// Fiscal quarter (`1..=4`) for a calendar date.
pub fn fiscal_quarter(date: CivilDate) -> u8 {
    fiscal_quarter_for(date.month)
}

/// Fiscal quarter for a month number: Q1 = Apr–Jun, Q2 = Jul–Sep,
/// Q3 = Oct–Dec, Q4 = Jan–Mar.
pub fn fiscal_quarter_for(month: u32) -> u8 {
    (((month + 8) % 12) / 3 + 1) as u8
}

/// Internal display label for a validated quarter (`Q1`..`Q4`). This label is
/// metadata only and never enters a sale number.
pub fn quarter_label(quarter: u8) -> &'static str {
    match quarter {
        1 => "Q1",
        2 => "Q2",
        3 => "Q3",
        4 => "Q4",
        _ => "Q?",
    }
}

/// Fiscal period (start year and internal quarter) for a date.
pub fn fiscal_period(date: CivilDate) -> FiscalPeriod {
    FiscalPeriod {
        start_year: fiscal_year_start(date),
        quarter: fiscal_quarter(date),
    }
}

/// Format an already validated sequence. Prefer [`try_format_sale_number`] for
/// untrusted sequences; this convenience form panics outside `1..=99999` and is
/// kept for call sites that validate the range themselves.
pub fn format_sale_number(fiscal_year_start: i32, sequence: i64) -> String {
    try_format_sale_number(fiscal_year_start, sequence)
        .expect("sale sequence must be between 1 and 99999")
}

/// Fallible formatter: rejects sequences outside `1..=99999` and zero-pads to
/// five digits. The prefix and the fiscal-year label are fixed components, so
/// the sequence rank is the only variable width.
pub fn try_format_sale_number(
    fiscal_year_start: i32,
    sequence: i64,
) -> Result<String, SaleNumberError> {
    if !(1..=MAX_SALE_SEQUENCE).contains(&sequence) {
        return Err(SaleNumberError::SequenceOutOfRange);
    }
    Ok(format!(
        "{}/{}/{:05}",
        SALE_NUMBER_PREFIX,
        fiscal_year_label(fiscal_year_start),
        sequence
    ))
}

/// Parse a generated `JBH/YY-YY/NNNNN` sale number back into its fiscal year and
/// sequence. The quarter is not encoded in the number and cannot be recovered
/// from it; derive it from the bill date instead.
pub fn parse_sale_number(text: &str) -> Result<ParsedSaleNumber, SaleNumberError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(SaleNumberError::Blank);
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 3 {
        return Err(SaleNumberError::BadFormat);
    }
    if parts[0] != SALE_NUMBER_PREFIX {
        return Err(SaleNumberError::BadPrefix);
    }

    let year_parts: Vec<&str> = parts[1].split('-').collect();
    if year_parts.len() != 2
        || year_parts[0].len() != 2
        || year_parts[1].len() != 2
        || !year_parts
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(SaleNumberError::BadFiscalYear);
    }
    let first: i32 = year_parts[0]
        .parse()
        .map_err(|_| SaleNumberError::BadFiscalYear)?;
    let second: i32 = year_parts[1]
        .parse()
        .map_err(|_| SaleNumberError::BadFiscalYear)?;
    if second != (first + 1).rem_euclid(100) {
        return Err(SaleNumberError::BadFiscalYear);
    }

    let sequence_text = parts[2];
    if sequence_text.len() != 5 || !sequence_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(SaleNumberError::BadSequence);
    }
    let sequence: i64 = sequence_text
        .parse()
        .map_err(|_| SaleNumberError::BadSequence)?;
    if !(1..=MAX_SALE_SEQUENCE).contains(&sequence) {
        return Err(SaleNumberError::BadSequence);
    }

    Ok(ParsedSaleNumber {
        fiscal_year_start: 2000 + first,
        sequence,
    })
}

/// Convert Unix milliseconds to a Gregorian civil date in UTC.
///
/// This is only used as the documented fallback when a bill date is blank or
/// unparseable during auto-allocation/preview; it never rewrites a stored bill
/// date. UTC is used because the storage layer carries no timezone database.
pub fn civil_date_from_unix_millis(millis: i64) -> CivilDate {
    civil_from_days(millis.div_euclid(86_400_000))
}

/// Howard Hinnant's `civil_from_days` algorithm, with day 0 = 1970-01-01.
fn civil_from_days(days: i64) -> CivilDate {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097; // [0, 146096]
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365; // [0, 399]
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100); // [0, 365]
    let month_prime = (5 * day_of_year + 2) / 153; // [0, 11]
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1; // [1, 31]
    let month = month_prime + if month_prime < 10 { 3 } else { -9 }; // [1, 12]
    CivilDate {
        year: (year + if month <= 2 { 1 } else { 0 }) as i32,
        month: month as u32,
        day: day as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> CivilDate {
        CivilDate { year, month, day }
    }

    #[test]
    fn fiscal_year_starts_on_first_april_and_ends_on_31_march() {
        assert_eq!(fiscal_year_start(date(2025, 3, 31)), 2024);
        assert_eq!(fiscal_year_start(date(2025, 4, 1)), 2025);
        assert_eq!(fiscal_year_start(date(2026, 3, 31)), 2025);
        assert_eq!(fiscal_year_start(date(2026, 4, 1)), 2026);
        assert_eq!(fiscal_year_label(2025), "25-26");
        assert_eq!(fiscal_year_label(2026), "26-27");
        // Century roll-over keeps two digits.
        assert_eq!(fiscal_year_label(2099), "99-00");
    }

    #[test]
    fn every_fiscal_quarter_maps_correctly() {
        let cases = [
            (4, 1, "Q1"),
            (5, 1, "Q1"),
            (6, 1, "Q1"),
            (7, 2, "Q2"),
            (8, 2, "Q2"),
            (9, 2, "Q2"),
            (10, 3, "Q3"),
            (11, 3, "Q3"),
            (12, 3, "Q3"),
            (1, 4, "Q4"),
            (2, 4, "Q4"),
            (3, 4, "Q4"),
        ];
        for (month, quarter, label) in cases {
            assert_eq!(fiscal_quarter_for(month), quarter, "month {month}");
            assert_eq!(quarter_label(quarter), label);
        }
    }

    #[test]
    fn all_four_quarters_keep_the_same_fiscal_year_start() {
        for month in [4, 5, 6, 7, 8, 9, 10, 11, 12, 1, 2, 3] {
            let year = if month >= 4 { 2025 } else { 2026 };
            assert_eq!(fiscal_year_start(date(year, month, 15)), 2025);
        }
        let period = fiscal_period(date(2025, 5, 1));
        assert_eq!(
            period,
            FiscalPeriod {
                start_year: 2025,
                quarter: 1
            }
        );
        assert_eq!(period.fiscal_year_label(), "25-26");
        assert_eq!(period.quarter_label(), "Q1");
    }

    #[test]
    fn number_padding_and_prefix_are_exact() {
        assert_eq!(format_sale_number(2025, 1), "JBH/25-26/00001");
        assert_eq!(format_sale_number(2025, 42), "JBH/25-26/00042");
        assert_eq!(format_sale_number(2025, 99_999), "JBH/25-26/99999");
        assert_eq!(format_sale_number(2026, 1), "JBH/26-27/00001");
        assert_eq!(format_sale_number(2099, 1), "JBH/99-00/00001");
        // The internal quarter never leaks into the number: no quarter segment
        // and no `Q` marker, only prefix / fiscal year / sequence.
        let number = format_sale_number(2025, 1);
        assert_eq!(number.split('/').count(), 3);
        assert!(!number.contains('Q'));
    }

    #[test]
    fn sequence_outside_one_to_99999_is_rejected() {
        assert_eq!(
            try_format_sale_number(2025, 0),
            Err(SaleNumberError::SequenceOutOfRange)
        );
        assert_eq!(
            try_format_sale_number(2025, -1),
            Err(SaleNumberError::SequenceOutOfRange)
        );
        assert_eq!(
            try_format_sale_number(2025, 100_000),
            Err(SaleNumberError::SequenceOutOfRange)
        );
        assert!(try_format_sale_number(2025, 1).is_ok());
        assert!(try_format_sale_number(2025, 99_999).is_ok());
    }

    #[test]
    fn formatting_round_trips_through_the_parser() {
        for start in [2024, 2025, 2026, 2099] {
            for sequence in [1, 7, 999, 54_321, 99_999] {
                let text = format_sale_number(start, sequence);
                let parsed = parse_sale_number(&text).expect(&text);
                assert_eq!(parsed.fiscal_year_start, start, "{text}");
                assert_eq!(parsed.sequence, sequence, "{text}");
                assert_eq!(parsed.fiscal_year_label(), fiscal_year_label(start));
            }
        }
        // Round trip is stable when parsed then re-formatted.
        let parsed = parse_sale_number("JBH/25-26/00001").unwrap();
        assert_eq!(
            format_sale_number(parsed.fiscal_year_start, parsed.sequence),
            "JBH/25-26/00001"
        );
    }

    #[test]
    fn parser_rejects_malformed_and_mismatched_numbers() {
        assert_eq!(parse_sale_number(""), Err(SaleNumberError::Blank));
        assert_eq!(parse_sale_number("   "), Err(SaleNumberError::Blank));
        assert_eq!(
            parse_sale_number("INV/25-26/00001"),
            Err(SaleNumberError::BadPrefix)
        );
        assert_eq!(
            parse_sale_number("JBH/25-26"),
            Err(SaleNumberError::BadFormat)
        );
        assert_eq!(
            parse_sale_number("JBH/25-26/00001/extra"),
            Err(SaleNumberError::BadFormat)
        );
        assert_eq!(
            parse_sale_number("JBH/25-27/00001"),
            Err(SaleNumberError::BadFiscalYear)
        );
        assert_eq!(
            parse_sale_number("JBH/2025-26/00001"),
            Err(SaleNumberError::BadFiscalYear)
        );
        assert_eq!(
            parse_sale_number("JBH/25-26/0000"),
            Err(SaleNumberError::BadSequence)
        );
        assert_eq!(
            parse_sale_number("JBH/25-26/000001"),
            Err(SaleNumberError::BadSequence)
        );
        assert_eq!(
            parse_sale_number("JBH/25-26/00000"),
            Err(SaleNumberError::BadSequence)
        );
        assert_eq!(
            parse_sale_number("JBH/25-26/ABC01"),
            Err(SaleNumberError::BadSequence)
        );
    }

    #[test]
    fn a_new_fiscal_year_starts_a_fresh_sequence_while_the_old_year_continues() {
        // The sequence is per fiscal year and continuous across quarters; it
        // resets only when the fiscal year label changes.
        assert_eq!(format_sale_number(2025, 3), "JBH/25-26/00003");
        assert_eq!(format_sale_number(2026, 1), "JBH/26-27/00001");
        assert_eq!(format_sale_number(2025, 4), "JBH/25-26/00004");
    }

    #[test]
    fn unix_millis_convert_to_the_expected_utc_civil_date() {
        assert_eq!(civil_date_from_unix_millis(0), date(1970, 1, 1));
        // 2025-04-01 00:00:00 UTC = 1_743_465_600_000 ms.
        assert_eq!(
            civil_date_from_unix_millis(1_743_465_600_000),
            date(2025, 4, 1)
        );
        // Day before the fiscal boundary.
        assert_eq!(
            civil_date_from_unix_millis(1_743_465_600_000 - 86_400_000),
            date(2025, 3, 31)
        );
    }
}
