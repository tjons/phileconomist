//! Core data types shared by every source and by the site builder.

use std::fmt;
use std::str::FromStr;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A reporting period. Stored and exchanged as `2026-11`, `2026-Q3` or `2026`.
///
/// Ordering is chronological within one frequency; a series never mixes
/// frequencies, so the cross-variant order is never relied on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Period {
    Month { year: i32, month: u8 },
    Quarter { year: i32, quarter: u8 },
    Year(i32),
}

impl Period {
    pub fn month(year: i32, month: u8) -> anyhow::Result<Self> {
        if !(1..=12).contains(&month) {
            bail!("month {month} is out of range");
        }
        Ok(Period::Month { year, month })
    }

    pub fn year(&self) -> i32 {
        match *self {
            Period::Month { year, .. } | Period::Quarter { year, .. } | Period::Year(year) => year,
        }
    }

    /// The period immediately after this one.
    pub fn next(&self) -> Self {
        match *self {
            Period::Month { year, month: 12 } => Period::Month {
                year: year + 1,
                month: 1,
            },
            Period::Month { year, month } => Period::Month { year, month: month + 1 },
            Period::Quarter { year, quarter: 4 } => Period::Quarter {
                year: year + 1,
                quarter: 1,
            },
            Period::Quarter { year, quarter } => Period::Quarter {
                year,
                quarter: quarter + 1,
            },
            Period::Year(year) => Period::Year(year + 1),
        }
    }

    /// The period immediately before this one.
    pub fn prev(&self) -> Self {
        match *self {
            Period::Month { year, month: 1 } => Period::Month {
                year: year - 1,
                month: 12,
            },
            Period::Month { year, month } => Period::Month { year, month: month - 1 },
            Period::Quarter { year, quarter: 1 } => Period::Quarter {
                year: year - 1,
                quarter: 4,
            },
            Period::Quarter { year, quarter } => Period::Quarter {
                year,
                quarter: quarter - 1,
            },
            Period::Year(year) => Period::Year(year - 1),
        }
    }

    /// The same month or quarter `n` years earlier.
    pub fn years_back(&self, n: i32) -> Self {
        match *self {
            Period::Month { year, month } => Period::Month { year: year - n, month },
            Period::Quarter { year, quarter } => Period::Quarter {
                year: year - n,
                quarter,
            },
            Period::Year(year) => Period::Year(year - n),
        }
    }

    /// Reader-facing label: `November 2026`, `2026 Q3`, `2026`.
    pub fn label(&self) -> String {
        match *self {
            Period::Month { year, month } => {
                format!("{} {year}", MONTH_NAMES[usize::from(month) - 1])
            }
            Period::Quarter { year, quarter } => format!("{year} Q{quarter}"),
            Period::Year(year) => year.to_string(),
        }
    }

    /// The month name alone, for sentences that already carry the year.
    pub fn month_name(&self) -> Option<&'static str> {
        match *self {
            Period::Month { month, .. } => Some(MONTH_NAMES[usize::from(month) - 1]),
            _ => None,
        }
    }
}

impl fmt::Display for Period {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Period::Month { year, month } => write!(f, "{year:04}-{month:02}"),
            Period::Quarter { year, quarter } => write!(f, "{year:04}-Q{quarter}"),
            Period::Year(year) => write!(f, "{year:04}"),
        }
    }
}

impl FromStr for Period {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        let bad = || format!("{s:?} is not a period (expected 2026-11, 2026-Q3 or 2026)");
        match s.split_once('-') {
            None => Ok(Period::Year(s.parse().with_context(bad)?)),
            Some((y, rest)) => {
                let year: i32 = y.parse().with_context(bad)?;
                if let Some(q) = rest.strip_prefix('Q') {
                    let quarter: u8 = q.parse().with_context(bad)?;
                    if !(1..=4).contains(&quarter) {
                        bail!(bad());
                    }
                    Ok(Period::Quarter { year, quarter })
                } else {
                    let month: u8 = rest.parse().with_context(bad)?;
                    Period::month(year, month).with_context(bad)
                }
            }
        }
    }
}

impl TryFrom<String> for Period {
    type Error = anyhow::Error;
    fn try_from(s: String) -> anyhow::Result<Self> {
        s.parse()
    }
}

impl From<Period> for String {
    fn from(p: Period) -> String {
        p.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Freq {
    #[serde(rename = "M")]
    Monthly,
    #[serde(rename = "Q")]
    Quarterly,
    #[serde(rename = "A")]
    Annual,
}

/// Why a value is what it is, or why it is missing. A gap is always an
/// explicit `None` value with one of these, never a zero or an interpolation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Final,
    Prelim,
    Revised,
    /// Gap-filled by this project or keyed by hand from a source document.
    Estimated,
    /// A sum with at least one suppressed input; a lower bound.
    Partial,
    Suppressed,
    /// The publisher did not collect this period at all.
    NotCollected,
    NotAvailable,
}

impl Status {
    pub fn is_final(&self) -> bool {
        *self == Status::Final
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adjust {
    Sa,
    Nsa,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeoKind {
    Us,
    State,
    /// A Federal Reserve district.
    District,
    Msa,
    County,
    City,
    Facility,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Geo {
    pub kind: GeoKind,
    pub code: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub p: Period,
    pub v: Option<f64>,
    #[serde(default, skip_serializing_if = "Status::is_final")]
    pub st: Status,
    /// Footnote codes exactly as the publisher gave them.
    #[serde(default, rename = "fn", skip_serializing_if = "Vec::is_empty")]
    pub footnotes: Vec<String>,
}

impl Observation {
    pub fn new(p: Period, v: f64) -> Self {
        Observation {
            p,
            v: Some(v),
            st: Status::Final,
            footnotes: Vec::new(),
        }
    }

    pub fn missing(p: Period, st: Status) -> Self {
        Observation {
            p,
            v: None,
            st,
            footnotes: Vec::new(),
        }
    }
}

/// Where a series comes from, for citation on the page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRef {
    pub name: String,
    pub url: String,
    /// The publisher's own identifier for the series, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// A methodology break or caveat, optionally tied to one period.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<Period>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Series {
    /// Stable identifier, for example `unemp_rate.sa.msa37980`.
    pub id: String,
    pub title: String,
    pub geo: Geo,
    pub freq: Freq,
    pub unit: String,
    pub adjust: Adjust,
    pub source: SourceRef,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
    /// Chronological, with no period skipped: a gap is a `None` value.
    pub obs: Vec<Observation>,
}

impl Series {
    /// The most recent observation that carries a value.
    pub fn latest(&self) -> Option<&Observation> {
        self.obs.iter().rev().find(|o| o.v.is_some())
    }

    /// The most recent valued observation strictly before `p`.
    pub fn latest_before(&self, p: Period) -> Option<&Observation> {
        self.obs.iter().rev().find(|o| o.p < p && o.v.is_some())
    }

    pub fn value_at(&self, p: Period) -> Option<f64> {
        self.obs.iter().find(|o| o.p == p).and_then(|o| o.v)
    }

    pub fn data_through(&self) -> Option<Period> {
        self.latest().map(|o| o.p)
    }
}

/// Everything one source produced in one accepted run. This is the unit that
/// is kept as "last good" on disk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceData {
    pub source: String,
    pub fetched_at: String,
    pub series: Vec<Series>,
}

impl SourceData {
    pub fn data_through(&self) -> Option<Period> {
        self.series.iter().filter_map(Series::data_through).max()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn period_round_trips_through_text() {
        for text in ["2026-11", "1968-05", "2026-Q3", "2025"] {
            let p: Period = text.parse().unwrap();
            assert_eq!(p.to_string(), text);
        }
    }

    #[test]
    fn period_rejects_nonsense() {
        for text in ["2026-13", "2026-Q5", "2026-00", "twenty", "2026-", ""] {
            assert!(text.parse::<Period>().is_err(), "{text:?} should not parse");
        }
    }

    #[test]
    fn period_steps_across_year_ends() {
        let dec = Period::Month { year: 1999, month: 12 };
        assert_eq!(dec.next(), Period::Month { year: 2000, month: 1 });
        let q4 = Period::Quarter { year: 2025, quarter: 4 };
        assert_eq!(q4.next(), Period::Quarter { year: 2026, quarter: 1 });
        assert_eq!(dec.years_back(9), Period::Month { year: 1990, month: 12 });
        let jan = Period::Month { year: 2000, month: 1 };
        assert_eq!(jan.prev(), dec);
        assert_eq!(dec.next().prev(), dec);
        assert_eq!(q4.next().prev(), q4);
        assert_eq!(Period::Year(2026).prev(), Period::Year(2025));
    }

    #[test]
    fn period_orders_chronologically() {
        let a: Period = "2025-12".parse().unwrap();
        let b: Period = "2026-01".parse().unwrap();
        assert!(a < b);
    }

    #[test]
    fn labels_read_naturally() {
        assert_eq!("2026-11".parse::<Period>().unwrap().label(), "November 2026");
        assert_eq!("2026-Q3".parse::<Period>().unwrap().label(), "2026 Q3");
        assert_eq!("2025".parse::<Period>().unwrap().label(), "2025");
    }

    #[test]
    fn observation_json_is_compact_and_keeps_gaps_explicit() {
        let p: Period = "2025-10".parse().unwrap();
        let gap = Observation::missing(p, Status::NotCollected);
        let json = serde_json::to_string(&gap).unwrap();
        assert_eq!(json, r#"{"p":"2025-10","v":null,"st":"not_collected"}"#);
        let ok = Observation::new(p, 3.8);
        assert_eq!(serde_json::to_string(&ok).unwrap(), r#"{"p":"2025-10","v":3.8}"#);
        let back: Observation = serde_json::from_str(&json).unwrap();
        assert_eq!(back, gap);
    }

    #[test]
    fn latest_skips_trailing_gaps() {
        let mk = |text: &str, v: Option<f64>| Observation {
            p: text.parse().unwrap(),
            v,
            st: if v.is_some() {
                Status::Final
            } else {
                Status::NotAvailable
            },
            footnotes: Vec::new(),
        };
        let s = Series {
            id: "x".into(),
            title: "x".into(),
            geo: Geo {
                kind: GeoKind::Us,
                code: "US".into(),
                name: "United States".into(),
            },
            freq: Freq::Monthly,
            unit: "index".into(),
            adjust: Adjust::None,
            source: SourceRef {
                name: "t".into(),
                url: "u".into(),
                code: None,
            },
            notes: Vec::new(),
            obs: vec![mk("2026-01", Some(1.0)), mk("2026-02", Some(2.0)), mk("2026-03", None)],
        };
        assert_eq!(s.latest().unwrap().v, Some(2.0));
        assert_eq!(s.data_through().unwrap().to_string(), "2026-02");
        assert_eq!(s.latest_before("2026-02".parse().unwrap()).unwrap().v, Some(1.0));
    }
}
