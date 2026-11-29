//! Dollars as typed, to and from Matara's whole nanodollars, with integer arithmetic only.

/// Decimal places Matara holds: one nanodollar is $0.000000001.
const PLACES: usize = 9;
const NANO_PER_DOLLAR: i64 = 1_000_000_000;

/// `5`, `12.50`, `$0.25` to nanodollars. Refuses a sign, an exponent, more than nine decimal places that are
/// not zeros, zero, and more than Matara holds (`i64` nanodollars).
pub fn dollars_to_nano(text: &str) -> Result<i64, String> {
    let t = text.trim();
    let t = t.strip_prefix('$').unwrap_or(t);
    let (whole, frac) = t.split_once('.').unwrap_or((t, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() && frac.is_empty() || !digits(whole) || !digits(frac) {
        return Err(format!(
            "`{text}` is not an amount in dollars, like 5 or 12.50"
        ));
    }
    let (kept, extra) = frac.split_at(frac.len().min(PLACES));
    if extra.bytes().any(|b| b != b'0') {
        return Err(format!(
            "`{text}` has more than {PLACES} decimal places; Matara holds budgets to the nanodollar ($0.000000001)"
        ));
    }
    let too_large = || format!("`{text}` is more than Matara can hold");
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| too_large())?
    };
    let frac: i64 = format!("{kept:0<PLACES$}").parse().unwrap_or(0);
    let nano = whole
        .checked_mul(NANO_PER_DOLLAR)
        .and_then(|n| n.checked_add(frac))
        .ok_or_else(too_large)?;
    if nano == 0 {
        return Err(format!("`{text}` is zero; a budget must be more than $0"));
    }
    Ok(nano)
}

/// Nanodollars as dollars and cents for people: `$5.00`, `$0.41`, `$12.50`. Rounded to the nearest cent; an
/// amount above zero but under one cent is `<$0.01`, so it is never shown as `$0.00`.
pub fn dollars_and_cents(nano: i64) -> String {
    const CENT: i64 = NANO_PER_DOLLAR / 100;
    if nano <= 0 {
        return "$0.00".to_owned();
    }
    if nano < CENT {
        return "<$0.01".to_owned();
    }
    let cents = (i128::from(nano) + i128::from(CENT) / 2) / i128::from(CENT);
    format!("${}.{:02}", cents / 100, cents % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_dollars_exactly() {
        for (text, nano) in [
            ("5", 5_000_000_000),
            ("12.50", 12_500_000_000),
            ("$0.25", 250_000_000),
            ("0.5", 500_000_000),
            (".5", 500_000_000),
            ("7.", 7_000_000_000),
            ("0.000000001", 1),
            ("0.1", 100_000_000),
            ("1.0000000000", 1_000_000_000),
            ("9223372036.854775807", i64::MAX),
        ] {
            assert_eq!(dollars_to_nano(text), Ok(nano), "{text}");
        }
    }

    #[test]
    fn refuses_what_matara_cannot_hold() {
        for (text, says) in [
            ("0.0000000001", "decimal places"),
            ("1.0000000005", "decimal places"),
            ("9223372036.854775808", "more than Matara can hold"),
            ("99999999999999999999", "more than Matara can hold"),
            ("0", "zero"),
            ("0.000", "zero"),
            ("-5", "not an amount"),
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
            (0, "$0.00"),
            (i64::MAX, "$9223372036.85"),
        ] {
            assert_eq!(dollars_and_cents(nano), shown, "{nano}");
        }
    }
}
