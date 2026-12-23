//! Money is AED as `rust_decimal::Decimal`, never a float.
//!
//! The rounding policy, in one place:
//! - Rates (a daily or an hourly wage) are kept to 4 decimal places, so that the formula on a payslip can be
//!   worked out again by hand from the numbers it shows.
//! - Every payslip line is rounded **once**, half away from zero, to the fils (0.01 AED).
//! - Net pay is the sum of the rounded lines, so a payslip always adds up exactly.

use rust_decimal::{Decimal, RoundingStrategy};
use rust_decimal_macros::dec;

pub const ZERO: Decimal = Decimal::ZERO;

/// Rounds to the fils, half away from zero: 0.005 becomes 0.01, -0.005 becomes -0.01.
pub fn fils(d: Decimal) -> Decimal {
    d.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
}

/// Rounds a rate to 4 decimal places, half away from zero.
pub fn rate(d: Decimal) -> Decimal {
    d.round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero)
}

/// Rounds a number of days to 2 decimal places, for leave balances.
pub fn days(d: Decimal) -> Decimal {
    d.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
}

pub fn percent(d: Decimal) -> Decimal {
    d * dec!(100)
}

/// "12,345.60": thousands with commas, always two decimals.
pub fn aed(d: Decimal) -> String {
    let d = fils(d);
    let negative = d.is_sign_negative() && !d.is_zero();
    let s = format!("{:.2}", d.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let mut grouped = String::with_capacity(int.len() + int.len() / 3);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("{}{grouped}.{frac}", if negative { "-" } else { "" })
}

/// A number without trailing zeros: 41.6667, 1.5, 30.
pub fn num(d: Decimal) -> String {
    d.normalize().to_string()
}

/// "25%" from 0.25.
pub fn pct(d: Decimal) -> String {
    format!("{}%", num(percent(d)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_is_half_away_from_zero() {
        assert_eq!(fils(dec!(0.005)), dec!(0.01));
        assert_eq!(fils(dec!(-0.005)), dec!(-0.01));
        assert_eq!(fils(dec!(2.344999)), dec!(2.34));
        assert_eq!(rate(dec!(41.666666)), dec!(41.6667));
    }

    #[test]
    fn amounts_are_written_with_commas() {
        assert_eq!(aed(dec!(1234567.891)), "1,234,567.89");
        assert_eq!(aed(dec!(-742.5)), "-742.50");
        assert_eq!(aed(dec!(0)), "0.00");
        assert_eq!(aed(dec!(999)), "999.00");
        assert_eq!(pct(dec!(0.125)), "12.5%");
        assert_eq!(num(dec!(30.000)), "30");
    }
}
