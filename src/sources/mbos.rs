//! Federal Reserve Bank of Philadelphia, Manufacturing Business Outlook
//! Survey: seasonally adjusted diffusion indexes, monthly from May 1968.
//!
//! The file is a plain CSV with a `DATE` column in `May-68` form and one
//! column per index. Codes ending in `C` are current-month readings and codes
//! ending in `F` are expectations six months ahead.

use anyhow::{Context, Result, bail};

use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, Series, SourceRef, Status};
use crate::sources::{Cadence, Fetch, FetchCx, RawDoc, Source};

const DATA_URL: &str = "https://www.philadelphiafed.org/-/media/FRBP/Assets/Surveys-And-Data/MBOS/Historical-Data/Diffusion-Indexes/bos_dif.csv";
const HOME_URL: &str =
    "https://www.philadelphiafed.org/surveys-and-data/regional-economic-analysis/manufacturing-business-outlook-survey";

/// The survey's first month. The file's two-digit years are resolved by
/// counting forward from here, so there is no century guess to go stale.
const FIRST: Period = Period::Month { year: 1968, month: 5 };

const MONTH_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Column code and what it measures. A column not listed here is kept under
/// its code, so a new index from the publisher is not silently dropped.
const TITLES: [(&str, &str); 21] = [
    ("GAC", "General business activity, current"),
    ("NOC", "New orders, current"),
    ("SHC", "Shipments, current"),
    ("UOC", "Unfilled orders, current"),
    ("DTC", "Delivery times, current"),
    ("IVC", "Inventories, current"),
    ("PPC", "Prices paid, current"),
    ("PRC", "Prices received, current"),
    ("NEC", "Number of employees, current"),
    ("AWC", "Average employee workweek, current"),
    ("GAF", "General business activity, six months ahead"),
    ("NOF", "New orders, six months ahead"),
    ("SHF", "Shipments, six months ahead"),
    ("UOF", "Unfilled orders, six months ahead"),
    ("DTF", "Delivery times, six months ahead"),
    ("IVF", "Inventories, six months ahead"),
    ("PPF", "Prices paid, six months ahead"),
    ("PRF", "Prices received, six months ahead"),
    ("NEF", "Number of employees, six months ahead"),
    ("AWF", "Average employee workweek, six months ahead"),
    ("CEF", "Capital expenditures, six months ahead"),
];

pub struct Mbos;

impl Source for Mbos {
    fn id(&self) -> &'static str {
        "mbos"
    }

    fn label(&self) -> &'static str {
        "Manufacturing Business Outlook Survey"
    }

    fn publisher(&self) -> &'static str {
        "Federal Reserve Bank of Philadelphia"
    }

    fn home_url(&self) -> &'static str {
        HOME_URL
    }

    fn terms(&self) -> &'static str {
        "Cite the Federal Reserve Bank of Philadelphia as the source."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Daily
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let got = cx.fetcher.get(DATA_URL)?;
        Ok(Fetch::full(vec![RawDoc {
            name: "bos_dif.csv".into(),
            url: got.url,
            bytes: got.bytes,
        }]))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let doc = docs.first().context("the survey file is missing")?;
        parse_csv(&doc.bytes)
    }
}

pub fn parse_csv(bytes: &[u8]) -> Result<Vec<Series>> {
    let mut reader = csv::ReaderBuilder::new().trim(csv::Trim::All).from_reader(bytes);
    let headers = reader.headers().context("reading the header row")?.clone();
    if headers.get(0).map(str::to_ascii_uppercase).as_deref() != Some("DATE") {
        bail!("first column is {:?}, expected DATE", headers.get(0));
    }
    let codes: Vec<String> = headers.iter().skip(1).map(str::to_ascii_uppercase).collect();
    if codes.is_empty() {
        bail!("no index columns after DATE");
    }
    let mut columns: Vec<Vec<Observation>> = vec![Vec::new(); codes.len()];

    let mut expected = FIRST;
    for (row_no, record) in reader.records().enumerate() {
        let line = row_no + 2;
        let record = record.with_context(|| format!("line {line}"))?;
        let date = record.get(0).unwrap_or_default();
        if date.is_empty() && record.iter().all(str::is_empty) {
            continue;
        }
        check_date(date, expected).with_context(|| format!("line {line}"))?;
        for (i, column) in columns.iter_mut().enumerate() {
            let cell = record.get(i + 1).unwrap_or_default();
            let obs = if cell.is_empty() {
                Observation::missing(expected, Status::NotAvailable)
            } else {
                let v: f64 = cell
                    .parse()
                    .with_context(|| format!("line {line}, column {}: {cell:?} is not a number", codes[i]))?;
                Observation::new(expected, v)
            };
            column.push(obs);
        }
        expected = expected.next();
    }
    if columns[0].is_empty() {
        bail!("the file has a header but no data rows");
    }

    let series = codes
        .iter()
        .zip(columns)
        .map(|(code, obs)| Series {
            id: format!("mbos.{}", code.to_ascii_lowercase()),
            title: title_for(code),
            geo: Geo {
                kind: GeoKind::District,
                code: "3".into(),
                name: "Third Federal Reserve District".into(),
            },
            freq: Freq::Monthly,
            unit: "diffusion index".into(),
            adjust: Adjust::Sa,
            source: SourceRef {
                name: "Federal Reserve Bank of Philadelphia, Manufacturing Business Outlook Survey".into(),
                url: HOME_URL.into(),
                code: Some(code.clone()),
            },
            notes: Vec::new(),
            obs,
        })
        .collect();
    Ok(series)
}

fn title_for(code: &str) -> String {
    TITLES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, t)| (*t).to_string())
        .unwrap_or_else(|| code.to_string())
}

/// A row's `Mon-YY` date must be exactly the next month in sequence. That
/// catches a skipped, repeated or reordered row instead of mislabeling
/// everything after it.
fn check_date(text: &str, expected: Period) -> Result<()> {
    let Period::Month { year, month } = expected else {
        bail!("internal: the survey is monthly");
    };
    let want = format!("{}-{:02}", MONTH_ABBR[usize::from(month) - 1], year.rem_euclid(100));
    if !text.eq_ignore_ascii_case(&want) {
        bail!("date is {text:?} but the next month in sequence is {want:?} ({expected})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = include_str!("../../tests/fixtures/mbos/bos_dif_head.csv");

    fn find<'a>(series: &'a [Series], id: &str) -> &'a Series {
        series
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("no series {id}"))
    }

    #[test]
    fn parses_the_published_layout() {
        let series = parse_csv(HEAD.as_bytes()).unwrap();
        assert_eq!(series.len(), 21);
        let gac = find(&series, "mbos.gac");
        assert_eq!(gac.title, "General business activity, current");
        assert_eq!(gac.obs[0].p.to_string(), "1968-05");
        assert_eq!(gac.obs[0].v, Some(32.2));
        // August 1968 is the first negative reading in the file.
        assert_eq!(gac.value_at("1968-08".parse().unwrap()), Some(-3.9));
        let cef = find(&series, "mbos.cef");
        assert_eq!(cef.obs[0].v, Some(22.7));
    }

    #[test]
    fn years_roll_forward_from_the_first_month() {
        let series = parse_csv(HEAD.as_bytes()).unwrap();
        let gac = find(&series, "mbos.gac");
        let last = gac.obs.last().unwrap();
        assert_eq!(last.p.to_string(), "1969-06");
        assert_eq!(gac.obs.len(), 14);
    }

    #[test]
    fn two_digit_years_cross_the_century_without_a_pivot() {
        // Row 380 (counting from zero) is January 2000; row 381 is February.
        let mut text = String::from("DATE,GAC\n");
        let mut p = FIRST;
        for i in 0..=381 {
            let Period::Month { year, month } = p else {
                unreachable!()
            };
            text.push_str(&format!(
                "{}-{:02},{}\n",
                MONTH_ABBR[usize::from(month) - 1],
                year % 100,
                i
            ));
            p = p.next();
        }
        let series = parse_csv(text.as_bytes()).unwrap();
        let last = series[0].obs.last().unwrap();
        assert_eq!(last.p.to_string(), "2000-02");
        assert_eq!(series[0].value_at("2000-01".parse().unwrap()), Some(380.0));
    }

    #[test]
    fn a_skipped_month_is_an_error_not_a_shifted_series() {
        let text = "DATE,GAC\nMay-68,1.0\nJul-68,2.0\n";
        let err = parse_csv(text.as_bytes()).unwrap_err();
        assert!(format!("{err:#}").contains("next month in sequence"), "{err:#}");
    }

    #[test]
    fn a_blank_cell_is_an_explicit_gap() {
        let text = "DATE,GAC,NOC\nMay-68,1.0,\nJun-68,2.0,3.0\n";
        let series = parse_csv(text.as_bytes()).unwrap();
        let noc = find(&series, "mbos.noc");
        assert_eq!(noc.obs[0].v, None);
        assert_eq!(noc.obs[0].st, Status::NotAvailable);
        assert_eq!(noc.obs[1].v, Some(3.0));
    }

    #[test]
    fn an_unknown_column_is_kept_under_its_code() {
        let text = "DATE,GAC,ZZZ\nMay-68,1.0,9.0\n";
        let series = parse_csv(text.as_bytes()).unwrap();
        assert_eq!(find(&series, "mbos.zzz").title, "ZZZ");
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(parse_csv(b"<html>Access Denied</html>").is_err());
        assert!(parse_csv(b"DATE,GAC\n").is_err());
        assert!(parse_csv(b"DATE,GAC\nMay-68,abc\n").is_err());
    }
}
