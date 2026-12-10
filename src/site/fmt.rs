//! Number and date formatting for text that readers see.

use anyhow::{Context, Result};
use jiff::Timestamp;

use crate::catalog::TIME_ZONE;

/// A number with thousands separators and a true minus sign.
pub fn num(v: f64, decimals: usize) -> String {
    let digits = format!("{:.*}", decimals, v.abs());
    let rounds_to_zero = digits.chars().all(|c| c == '0' || c == '.');
    let (int, frac) = match digits.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (digits.as_str(), None),
    };
    let mut out = String::new();
    if v < 0.0 && !rounds_to_zero {
        out.push('\u{2212}');
    }
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if let Some(frac) = frac {
        out.push('.');
        out.push_str(frac);
    }
    out
}

/// A plain machine-readable number for CSV files: no separators, ASCII minus.
pub fn csv_num(v: Option<f64>) -> String {
    v.map(|v| v.to_string()).unwrap_or_default()
}

/// `December 9, 2026`, in the region's time zone, from an RFC 3339 timestamp.
pub fn long_date(timestamp: &str) -> Result<String> {
    let ts: Timestamp = timestamp
        .parse()
        .with_context(|| format!("{timestamp:?} is not a timestamp"))?;
    let local = ts
        .in_tz(TIME_ZONE)
        .with_context(|| format!("loading time zone {TIME_ZONE}"))?;
    Ok(local.strftime("%B %-d, %Y").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_get_separators_and_a_real_minus() {
        assert_eq!(num(3145.3, 1), "3,145.3");
        assert_eq!(num(6329118.0, 0), "6,329,118");
        assert_eq!(num(-3.9, 1), "\u{2212}3.9");
        assert_eq!(num(999.0, 0), "999");
        assert_eq!(num(1000.0, 0), "1,000");
        assert_eq!(num(0.0, 1), "0.0");
    }

    #[test]
    fn a_value_that_rounds_to_zero_has_no_sign() {
        assert_eq!(num(-0.04, 1), "0.0");
    }

    #[test]
    fn csv_numbers_are_plain() {
        assert_eq!(csv_num(Some(-3.9)), "-3.9");
        assert_eq!(csv_num(Some(3145.3)), "3145.3");
        assert_eq!(csv_num(None), "");
    }

    #[test]
    fn dates_are_shown_in_eastern_time() {
        // 03:30 UTC on the 10th is still the evening of the 9th in Philadelphia.
        assert_eq!(long_date("2026-12-10T03:30:00Z").unwrap(), "December 9, 2026");
        assert_eq!(long_date("2026-07-04T16:00:00Z").unwrap(), "July 4, 2026");
        assert!(long_date("yesterday").is_err());
    }
}
