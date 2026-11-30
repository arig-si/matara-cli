//! Dollars as typed, to and from Matara's whole nanodollars, with integer arithmetic only.

const PLACES: usize = 2;
const NANO_PER_CENT: u64 = 10_000_000;

/// Parses exact decimal dollars as signed nanodollars. The engine validates the budget.
pub fn dollars_to_nano(text: &str) -> Result<i64, String> {
    let t = text.trim();
    let t = t.strip_prefix('$').unwrap_or(t);
    let (sign, t) = match t.as_bytes().first() {
        Some(b'-') => (-1, &t[1..]),
        Some(b'+') => (1, &t[1..]),
        _ => (1, t),
    };
    let (whole, frac) = t.split_once('.').unwrap_or((t, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() && frac.is_empty() || !digits(whole) || !digits(frac) {
        return Err(format!(
            "`{text}` is not an amount in dollars and cents, like 5 or 12.50"
        ));
    }
    if frac.len() > PLACES {
        return Err(format!(
            "`{text}` must be in dollars and cents, with at most two decimal places"
        ));
    }
    let too_large = || format!("`{text}` is more than Matara can hold");
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| too_large())?
    };
    let frac: i128 = format!("{frac:0<PLACES$}").parse().unwrap_or(0);
    let nano = (i128::from(whole) * 100 + frac) * i128::from(NANO_PER_CENT);
    i64::try_from(sign * nano).map_err(|_| too_large())
}

/// Nanodollars rounded to cents, with a special display for positive sub-cent amounts.
pub fn dollars_and_cents(nano: i64) -> String {
    let magnitude = nano.unsigned_abs();
    if nano > 0 && magnitude < NANO_PER_CENT {
        return "<$0.01".to_owned();
    }

    let cents = (magnitude + NANO_PER_CENT / 2) / NANO_PER_CENT;
    let sign = if nano < 0 && cents != 0 { "-" } else { "" };
    format!("{sign}${}.{:02}", cents / 100, cents % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_dollars_exactly() {
        for (text, nano) in [
            ("5", 5_000_000_000),
            ("-5", -5_000_000_000),
            ("0", 0),
            ("-9223372036.85", -9_223_372_036_850_000_000),
            ("12.50", 12_500_000_000),
            ("$0.25", 250_000_000),
            ("0.5", 500_000_000),
            (".5", 500_000_000),
            ("7.", 7_000_000_000),
            ("0.1", 100_000_000),
            ("9223372036.85", 9_223_372_036_850_000_000),
        ] {
            assert_eq!(dollars_to_nano(text), Ok(nano), "{text}");
        }
    }

    #[test]
    fn refuses_what_matara_cannot_hold() {
        for (text, says) in [
            ("0.001", "in dollars and cents"),
            ("1.000", "in dollars and cents"),
            ("9223372036.86", "more than Matara can hold"),
            ("99999999999999999999", "more than Matara can hold"),
            ("1e3", "not an amount"),
            ("1,000", "not an amount"),
            ("", "not an amount"),
            (".", "not an amount"),
            ("five", "not an amount"),
        ] {
            let e = dollars_to_nano(text).unwrap_err();
            assert!(e.contains(says), "{text}: {e}");
        }
    }

    #[test]
    fn shows_dollars_and_cents() {
        for (nano, shown) in [
            (5_000_000_000, "$5.00"),
            (12_500_000_000, "$12.50"),
            (2_020_000_000, "$2.02"),
            (414_589_400, "$0.41"),
            (415_000_000, "$0.42"),
            (10_000_000, "$0.01"),
            (9_999_999, "<$0.01"),
            (1, "<$0.01"),
            (-1, "$0.00"),
            (0, "$0.00"),
            (i64::MAX, "$9223372036.85"),
        ] {
            assert_eq!(dollars_and_cents(nano), shown, "{nano}");
        }
    }
}
