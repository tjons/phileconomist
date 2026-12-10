//! Federal Housing Finance Agency, purchase-only house price index.
//!
//! FHFA's main metro files carry the Philadelphia area only as four separate
//! metropolitan divisions. A supplemental workbook gives the index for whole
//! metro areas that have divisions, and that is the one used. The national
//! index comes from a separate tab-separated file. Both are quarterly and
//! set to 100 in the first quarter of 1991.

use std::collections::BTreeMap;
use std::io::Cursor;

use anyhow::{Context, Result, bail};
use calamine::{Data, Reader, Xlsx};

use crate::model::{Adjust, Freq, Geo, Observation, Period, Series, SourceRef, Status};
use crate::sources::{self, Cadence, Fetch, FetchCx, RawDoc, Source};

const METRO_URL: &str = "https://www.fhfa.gov/hpi/download/quarterly_datasets/hpi_po_multid_metro.xlsx";
const US_URL: &str = "https://www.fhfa.gov/hpi/download/quarterly_datasets/hpi_po_us_and_census.txt";
const HOME_URL: &str = "https://www.fhfa.gov/data/hpi/datasets";
const SOURCE_NAME: &str = "Federal Housing Finance Agency, House Price Index (purchase-only)";
const METRO_FILE: &str = "hpi_po_multid_metro.xlsx";
const US_FILE: &str = "hpi_po_us_and_census.txt";
const CBSA: &str = "37980";

pub struct Fhfa;

impl Source for Fhfa {
    fn id(&self) -> &'static str {
        "fhfa"
    }

    fn label(&self) -> &'static str {
        "House price index, metro area and United States"
    }

    fn publisher(&self) -> &'static str {
        "Federal Housing Finance Agency"
    }

    fn home_url(&self) -> &'static str {
        HOME_URL
    }

    fn terms(&self) -> &'static str {
        "Public information. Cite the Federal Housing Finance Agency as the source."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Weekly
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let mut docs = Vec::new();
        for (name, url) in [(METRO_FILE, METRO_URL), (US_FILE, US_URL)] {
            let got = cx.fetcher.get(url)?;
            docs.push(RawDoc {
                name: name.into(),
                url: got.url,
                bytes: got.bytes,
            });
        }
        Ok(Fetch::full(docs))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let find = |name: &str| {
            docs.iter()
                .find(|d| d.name == name)
                .with_context(|| format!("{name} is missing"))
        };
        let metro = parse_metro(&find(METRO_FILE)?.bytes).context(METRO_FILE)?;
        let us = parse_us(&find(US_FILE)?.bytes).context(US_FILE)?;
        let mut out = build("msa37980", sources::metro_geo(), metro)?;
        out.extend(build("us", sources::us_geo(), us)?);
        Ok(out)
    }
}

/// A quarter's index, not seasonally adjusted and seasonally adjusted.
type Rows = BTreeMap<Period, (Option<f64>, Option<f64>)>;

fn quarter(year: f64, qtr: f64) -> Result<Period> {
    if year.fract() != 0.0 || qtr.fract() != 0.0 || !(1.0..=4.0).contains(&qtr) || !(1970.0..=2200.0).contains(&year) {
        bail!("{year} Q{qtr} is not a quarter");
    }
    Ok(Period::Quarter {
        year: year as i32,
        quarter: qtr as u8,
    })
}

fn cell_number(cell: Option<&Data>) -> Option<f64> {
    match cell? {
        Data::Float(v) => Some(*v),
        Data::Int(v) => Some(*v as f64),
        Data::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The metro area's rows from the workbook. A few lines of title come before
/// the header row, which is found by its first cell.
fn parse_metro(bytes: &[u8]) -> Result<Rows> {
    let mut workbook: Xlsx<_> = Xlsx::new(Cursor::new(bytes)).context("opening the workbook")?;
    let range = workbook
        .worksheet_range_at(0)
        .context("the workbook has no sheets")?
        .context("reading the first sheet")?;
    let mut rows = range.rows();
    let header = rows
        .by_ref()
        .find(|row| matches!(row.first(), Some(Data::String(s)) if s.trim() == "cbsa_code"))
        .context("no header row starting with cbsa_code")?;
    let col = |name: &str| -> Result<usize> {
        header
            .iter()
            .position(|c| matches!(c, Data::String(s) if s.trim() == name))
            .with_context(|| format!("the sheet has no {name} column"))
    };
    let (yr, qtr, nsa, sa) = (col("yr")?, col("qtr")?, col("index_nsa")?, col("index_sa")?);

    let mut out = Rows::new();
    for row in rows {
        let code = match row.first() {
            Some(Data::Float(v)) => format!("{v:.0}"),
            Some(Data::Int(v)) => v.to_string(),
            Some(Data::String(s)) => s.trim().to_string(),
            _ => continue,
        };
        if code != CBSA {
            continue;
        }
        let period = quarter(
            cell_number(row.get(yr)).context("a row has no year")?,
            cell_number(row.get(qtr)).context("a row has no quarter")?,
        )?;
        out.insert(period, (cell_number(row.get(nsa)), cell_number(row.get(sa))));
    }
    if out.is_empty() {
        bail!("the workbook has no rows for metro area {CBSA}");
    }
    Ok(out)
}

/// The national rows from the tab-separated file, which also carries the
/// nine census divisions.
fn parse_us(bytes: &[u8]) -> Result<Rows> {
    let text = std::str::from_utf8(bytes).context("the file is not text")?;
    let mut lines = text.lines();
    let header: Vec<&str> = lines
        .next()
        .context("the file is empty")?
        .split('\t')
        .map(str::trim)
        .collect();
    let col = |name: &str| -> Result<usize> {
        header
            .iter()
            .position(|h| *h == name)
            .with_context(|| format!("the file has no {name} column"))
    };
    let (division, yr, qtr) = (col("division")?, col("year")?, col("qtr")?);
    let (nsa, sa) = (
        col("index_po_not_seasonally_adjusted")?,
        col("index_po_seasonally_adjusted")?,
    );
    let mut out = Rows::new();
    for (i, line) in lines.enumerate() {
        let fields: Vec<&str> = line.split('\t').map(str::trim).collect();
        if fields.get(division) != Some(&"USA") {
            continue;
        }
        let number = |c: usize| -> Result<f64> {
            let text = fields.get(c).copied().unwrap_or("");
            text.parse()
                .with_context(|| format!("line {}: {text:?} is not a number", i + 2))
        };
        out.insert(quarter(number(yr)?, number(qtr)?)?, (number(nsa).ok(), number(sa).ok()));
    }
    if out.is_empty() {
        bail!("the file has no USA rows");
    }
    Ok(out)
}

/// Two series, unadjusted and adjusted, with every quarter from first to last.
fn build(place: &str, geo: Geo, rows: Rows) -> Result<Vec<Series>> {
    let first = *rows.keys().next().context("no rows")?;
    let last = *rows.keys().next_back().context("no rows")?;
    let mut out = Vec::new();
    for (key, adjust, pick) in [("nsa", Adjust::Nsa, 0usize), ("sa", Adjust::Sa, 1usize)] {
        let mut obs = Vec::new();
        let mut p = first;
        while p <= last {
            let v = rows.get(&p).and_then(|r| if pick == 0 { r.0 } else { r.1 });
            obs.push(match v {
                Some(v) => Observation::new(p, v),
                None => Observation::missing(p, Status::NotAvailable),
            });
            p = p.next();
        }
        out.push(Series {
            id: format!("hpi.po.{key}.{place}"),
            title: "House price index, purchase-only".into(),
            geo: geo.clone(),
            freq: Freq::Quarterly,
            unit: "index, 1991 Q1 = 100".into(),
            adjust,
            source: SourceRef {
                name: SOURCE_NAME.into(),
                url: HOME_URL.into(),
                code: None,
            },
            notes: Vec::new(),
            obs,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKBOOK: &[u8] = include_bytes!("../../tests/fixtures/fhfa/hpi_po_multid_metro.xlsx");
    const US: &[u8] = include_bytes!("../../tests/fixtures/fhfa/hpi_po_us_and_census.txt");

    fn q(text: &str) -> Period {
        text.parse().unwrap()
    }

    fn parsed() -> Vec<Series> {
        Fhfa.parse(&[
            RawDoc {
                name: METRO_FILE.into(),
                url: METRO_URL.into(),
                bytes: WORKBOOK.to_vec(),
            },
            RawDoc {
                name: US_FILE.into(),
                url: US_URL.into(),
                bytes: US.to_vec(),
            },
        ])
        .unwrap()
    }

    fn find<'a>(series: &'a [Series], id: &str) -> &'a Series {
        series
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("no series {id}"))
    }

    #[test]
    fn parses_the_published_files() {
        let series = parsed();
        assert_eq!(series.len(), 4);
        let metro = find(&series, "hpi.po.nsa.msa37980");
        assert_eq!(metro.obs.first().unwrap().p, q("1991-Q1"));
        assert_eq!(metro.value_at(q("1991-Q1")), Some(100.0));
        assert_eq!(metro.value_at(q("2026-Q3")), Some(394.86));
        assert_eq!(metro.value_at(q("2026-Q2")), Some(391.43));
        assert_eq!(metro.obs.len(), 143);
        assert_eq!(find(&series, "hpi.po.sa.msa37980").value_at(q("2026-Q3")), Some(393.02));
    }

    #[test]
    fn the_national_index_is_read_from_its_own_file() {
        let series = parsed();
        let us = find(&series, "hpi.po.nsa.us");
        assert_eq!(us.value_at(q("2026-Q3")), Some(442.19));
        assert_eq!(us.value_at(q("1991-Q2")), Some(100.52));
        assert_eq!(find(&series, "hpi.po.sa.us").value_at(q("2026-Q3")), Some(438.31));
        assert_eq!(us.obs.len(), 143);
        assert_eq!(us.geo.name, "United States");
    }

    #[test]
    fn a_missing_quarter_becomes_an_explicit_gap() {
        let mut rows = Rows::new();
        rows.insert(q("2025-Q4"), (Some(1.0), Some(1.1)));
        rows.insert(q("2026-Q2"), (Some(3.0), None));
        let series = build("us", sources::us_geo(), rows).unwrap();
        let got: Vec<_> = series[0].obs.iter().map(|o| (o.p.to_string(), o.v)).collect();
        assert_eq!(
            got,
            vec![
                ("2025-Q4".to_string(), Some(1.0)),
                ("2026-Q1".to_string(), None),
                ("2026-Q2".to_string(), Some(3.0)),
            ]
        );
        assert_eq!(series[1].obs.last().unwrap().v, None);
    }

    #[test]
    fn files_that_are_not_what_they_should_be_are_rejected() {
        assert!(parse_metro(b"<html>Request Rejected</html>").is_err());
        assert!(parse_us(b"<html>Request Rejected</html>").is_err());
        assert!(parse_us(b"division\tyear\tqtr\tindex_po_not_seasonally_adjusted\tindex_po_seasonally_adjusted\nDV_ENC\t1991\t1\t100\t100\n").is_err());
        assert!(quarter(2026.0, 5.0).is_err());
        assert!(quarter(2026.5, 1.0).is_err());
    }
}
