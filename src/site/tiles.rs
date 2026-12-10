//! The headline figures at the top of the page: one number each, what it
//! changed by, and a small trend line. All of it is static markup.

use crate::derive;
use crate::model::{Period, Series};

pub struct TileView {
    pub label: String,
    pub value: String,
    pub delta: Option<DeltaView>,
    /// Inline SVG, built here from numbers only.
    pub spark: Option<String>,
    /// The period and any qualifier, such as "seasonally adjusted".
    pub meta: String,
}

pub struct DeltaView {
    /// `up`, `down` or `flat`: which way the figure moved.
    pub arrow: &'static str,
    /// `good`, `bad` or `neutral`: what that movement means for the region.
    /// It colors the arrow only; the words carry the meaning on their own.
    pub tone: &'static str,
    pub text: String,
}

/// Which direction of change is the welcome one.
#[derive(Clone, Copy)]
pub enum Better {
    Higher,
    Lower,
}

/// The change from a year earlier, or from the nearest earlier period with
/// a value when that one is missing, in which case the period is named.
/// `amount` formats the size of the change, without a sign.
pub fn delta(series: &Series, at: Period, better: Better, amount: impl Fn(f64) -> String) -> Option<DeltaView> {
    let now = series.value_at(at)?;
    let (base_period, base, exact) = derive::year_earlier(series, at)?;
    let since = if exact {
        "a year earlier".to_string()
    } else {
        base_period.label()
    };
    let change = now - base;
    let size = amount(change.abs());
    // If the change is too small to show, say so rather than "up 0".
    let shows = size.chars().any(|c| ('1'..='9').contains(&c));
    let (arrow, text) = if !shows {
        ("flat", format!("Unchanged from {since}"))
    } else if change > 0.0 {
        ("up", format!("Up {size} from {since}"))
    } else {
        ("down", format!("Down {size} from {since}"))
    };
    let tone = match (arrow, better) {
        ("flat", _) => "neutral",
        ("up", Better::Higher) | ("down", Better::Lower) => "good",
        _ => "bad",
    };
    Some(DeltaView { arrow, tone, text })
}

const SPARK_WIDTH: f64 = 120.0;
const SPARK_HEIGHT: f64 = 32.0;
const SPARK_PAD: f64 = 4.0;

/// A small line of the last `points` periods ending at the latest value,
/// with a dot on that value. A gap in the data is a gap in the line.
pub fn sparkline(series: &Series, points: usize) -> Option<String> {
    let last = series.obs.iter().rposition(|o| o.v.is_some())?;
    let start = (last + 1).saturating_sub(points);
    let window: Vec<Option<f64>> = series.obs[start..=last].iter().map(|o| o.v).collect();
    let valued: Vec<f64> = window.iter().flatten().copied().collect();
    if valued.len() < 2 {
        return None;
    }
    let (lo, hi) = valued.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
        (lo.min(*v), hi.max(*v))
    });
    let x = |i: usize| SPARK_PAD + (SPARK_WIDTH - 2.0 * SPARK_PAD) * i as f64 / (window.len() - 1) as f64;
    let y = |v: f64| {
        if hi > lo {
            SPARK_HEIGHT - SPARK_PAD - (SPARK_HEIGHT - 2.0 * SPARK_PAD) * (v - lo) / (hi - lo)
        } else {
            SPARK_HEIGHT / 2.0
        }
    };

    let mut svg = format!(
        r#"<svg class="spark" viewBox="0 0 {SPARK_WIDTH} {SPARK_HEIGHT}" width="{SPARK_WIDTH}" height="{SPARK_HEIGHT}" aria-hidden="true" focusable="false">"#
    );
    let mut run: Vec<String> = Vec::new();
    let flush = |run: &mut Vec<String>, svg: &mut String| {
        if run.len() > 1 {
            svg.push_str(&format!(r#"<polyline class="spark-line" points="{}"/>"#, run.join(" ")));
        }
        run.clear();
    };
    for (i, v) in window.iter().enumerate() {
        match v {
            Some(v) => run.push(format!("{:.1},{:.1}", x(i), y(*v))),
            None => flush(&mut run, &mut svg),
        }
    }
    flush(&mut run, &mut svg);
    let end = window.len() - 1;
    svg.push_str(&format!(
        r#"<circle class="spark-dot" cx="{:.1}" cy="{:.1}" r="3"/></svg>"#,
        x(end),
        y(valued[valued.len() - 1])
    ));
    Some(svg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, SourceRef, Status};
    use crate::site::fmt;

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    fn series(start: &str, values: &[Option<f64>]) -> Series {
        let mut p = m(start);
        let mut obs = Vec::new();
        for v in values {
            obs.push(match v {
                Some(v) => Observation::new(p, *v),
                None => Observation::missing(p, Status::NotCollected),
            });
            p = p.next();
        }
        Series {
            id: "t".into(),
            title: "t".into(),
            geo: Geo {
                kind: GeoKind::Us,
                code: "US".into(),
                name: "United States".into(),
            },
            freq: Freq::Monthly,
            unit: "percent".into(),
            adjust: Adjust::Sa,
            source: SourceRef {
                name: "t".into(),
                url: "u".into(),
                code: None,
            },
            notes: Vec::new(),
            obs,
        }
    }

    fn points(v: f64) -> String {
        format!("{} points", fmt::num(v, 1))
    }

    #[test]
    fn a_fall_in_unemployment_is_down_and_good() {
        let mut values = vec![Some(4.2)];
        values.extend(std::iter::repeat_n(Some(4.0), 11));
        values.push(Some(3.8));
        let s = series("2025-10", &values);
        let d = delta(&s, m("2026-10"), Better::Lower, points).unwrap();
        assert_eq!((d.arrow, d.tone), ("down", "good"));
        assert_eq!(d.text, "Down 0.4 points from a year earlier");
        let d = delta(&s, m("2026-10"), Better::Higher, points).unwrap();
        assert_eq!((d.arrow, d.tone), ("down", "bad"));
    }

    #[test]
    fn when_the_year_earlier_month_is_missing_the_base_month_is_named() {
        let mut values = vec![Some(4.1), None];
        values.extend(std::iter::repeat_n(Some(4.0), 11));
        values.push(Some(4.5));
        let s = series("2025-09", &values);
        let d = delta(&s, m("2026-10"), Better::Lower, points).unwrap();
        assert_eq!(d.text, "Up 0.4 points from September 2025");
        assert_eq!((d.arrow, d.tone), ("up", "bad"));
    }

    #[test]
    fn a_change_too_small_to_show_is_called_unchanged() {
        let mut values = vec![Some(4.00)];
        values.extend(std::iter::repeat_n(Some(4.0), 11));
        values.push(Some(4.04));
        let s = series("2025-10", &values);
        let d = delta(&s, m("2026-10"), Better::Lower, points).unwrap();
        assert_eq!((d.arrow, d.tone), ("flat", "neutral"));
        assert_eq!(d.text, "Unchanged from a year earlier");
    }

    #[test]
    fn no_delta_without_a_base() {
        let s = series("2026-09", &[Some(4.0), Some(3.9)]);
        assert!(delta(&s, m("2026-10"), Better::Lower, points).is_none());
    }

    #[test]
    fn the_sparkline_breaks_at_a_gap_and_ends_on_the_latest_value() {
        let s = series("2026-01", &[Some(1.0), Some(2.0), None, Some(4.0), Some(3.0), None]);
        let svg = sparkline(&s, 24).unwrap();
        assert_eq!(svg.matches("<polyline").count(), 2, "{svg}");
        assert_eq!(svg.matches("<circle").count(), 1);
        assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"));
        // Five periods are drawn (the trailing gap is not), so the dot sits
        // at the right edge, on the value 3 of a 1-to-4 range.
        assert!(svg.contains(r#"cx="116.0" cy="12.0""#), "{svg}");
        assert!(!svg.contains("NaN"));
    }

    #[test]
    fn the_sparkline_takes_only_the_last_points_and_survives_a_flat_series() {
        let values: Vec<_> = (0..40).map(|_| Some(5.0)).collect();
        let svg = sparkline(&series("2023-01", &values), 24).unwrap();
        assert_eq!(svg.matches(',').count(), 24, "24 points in one polyline");
        assert!(svg.contains(r#"cy="16.0""#), "a flat line sits in the middle");
        assert!(sparkline(&series("2026-01", &[Some(1.0)]), 24).is_none());
        assert!(sparkline(&series("2026-01", &[None, None]), 24).is_none());
    }
}
