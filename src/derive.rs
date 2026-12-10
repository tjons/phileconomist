//! Calculations on series: the figures the page shows that no publisher
//! hands over ready-made. A derived value is only as good as its inputs, so
//! a gap in an input is a gap in the result, never a guess.

use crate::model::{Freq, Observation, Period, Series, Status};

/// A copy of `base`'s descriptive fields under a new identity, with new
/// observations. Derived series are never stored, only charted.
fn derived(base: &Series, id: &str, title: &str, unit: &str, freq: Freq, obs: Vec<Observation>) -> Series {
    Series {
        id: id.to_string(),
        title: title.to_string(),
        geo: base.geo.clone(),
        freq,
        unit: unit.to_string(),
        adjust: base.adjust,
        source: base.source.clone(),
        notes: base.notes.clone(),
        obs,
    }
}

/// How much weight a status carries when two inputs are combined: the
/// result takes the heavier one.
fn weight(st: Status) -> u8 {
    match st {
        Status::Final => 0,
        Status::Revised => 1,
        Status::Prelim => 2,
        Status::Estimated => 3,
        Status::Partial => 4,
        Status::NotAvailable => 5,
        Status::Suppressed => 6,
        Status::NotCollected => 7,
    }
}

fn heavier(a: Status, b: Status) -> Status {
    if weight(b) > weight(a) { b } else { a }
}

/// Apply `f` to every value.
pub fn map(series: &Series, id: &str, title: &str, unit: &str, f: impl Fn(f64) -> f64) -> Series {
    let obs = series
        .obs
        .iter()
        .map(|o| Observation {
            p: o.p,
            v: o.v.map(&f),
            st: o.st,
            footnotes: Vec::new(),
        })
        .collect();
    derived(series, id, title, unit, series.freq, obs)
}

/// Combine two series period by period over the span they share. Where
/// either has no value the result has none.
pub fn combine(a: &Series, b: &Series, id: &str, title: &str, unit: &str, f: impl Fn(f64, f64) -> f64) -> Series {
    let mut obs = Vec::new();
    for oa in &a.obs {
        let Some(ob) = b.obs.iter().find(|o| o.p == oa.p) else {
            continue;
        };
        let v = match (oa.v, ob.v) {
            (Some(x), Some(y)) => Some(f(x, y)),
            _ => None,
        };
        // A missing input decides the status on its own; otherwise the
        // less settled of the two does.
        let st = match (oa.v, ob.v) {
            (None, Some(_)) => oa.st,
            (Some(_), None) => ob.st,
            _ => heavier(oa.st, ob.st),
        };
        obs.push(Observation {
            p: oa.p,
            v,
            st,
            footnotes: Vec::new(),
        });
    }
    derived(a, id, title, unit, a.freq, obs)
}

/// Rescale so that `base` is 100. `None` if the series has no value there.
pub fn index_to(series: &Series, base: Period, id: &str, title: &str) -> Option<Series> {
    let at_base = series.value_at(base).filter(|v| *v != 0.0)?;
    Some(map(series, id, title, "index", |v| v / at_base * 100.0))
}

/// Calendar-year averages of a monthly or quarterly series, for years with
/// every month or quarter present. A year with a gap is left out rather
/// than averaged short.
pub fn annual_average(series: &Series, id: &str, title: &str) -> Series {
    let mut obs = Vec::new();
    let Some(first) = series.obs.first().map(|o| o.p.year()) else {
        return derived(series, id, title, &series.unit, Freq::Annual, obs);
    };
    let last = series.obs.last().map_or(first, |o| o.p.year());
    let per_year = if series.freq == Freq::Quarterly { 4 } else { 12 };
    let mut pending_gap = Vec::new();
    for year in first..=last {
        let parts: Vec<f64> = series
            .obs
            .iter()
            .filter(|o| o.p.year() == year && !matches!(o.p, Period::Year(_)))
            .filter_map(|o| o.v)
            .collect();
        if parts.len() == per_year {
            obs.append(&mut pending_gap);
            obs.push(Observation::new(
                Period::Year(year),
                parts.iter().sum::<f64>() / per_year as f64,
            ));
        } else if !obs.is_empty() {
            // An incomplete year between complete ones stays visible as a
            // gap; incomplete years at either end are simply not there.
            pending_gap.push(Observation::missing(Period::Year(year), Status::NotAvailable));
        }
    }
    derived(series, id, title, &series.unit, Freq::Annual, obs)
}

/// Add several series together period by period, over the periods of the
/// first. A period where any of them has no value has none in the total:
/// a sum that is missing a part is not the sum.
pub fn sum_all(parts: &[&Series], id: &str, title: &str) -> Option<Series> {
    let first = parts.first()?;
    let obs = first
        .obs
        .iter()
        .map(|o| {
            let mut total = 0.0;
            let mut st = Status::Final;
            for part in parts {
                match part.obs.iter().find(|x| x.p == o.p) {
                    Some(Observation { v: Some(v), st: s, .. }) => {
                        total += v;
                        st = heavier(st, *s);
                    }
                    Some(x) => return Observation::missing(o.p, x.st),
                    None => return Observation::missing(o.p, Status::NotAvailable),
                }
            }
            Observation {
                p: o.p,
                v: Some(total),
                st,
                footnotes: Vec::new(),
            }
        })
        .collect();
    Some(derived(first, id, title, &first.unit, first.freq, obs))
}

/// Percent change from the same period a year earlier, for every period
/// that has one.
pub fn change_over_year(series: &Series, id: &str, title: &str) -> Series {
    let obs = series
        .obs
        .iter()
        .filter_map(|o| {
            let base = series.obs.iter().find(|x| x.p == o.p.years_back(1))?;
            let v = match (base.v, o.v) {
                (Some(then), Some(now)) => pct_change(then, now),
                _ => None,
            };
            Some(Observation {
                p: o.p,
                v,
                st: if v.is_some() {
                    heavier(o.st, base.st)
                } else {
                    Status::NotAvailable
                },
                footnotes: Vec::new(),
            })
        })
        .collect();
    derived(series, id, title, "percent", series.freq, obs)
}

/// Average yearly growth rate, in percent, that takes `from` to `to` in
/// `years` years.
pub fn annual_growth(from: f64, to: f64, years: i32) -> Option<f64> {
    (from > 0.0 && to > 0.0 && years > 0).then(|| ((to / from).powf(1.0 / f64::from(years)) - 1.0) * 100.0)
}

/// The total of each period and the `n - 1` before it, for periods where all
/// `n` have a value. Twelve months of a monthly series is the usual case:
/// it takes the seasons out and leaves the trend.
pub fn rolling_sum(series: &Series, n: usize, id: &str, title: &str) -> Series {
    let obs = series
        .obs
        .iter()
        .enumerate()
        .filter(|(i, _)| i + 1 >= n)
        .map(|(i, o)| {
            let window = &series.obs[i + 1 - n..=i];
            let total: Option<f64> = window.iter().map(|x| x.v).sum();
            Observation {
                p: o.p,
                v: total,
                st: match total {
                    Some(_) => window.iter().fold(Status::Final, |st, x| heavier(st, x.st)),
                    None => Status::NotAvailable,
                },
                footnotes: Vec::new(),
            }
        })
        .collect();
    derived(series, id, title, &series.unit, series.freq, obs)
}

/// Percent change from `from` to `to`.
pub fn pct_change(from: f64, to: f64) -> Option<f64> {
    (from != 0.0).then(|| (to - from) / from * 100.0)
}

/// The value to compare `at` against for a change over the year: the same
/// period a year earlier if it has a value, otherwise the nearest earlier
/// period that does. The flag says whether it is exactly a year earlier.
pub fn year_earlier(series: &Series, at: Period) -> Option<(Period, f64, bool)> {
    let target = at.years_back(1);
    if let Some(v) = series.value_at(target) {
        return Some((target, v, true));
    }
    let o = series.latest_before(target)?;
    Some((o.p, o.v?, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Adjust, Geo, GeoKind, SourceRef};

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
            unit: "thousands".into(),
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

    #[test]
    fn combining_keeps_gaps_and_says_why() {
        let a = series("2025-09", &[Some(4.0), None, Some(4.2)]);
        let b = series("2025-08", &[Some(9.0), Some(4.4), Some(4.5), Some(4.6), Some(4.7)]);
        let gap = combine(&a, &b, "gap", "Gap", "points", |x, y| x - y);
        let got: Vec<_> = gap.obs.iter().map(|o| (o.p.to_string(), o.v, o.st)).collect();
        assert_eq!(got.len(), 3, "only the months both series cover");
        assert_eq!(got[0].0, "2025-09");
        assert!((got[0].1.unwrap() - (-0.4)).abs() < 1e-9);
        assert_eq!((got[1].1, got[1].2), (None, Status::NotCollected));
        assert!((got[2].1.unwrap() - (-0.4)).abs() < 1e-9);
    }

    #[test]
    fn a_combined_value_is_only_as_settled_as_its_inputs() {
        let mut a = series("2026-10", &[Some(1.0)]);
        let b = series("2026-10", &[Some(2.0)]);
        a.obs[0].st = Status::Prelim;
        assert_eq!(combine(&a, &b, "s", "s", "u", |x, y| x + y).obs[0].st, Status::Prelim);
        assert_eq!(combine(&b, &a, "s", "s", "u", |x, y| x + y).obs[0].st, Status::Prelim);
    }

    #[test]
    fn indexing_puts_the_base_period_at_100() {
        let s = series("2020-01", &[Some(200.0), Some(250.0), Some(125.0), None]);
        let idx = index_to(&s, m("2020-02"), "i", "Index").unwrap();
        let got: Vec<_> = idx.obs.iter().map(|o| o.v).collect();
        assert_eq!(got, vec![Some(80.0), Some(100.0), Some(50.0), None]);
        assert!(
            index_to(&s, m("2020-04"), "i", "Index").is_none(),
            "no value at the base"
        );
        assert!(
            index_to(&s, m("2019-01"), "i", "Index").is_none(),
            "base outside the series"
        );
    }

    #[test]
    fn annual_averages_use_only_complete_years() {
        // 2024 from March (10 months), all of 2025, 2026 through October.
        let values: Vec<Option<f64>> = (0..32).map(|i| Some(f64::from(i))).collect();
        let avg = annual_average(&series("2024-03", &values), "a", "Annual");
        assert_eq!(avg.freq, Freq::Annual);
        assert_eq!(avg.obs.len(), 1);
        assert_eq!(avg.obs[0].p, Period::Year(2025));
        // January 2025 is index 10; the year averages 10..=21.
        assert_eq!(avg.obs[0].v, Some(15.5));
    }

    #[test]
    fn quarterly_series_average_over_four_quarters() {
        // 2024 Q3 and Q4, all of 2025, 2026 Q1.
        let mut s = series("2024-01", &[]);
        s.freq = Freq::Quarterly;
        let mut p: Period = "2024-Q3".parse().unwrap();
        for v in [1.0, 2.0, 10.0, 20.0, 30.0, 40.0, 99.0] {
            s.obs.push(Observation::new(p, v));
            p = p.next();
        }
        let avg = annual_average(&s, "a", "Annual");
        let got: Vec<_> = avg.obs.iter().map(|o| (o.p.to_string(), o.v)).collect();
        assert_eq!(got, vec![("2025".to_string(), Some(25.0))]);
    }

    #[test]
    fn a_year_with_a_missing_month_is_a_gap_between_complete_years() {
        let mut values: Vec<Option<f64>> = (0..36).map(|_| Some(10.0)).collect();
        values[17] = None; // June of the middle year
        let avg = annual_average(&series("2023-01", &values), "a", "Annual");
        let got: Vec<_> = avg.obs.iter().map(|o| (o.p.to_string(), o.v)).collect();
        assert_eq!(
            got,
            vec![
                ("2023".to_string(), Some(10.0)),
                ("2024".to_string(), None),
                ("2025".to_string(), Some(10.0))
            ]
        );
    }

    #[test]
    fn the_year_earlier_base_falls_back_when_that_month_was_not_collected() {
        // September 2025 through October 2026, with October 2025 missing.
        let mut values: Vec<Option<f64>> = (0..14).map(|i| Some(4.0 + f64::from(i) / 10.0)).collect();
        values[1] = None;
        let s = series("2025-09", &values);
        assert_eq!(year_earlier(&s, m("2026-09")), Some((m("2025-09"), 4.0, true)));
        assert_eq!(year_earlier(&s, m("2026-10")), Some((m("2025-09"), 4.0, false)));
        assert_eq!(year_earlier(&s, m("2026-11")), Some((m("2025-11"), 4.2, true)));
        assert_eq!(year_earlier(&s, m("2026-08")), None, "nothing that early");
    }

    #[test]
    fn a_sum_missing_a_part_is_a_gap() {
        let a = series("2026-01", &[Some(1.0), Some(2.0), Some(3.0)]);
        let b = series("2026-01", &[Some(10.0), None, Some(30.0)]);
        let c = series("2026-01", &[Some(100.0), Some(200.0)]);
        let total = sum_all(&[&a, &b, &c], "t", "Total").unwrap();
        let got: Vec<_> = total.obs.iter().map(|o| o.v).collect();
        assert_eq!(got, vec![Some(111.0), None, None]);
        assert_eq!(total.obs[1].st, Status::NotCollected, "the missing part's own reason");
        assert_eq!(
            total.obs[2].st,
            Status::NotAvailable,
            "a part that does not reach that far"
        );
        assert!(sum_all(&[], "t", "Total").is_none());
    }

    #[test]
    fn change_over_the_year_needs_both_ends() {
        let values: Vec<Option<f64>> = vec![
            Some(100.0),
            Some(100.0),
            None,
            Some(100.0),
            Some(100.0),
            Some(100.0),
            Some(100.0),
            Some(100.0),
            Some(100.0),
            Some(100.0),
            Some(100.0),
            Some(100.0),
            Some(105.0),
            Some(98.0),
            Some(110.0),
        ];
        let s = series("2025-01", &values);
        let change = change_over_year(&s, "c", "Change");
        let got: Vec<_> = change.obs.iter().map(|o| (o.p.to_string(), o.v)).collect();
        assert_eq!(
            got,
            vec![
                ("2026-01".to_string(), Some(5.0)),
                ("2026-02".to_string(), Some(-2.0)),
                ("2026-03".to_string(), None),
            ]
        );
    }

    #[test]
    fn annual_growth_compounds() {
        let rate = annual_growth(100.0, 121.0, 2).unwrap();
        assert!((rate - 10.0).abs() < 1e-9);
        assert_eq!(annual_growth(0.0, 5.0, 2), None);
        assert_eq!(annual_growth(5.0, 6.0, 0), None);
    }

    #[test]
    fn a_rolling_total_needs_every_period_in_its_window() {
        let s = series(
            "2026-01",
            &[Some(1.0), Some(2.0), Some(3.0), None, Some(5.0), Some(6.0), Some(7.0)],
        );
        let rolled = rolling_sum(&s, 3, "r", "Rolling");
        let got: Vec<_> = rolled.obs.iter().map(|o| (o.p.to_string(), o.v)).collect();
        assert_eq!(
            got,
            vec![
                ("2026-03".to_string(), Some(6.0)),
                ("2026-04".to_string(), None),
                ("2026-05".to_string(), None),
                ("2026-06".to_string(), None),
                ("2026-07".to_string(), Some(18.0)),
            ]
        );
        let mut estimated = series("2026-01", &[Some(1.0), Some(2.0), Some(3.0)]);
        estimated.obs[1].st = Status::Estimated;
        assert_eq!(rolling_sum(&estimated, 3, "r", "Rolling").obs[0].st, Status::Estimated);
    }

    #[test]
    fn percent_change_is_undefined_from_zero() {
        assert_eq!(pct_change(200.0, 210.0), Some(5.0));
        assert_eq!(pct_change(0.0, 5.0), None);
    }
}
