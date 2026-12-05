//! Barcode format helpers for locally generated `J` codes.
//!
//! Codes use the shape `J` + six digits (`J100000` … `J999999`). Generation
//! itself happens in the inventory store from the local database, beginning at
//! `J100000` and taking the highest existing `J` number + 1; this module only
//! recognises, parses, and formats that shape for display and duplicate checks,
//! and never mints a code on its own. The reserved number bounds and the `J`
//! formatter are shared with storage through [`jainam_inventory::purchase_document`]
//! rather than duplicated here.

// The J-code parser/formatter is a small stable interface for display, duplicate
// checks, and the future create-command integration; keep it available even when
// a given build does not call every helper.
#![allow(dead_code)]

use jainam_inventory::purchase_document::{
    BARCODE_NUMBER_MAX, BARCODE_NUMBER_MIN, generated_barcode,
};

/// Reserved code prefix.
pub const PREFIX: char = 'J';

/// `true` when the user left the barcode field blank or whitespace.
pub fn is_blank(raw: &str) -> bool {
    raw.trim().is_empty()
}

/// Parse a reserved code into its numeric part, or `None` if it is not a valid
/// `J` + six-digit code inside the shared reserved number space.
pub fn parse_code(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let digits = trimmed.strip_prefix(PREFIX)?;
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: i64 = digits.parse().ok()?;
    if !(BARCODE_NUMBER_MIN..=BARCODE_NUMBER_MAX).contains(&value) {
        return None;
    }
    u32::try_from(value).ok()
}

/// `true` when `raw` is a valid reserved `J` code.
pub fn is_reserved_code(raw: &str) -> bool {
    parse_code(raw).is_some()
}

/// Canonical `J` + six-digit rendering for a reserved number, delegated to the
/// shared storage formatter. Returns `None` when out of range so no code outside
/// the reserved number space is ever minted locally.
pub fn format_code(value: u32) -> Option<String> {
    generated_barcode(i64::from(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_detection_ignores_whitespace_only() {
        assert!(is_blank(""));
        assert!(is_blank("   "));
        assert!(is_blank("\t"));
        assert!(!is_blank("J100000"));
        assert!(!is_blank("97881"));
    }

    #[test]
    fn reserved_codes_parse_and_round_trip() {
        assert_eq!(parse_code("J100000"), Some(100_000));
        assert_eq!(parse_code(" J999999 "), Some(999_999));
        assert_eq!(format_code(100_000).as_deref(), Some("J100000"));
        assert_eq!(format_code(100_001).as_deref(), Some("J100001"));
    }

    #[test]
    fn parser_agrees_with_the_shared_formatter_bounds() {
        for number in [100_000_i64, 100_001, 999_998, 999_999] {
            let code = generated_barcode(number).expect("in range");
            assert_eq!(
                parse_code(&code),
                Some(u32::try_from(number).unwrap()),
                "{code}"
            );
        }
        for number in [99_999_i64, 1_000_000] {
            assert!(generated_barcode(number).is_none(), "{number}");
            assert!(parse_code(&format!("J{number:06}")).is_none(), "{number}");
        }
    }

    #[test]
    fn out_of_range_or_malformed_codes_are_rejected() {
        for bad in [
            "J099999", "J99999", "J1000000", "J10000A", "A100000", "100000", "", "J",
        ] {
            assert_eq!(parse_code(bad), None, "{bad}");
            assert!(!is_reserved_code(bad), "{bad}");
        }
        assert_eq!(format_code(99_999), None);
        assert_eq!(format_code(1_000_000), None);
    }

    #[test]
    fn module_never_generates_a_code() {
        // There is no local generator: formatting is delegated to the shared
        // storage formatter and refuses anything outside the reserved space.
        assert!(format_code(BARCODE_NUMBER_MIN as u32 - 1).is_none());
        assert!(format_code(BARCODE_NUMBER_MAX as u32 + 1).is_none());
        assert!(format_code(BARCODE_NUMBER_MIN as u32).is_some());
    }
}
