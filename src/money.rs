use std::fmt;
use std::str::FromStr;

/// Exact INR amount represented in paise. This type does not decide tax or discount rules.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct Money(i64);

impl Money {
    pub const ZERO: Self = Self(0);

    pub const fn from_paise(paise: i64) -> Self {
        Self(paise)
    }

    pub const fn paise(self) -> i64 {
        self.0
    }
}

impl FromStr for Money {
    type Err = MoneyParseError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let input = input.trim();
        if input.is_empty() {
            return Err(MoneyParseError::Empty);
        }

        let (negative, unsigned) = match input.as_bytes()[0] {
            b'-' => (true, &input[1..]),
            b'+' => (false, &input[1..]),
            _ => (false, input),
        };
        if unsigned.is_empty() {
            return Err(MoneyParseError::InvalidFormat);
        }

        let mut parts = unsigned.split('.');
        let whole = parts.next().ok_or(MoneyParseError::InvalidFormat)?;
        let fraction = parts.next().unwrap_or("");
        if parts.next().is_some() || fraction.len() > 2 {
            return Err(MoneyParseError::TooPrecise);
        }

        if whole.is_empty() && fraction.is_empty() {
            return Err(MoneyParseError::InvalidFormat);
        }
        if !whole.bytes().all(|byte| byte.is_ascii_digit())
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(MoneyParseError::InvalidFormat);
        }

        let whole: i128 = if whole.is_empty() {
            0
        } else {
            whole.parse().map_err(|_| MoneyParseError::Overflow)?
        };
        let fraction: i128 = match fraction.len() {
            0 => 0,
            1 => {
                fraction
                    .parse::<i128>()
                    .map_err(|_| MoneyParseError::InvalidFormat)?
                    * 10
            }
            2 => fraction
                .parse()
                .map_err(|_| MoneyParseError::InvalidFormat)?,
            _ => return Err(MoneyParseError::TooPrecise),
        };

        let magnitude = whole
            .checked_mul(100)
            .and_then(|rupees| rupees.checked_add(fraction))
            .ok_or(MoneyParseError::Overflow)?;
        let signed = if negative { -magnitude } else { magnitude };
        i64::try_from(signed)
            .map(Self)
            .map_err(|_| MoneyParseError::Overflow)
    }
}

impl fmt::Display for Money {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let magnitude = i128::from(self.0).abs();
        let rupees = magnitude / 100;
        let paise = magnitude % 100;

        if self.0 < 0 {
            write!(formatter, "-₹{rupees}.{paise:02}")
        } else {
            write!(formatter, "₹{rupees}.{paise:02}")
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MoneyParseError {
    Empty,
    InvalidFormat,
    TooPrecise,
    Overflow,
}

impl fmt::Display for MoneyParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("amount is empty"),
            Self::InvalidFormat => formatter.write_str("amount must be a plain decimal number"),
            Self::TooPrecise => formatter.write_str("amount may have at most two decimal places"),
            Self::Overflow => formatter.write_str("amount is outside the supported range"),
        }
    }
}

impl std::error::Error for MoneyParseError {}

#[cfg(test)]
mod tests {
    use super::{Money, MoneyParseError};
    use std::str::FromStr;

    #[test]
    fn parses_and_formats_rupees_without_float_rounding() {
        let amount = Money::from_str("150.5").expect("valid amount");

        assert_eq!(amount, Money::from_paise(15_050));
        assert_eq!(amount.to_string(), "₹150.50");
    }

    #[test]
    fn supports_negative_adjustments_and_zero() {
        assert_eq!(Money::from_str("-0.30").unwrap().paise(), -30);
        assert_eq!(Money::from_str("0").unwrap().to_string(), "₹0.00");
        assert_eq!(Money::from_str(".5").unwrap().paise(), 50);
    }

    #[test]
    fn rejects_ambiguous_or_over_precise_input() {
        assert_eq!(Money::from_str("").unwrap_err(), MoneyParseError::Empty);
        assert_eq!(
            Money::from_str("1.234").unwrap_err(),
            MoneyParseError::TooPrecise
        );
        assert_eq!(
            Money::from_str("1,000").unwrap_err(),
            MoneyParseError::InvalidFormat
        );
    }
}
