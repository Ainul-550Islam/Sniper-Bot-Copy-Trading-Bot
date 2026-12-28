//! Fail-closed valuation policy for the authoritative tenant portfolio read
//! (`docs/KNOWN-LIMITATIONS.md` #32 — stale/normalized off-chain valuation).
//!
//! `positions.last_mark_exact` is `numeric(28,8) NOT NULL DEFAULT 0`, so a
//! position with a real quantity but no mark was previously valued at exactly
//! `$0.00` and published as authoritative equity/exposure. Quantity text was
//! parsed into `f64` and passed straight to JSON (non-finite values silently
//! become `null`), and exposure cents were summed with `i64::sum` (wrapping in
//! release builds). This std-only guard makes every one of those fail closed.

use std::fmt;

const I64_LIMIT: i128 = i64::MAX as i128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValuationViolation {
    NonFiniteQuantity,
    NegativeQuantity,
    NonFiniteMark,
    NegativeMark,
    MissingPositiveMark,
    ZeroValuationForOpenPosition,
    ExposureOverflow,
    MissingContract(&'static str),
    MissingStartupAssert,
}

impl fmt::Display for ValuationViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::NonFiniteQuantity => "position quantity is not finite",
            Self::NegativeQuantity => "position quantity is negative",
            Self::NonFiniteMark => "position last mark is not finite",
            Self::NegativeMark => "position last mark is negative",
            Self::MissingPositiveMark => "open position has no positive last mark",
            Self::ZeroValuationForOpenPosition => {
                "open position has a positive mark but zero or negative USD valuation"
            }
            Self::ExposureOverflow => "position exposure sum exceeds i64 money range",
            Self::MissingContract(needle) => {
                return write!(f, "portfolio valuation contract missing: {needle}")
            }
            Self::MissingStartupAssert => "portfolio valuation guard is not asserted at startup",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ValuationViolation {}

/// Validate one position's exact numeric quantity/mark/valuation triple and
/// return the finite quantity safe to publish in JSON. Never invents a mark.
pub fn validate_position_valuation(
    qty_text: &str,
    mark_text: &str,
    value_usd_cents: i64,
) -> Result<f64, ValuationViolation> {
    let qty = qty_text
        .trim()
        .parse::<f64>()
        .map_err(|_| ValuationViolation::NonFiniteQuantity)?;
    if !qty.is_finite() {
        return Err(ValuationViolation::NonFiniteQuantity);
    }
    if qty < 0.0 {
        return Err(ValuationViolation::NegativeQuantity);
    }
    let mark = mark_text
        .trim()
        .parse::<f64>()
        .map_err(|_| ValuationViolation::NonFiniteMark)?;
    if !mark.is_finite() {
        return Err(ValuationViolation::NonFiniteMark);
    }
    if mark < 0.0 {
        return Err(ValuationViolation::NegativeMark);
    }
    if qty > 0.0 {
        if mark <= 0.0 {
            return Err(ValuationViolation::MissingPositiveMark);
        }
        if value_usd_cents <= 0 {
            return Err(ValuationViolation::ZeroValuationForOpenPosition);
        }
    } else if value_usd_cents != 0 {
        return Err(ValuationViolation::ZeroValuationForOpenPosition);
    }
    Ok(qty)
}

/// Checked i128 accumulation: an overflowing exposure is refused (503), never
/// silently wrapped into a negative or tiny equity figure.
pub fn sum_exposure_cents(
    values: impl IntoIterator<Item = i64>,
) -> Result<i64, ValuationViolation> {
    let mut total: i128 = 0;
    for value in values {
        total += i128::from(value);
        if !(-(I64_LIMIT) - 1..=I64_LIMIT).contains(&total) {
            return Err(ValuationViolation::ExposureOverflow);
        }
    }
    Ok(total as i64)
}

/// Non-negative percentage of equity in basis points; zero equity means no
/// percentage is claimed (never division by zero, never fabricated).
pub fn percentage_bps(value_usd_cents: i64, total_equity: i64) -> i32 {
    if total_equity <= 0 {
        return 0;
    }
    ((i128::from(value_usd_cents.max(0)) * 10_000_i128) / i128::from(total_equity))
        .clamp(0, i32::MAX as i128) as i32
}

/// Brace-balanced body of `pub async fn get_portfolio(...) { ... }`.
fn fn_body(src: &str) -> Option<&str> {
    let start = src.find("pub async fn get_portfolio(")?;
    let open = src[start..].find('{')? + start;
    let bytes = src.as_bytes();
    let mut i = open;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&src[open..=i]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

pub fn verify_portfolio_valuation_source(
    portfolio_src: &str,
    main_src: &str,
) -> Result<(), ValuationViolation> {
    let body = fn_body(portfolio_src).ok_or(ValuationViolation::MissingContract(
        "pub async fn get_portfolio(",
    ))?;
    if body.contains(".sum::<i64>()") {
        return Err(ValuationViolation::MissingContract(
            "unchecked i64 exposure sum removed",
        ));
    }
    for needle in [
        "last_mark_exact::text AS mark_text",
        "validate_position_valuation(",
        "sum_exposure_cents(",
        "percentage_bps(",
        "\"is_stale\": is_stale,",
    ] {
        if !portfolio_src.contains(needle) {
            return Err(ValuationViolation::MissingContract(needle));
        }
    }
    if !main_src.contains("verify_portfolio_valuation_source(") {
        return Err(ValuationViolation::MissingStartupAssert);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/src/{rel}", env!("CARGO_MANIFEST_DIR")))
            .expect("source readable")
    }

    fn production() -> Result<(), ValuationViolation> {
        verify_portfolio_valuation_source(&root("saas/portfolio.rs"), &root("main.rs"))
    }

    #[test]
    fn production_valuation_chain_passes() {
        assert_eq!(production(), Ok(()));
    }

    #[test]
    fn finite_position_with_positive_mark_is_accepted() {
        assert_eq!(
            validate_position_valuation("12.50000000", "3.20000000", 4000),
            Ok(12.5)
        );
        assert_eq!(validate_position_valuation("0", "0", 0), Ok(0.0));
    }

    #[test]
    fn unmarked_open_position_fails_closed_instead_of_zero_equity() {
        assert_eq!(
            validate_position_valuation("12.5", "0.00000000", 0),
            Err(ValuationViolation::MissingPositiveMark)
        );
        assert_eq!(
            validate_position_valuation("12.5", "3.20000000", 0),
            Err(ValuationViolation::ZeroValuationForOpenPosition)
        );
    }

    #[test]
    fn non_finite_and_negative_inputs_fail_closed() {
        assert_eq!(
            validate_position_valuation("NaN", "1.0", 0),
            Err(ValuationViolation::NonFiniteQuantity)
        );
        assert_eq!(
            validate_position_valuation("inf", "1.0", 0),
            Err(ValuationViolation::NonFiniteQuantity)
        );
        assert_eq!(
            validate_position_valuation("-1.0", "1.0", -100),
            Err(ValuationViolation::NegativeQuantity)
        );
        assert_eq!(
            validate_position_valuation("1.0", "-1.0", -100),
            Err(ValuationViolation::NegativeMark)
        );
        assert_eq!(
            validate_position_valuation("1.0", "NaN", 0),
            Err(ValuationViolation::NonFiniteMark)
        );
    }

    #[test]
    fn exposure_sum_is_checked_not_wrapping() {
        assert_eq!(sum_exposure_cents([1, 2, -3, 4]), Ok(4));
        assert_eq!(
            sum_exposure_cents([i64::MAX, i64::MAX]),
            Err(ValuationViolation::ExposureOverflow)
        );
        assert_eq!(
            sum_exposure_cents([i64::MIN, i64::MIN]),
            Err(ValuationViolation::ExposureOverflow)
        );
    }

    #[test]
    fn percentage_bps_is_bounded() {
        assert_eq!(percentage_bps(250, 100_000), 25);
        assert_eq!(percentage_bps(0, 0), 0);
        assert_eq!(percentage_bps(-500, 0), 0);
        assert_eq!(percentage_bps(1_000_000, 1), i32::MAX);
    }

    #[test]
    fn reverting_to_zero_mark_or_unchecked_sum_fails_closed() {
        let mut bad = root("saas/portfolio.rs");
        bad = bad.replace("last_mark_exact::text AS mark_text, ", "");
        assert_eq!(
            verify_portfolio_valuation_source(&bad, &root("main.rs")),
            Err(ValuationViolation::MissingContract(
                "last_mark_exact::text AS mark_text"
            ))
        );
        let bad_sum = root("saas/portfolio.rs").replace("sum_exposure_cents(", ".sum::<i64>() // ");
        assert_eq!(
            verify_portfolio_valuation_source(&bad_sum, &root("main.rs")),
            Err(ValuationViolation::MissingContract(
                "unchecked i64 exposure sum removed"
            ))
        );
    }

    #[test]
    fn dropping_the_startup_assert_fails_closed() {
        let bad_main = root("main.rs").replace("verify_portfolio_valuation_source(", "");
        assert_eq!(
            verify_portfolio_valuation_source(&root("saas/portfolio.rs"), &bad_main),
            Err(ValuationViolation::MissingStartupAssert)
        );
    }

    #[test]
    fn violations_have_actionable_display() {
        assert!(ValuationViolation::MissingPositiveMark
            .to_string()
            .contains("positive last mark"));
        assert!(ValuationViolation::ExposureOverflow
            .to_string()
            .contains("i64"));
    }
}
