//! Day-first Gregorian date parsing for the purchase-entry bill date.
//!
//! The shop enters dates as `dd/mm/yyyy`. Old snapshots may still hold an ISO
//! `yyyy-mm-dd` string, which must *display* as `dd/mm/yyyy` without silently
//! rewriting the stored text during a mere search. Only an explicit save (or
//! leaving the field) normalizes the typed text.
//!
//! This module is pure: it has no dependency on GPUI or any date crate, and it
//! validates real Gregorian calendar days including leap years.

use std::fmt;

/// A validated Gregorian calendar date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CivilDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateError {
    Empty,
    BadFormat,
    BadYear,
    BadMonth,
    BadDay,
}

impl fmt::Display for DateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("enter a date"),
            Self::BadFormat => formatter.write_str("use dd/mm/yyyy, for example 22/01/2026"),
            Self::BadYear => formatter.write_str("year must be two or four digits (26 means 2026)"),
            Self::BadMonth => formatter.write_str("month must be between 1 and 12"),
            Self::BadDay => formatter.write_str("day is not valid for that month"),
        }
    }
}

impl std::error::Error for DateError {}

/// Gregorian leap-year rule.
pub const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Days in a month for a valid month number, or `None` when the month is out of
/// range.
pub const fn days_in_month(year: i32, month: u32) -> Option<u32> {
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    Some(days)
}

/// Parse a day-first (`dd/mm/yyyy`, `.` or `-` also accepted) or legacy ISO
/// (`yyyy-mm-dd`) date. The day-first interpretation is used unless the first
/// component has four digits, which is unambiguously an ISO year.
pub fn parse_day_first(raw: &str) -> Result<CivilDate, DateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DateError::Empty);
    }

    let parts: Vec<&str> = trimmed
        .split(|ch| ch == '/' || ch == '.' || ch == '-')
        .collect();
    if parts.len() != 3 || parts.iter().any(|part| part.is_empty()) {
        return Err(DateError::BadFormat);
    }

    let (year_text, month_text, day_text) = if parts[0].len() == 4 {
        (parts[0], parts[1], parts[2])
    } else {
        (parts[2], parts[1], parts[0])
    };

    if !matches!(year_text.len(), 2 | 4) || !year_text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DateError::BadYear);
    }
    let mut year: i32 = year_text.parse().map_err(|_| DateError::BadYear)?;
    // Stable shop-entry policy: two-digit years mean 2000 through 2099.
    // Explicit four-digit dates retain their original century.
    if year_text.len() == 2 {
        year += 2000;
    }
    if year == 0 {
        return Err(DateError::BadYear);
    }

    let month = parse_component(month_text)
        .filter(|month| (1..=12).contains(month))
        .ok_or(DateError::BadMonth)?;
    let day = parse_component(day_text).ok_or(DateError::BadDay)?;
    let max_day = days_in_month(year, month).ok_or(DateError::BadMonth)?;
    if day == 0 || day > max_day {
        return Err(DateError::BadDay);
    }

    Ok(CivilDate { year, month, day })
}

fn parse_component(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 2 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Canonical display: zero-padded `dd/mm/yyyy`.
pub fn format_day_first(date: CivilDate) -> String {
    format!("{:02}/{:02}/{:04}", date.day, date.month, date.year)
}

/// Normalize a typed date for storage.
///
/// * `Ok(None)` — blank input stays blank.
/// * `Ok(Some(text))` — a valid date rendered canonically as `dd/mm/yyyy`.
/// * `Err(_)` — non-blank but not a real Gregorian date.
pub fn normalize(raw: &str) -> Result<Option<String>, DateError> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    parse_day_first(raw).map(|date| Some(format_day_first(date)))
}

/// Display conversion used when restoring/looking at stored text. A fully valid
/// date (including a legacy ISO string) is shown day-first; anything partial or
/// invalid is returned unchanged so the user's typing is never mangled.
pub fn display_for_raw(raw: &str) -> String {
    match parse_day_first(raw) {
        Ok(date) => format_day_first(date),
        Err(_) => raw.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_examples_parse_as_day_first() {
        assert_eq!(
            parse_day_first("22.1.2026"),
            Ok(CivilDate {
                year: 2026,
                month: 1,
                day: 22
            })
        );
        let feb = Ok(CivilDate {
            year: 2026,
            month: 2,
            day: 22,
        });
        for raw in ["22/2/2026", "22/02/2026", "22-02-2026"] {
            assert_eq!(parse_day_first(raw), feb, "{raw}");
        }
    }

    #[test]
    fn equivalent_owner_formats_include_two_digit_years() {
        for raw in [
            "22.01.2026",
            "22.1.26",
            "22.1.2026",
            "22/1/26",
            "22/01/26",
            "22/01/2026",
        ] {
            assert_eq!(
                normalize(raw).unwrap().as_deref(),
                Some("22/01/2026"),
                "{raw}"
            );
        }
        assert_eq!(normalize("29/2/24").unwrap().as_deref(), Some("29/02/2024"));
        assert_eq!(normalize("29/2/25"), Err(DateError::BadDay));
    }

    #[test]
    fn legacy_iso_displays_day_first_without_changing_the_day() {
        assert_eq!(display_for_raw("2026-01-22"), "22/01/2026");
        assert_eq!(
            normalize("2026-01-22").unwrap().as_deref(),
            Some("22/01/2026")
        );
    }

    #[test]
    fn partial_typing_is_preserved_verbatim() {
        for partial in ["2", "22/", "22/0", "22/1", "2026", "22/01/"] {
            assert_eq!(display_for_raw(partial), partial, "{partial}");
        }
        assert_eq!(normalize("22/1"), Err(DateError::BadFormat));
    }

    #[test]
    fn leap_years_follow_gregorian_rules() {
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(2025));
        assert!(!is_leap_year(1900));
        assert!(is_leap_year(2000));
        assert_eq!(parse_day_first("29/02/2024").is_ok(), true);
        assert_eq!(parse_day_first("29/02/2025"), Err(DateError::BadDay));
        assert_eq!(parse_day_first("29/02/2000").is_ok(), true);
        assert_eq!(parse_day_first("29/02/1900"), Err(DateError::BadDay));
    }

    #[test]
    fn invalid_dates_are_named_not_zeroed() {
        assert_eq!(parse_day_first("31/04/2026"), Err(DateError::BadDay));
        assert_eq!(parse_day_first("00/01/2026"), Err(DateError::BadDay));
        assert_eq!(parse_day_first("22/13/2026"), Err(DateError::BadMonth));
        assert_eq!(parse_day_first("22/01/6"), Err(DateError::BadYear));
        assert_eq!(parse_day_first(""), Err(DateError::Empty));
        assert_eq!(parse_day_first("not a date"), Err(DateError::BadFormat));
    }

    #[test]
    fn normalize_renders_zero_padded_canonical_text() {
        assert_eq!(normalize("").unwrap(), None);
        assert_eq!(normalize("  ").unwrap(), None);
        assert_eq!(
            normalize("1/2/2026").unwrap().as_deref(),
            Some("01/02/2026")
        );
    }
}
