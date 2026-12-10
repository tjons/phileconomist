//! Federal Reserve Bank of Philadelphia, state coincident indexes: one
//! monthly number per state summarizing payroll jobs, hours worked in
//! manufacturing, the unemployment rate and wages, from 1979.
//!
//! One legacy `.xls` workbook with a column per state and one for the
//! nation. The three states the metro area lies in, and the nation, are
//! kept. The server sends no change headers for it, so a change is detected
//! from its content.

use std::io::Cursor;

use anyhow::{Context, Result, bail};
use calamine::{Data, Reader, Xls};

use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Series, SourceRef, Status};
use crate::sources::{self, Cadence, Fetch, FetchCx, RawDoc, Source, sheet};

const DATA_URL: &str =
    "https://www.philadelphiafed.org/-/media/FRBP/Assets/Surveys-And-Data/coincident/coincident-revised.xls";
const HOME_URL: &str =
    "https://www.philadelphiafed.org/surveys-and-data/regional-economic-analysis/state-coincident-indexes";

/// Column header, series key, and place name.
const PLACES: [(&str, &str, &str); 4] = [
    ("PA", "pa", "Pennsylvania"),
    ("NJ", "nj", "New Jersey"),
    ("DE", "de", "Delaware"),
    ("US", "us", "United States"),
];

pub struct Coincident;

impl Source for Coincident {
    fn id(&self) -> &'static str {
        "coincident"
    }

    fn label(&self) -> &'static str {
        "State coincident indexes"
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
            name: "coincident-revised.xls".into(),
            url: got.url,
            bytes: got.bytes,
        }]))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        parse_xls(&docs.first().context("the workbook is missing")?.bytes)
    }
}

pub fn parse_xls(bytes: &[u8]) -> Result<Vec<Series>> {
    let mut workbook: Xls<_> = Xls::new(Cursor::new(bytes)).context("opening the workbook")?;
    let range = workbook
        .worksheet_range_at(0)
        .context("the workbook has no sheets")?
        .context("reading the first sheet")?;
    let mut rows = range.rows();
    let header = rows.next().context("the sheet is empty")?;
    let date_col = sheet::column(header, "Date")?;
    let cols: Vec<usize> = PLACES
        .iter()
        .map(|(name, _, _)| sheet::column(header, name))
        .collect::<Result<_>>()?;

    let mut columns: Vec<Vec<Observation>> = vec![Vec::new(); PLACES.len()];
    let mut expected = None;
    for (i, row) in rows.enumerate() {
        if row.iter().all(|c| matches!(c, Data::Empty)) {
            continue;
        }
        let period = sheet::month_of(row.get(date_col)).with_context(|| format!("row {}: date", i + 2))?;
        if let Some(want) = expected
            && period != want
        {
            bail!(
                "row {}: month is {period} but the next month in sequence is {want}",
                i + 2
            );
        }
        expected = Some(period.next());
        for ((&col, (name, _, _)), out) in cols.iter().zip(&PLACES).zip(columns.iter_mut()) {
            let v = sheet::number(row.get(col)).with_context(|| format!("row {}, {name}", i + 2))?;
            out.push(match v {
                Some(v) => Observation::new(period, v),
                None => Observation::missing(period, Status::NotAvailable),
            });
        }
    }
    if columns[0].is_empty() {
        bail!("the sheet has a header but no data rows");
    }

    Ok(PLACES
        .iter()
        .zip(columns)
        .map(|((code, key, name), obs)| Series {
            id: format!("coincident.{key}"),
            title: format!("Coincident index, {name}"),
            geo: if *key == "us" {
                sources::us_geo()
            } else {
                Geo {
                    kind: GeoKind::State,
                    code: (*code).into(),
                    name: (*name).into(),
                }
            },
            freq: Freq::Monthly,
            unit: "index".into(),
            adjust: Adjust::Sa,
            source: SourceRef {
                name: "Federal Reserve Bank of Philadelphia, State Coincident Indexes".into(),
                url: HOME_URL.into(),
                code: Some((*code).into()),
            },
            notes: Vec::new(),
            obs,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Period;

    const WORKBOOK: &[u8] = include_bytes!("../../tests/fixtures/coincident/coincident-revised.xls");

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    #[test]
    fn parses_the_published_workbook() {
        let series = parse_xls(WORKBOOK).unwrap();
        let ids: Vec<&str> = series.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["coincident.pa", "coincident.nj", "coincident.de", "coincident.us"]
        );
        let pa = &series[0];
        assert_eq!(pa.obs.first().unwrap().p, m("1979-01"));
        assert_eq!(pa.data_through(), Some(m("2026-10")));
        // January 1979 through October 2026, no month skipped.
        assert_eq!(pa.obs.len(), 574);
        assert_eq!(pa.geo.name, "Pennsylvania");
        assert_eq!(series[3].geo.name, "United States");
        // Values are indexes in the low hundreds by the 2020s.
        for s in &series {
            let latest = s.latest().unwrap().v.unwrap();
            assert!((100.0..300.0).contains(&latest), "{}: {latest}", s.id);
        }
    }

    #[test]
    fn something_that_is_not_the_workbook_is_rejected() {
        assert!(parse_xls(b"<html>Access Denied</html>").is_err());
        assert!(parse_xls(b"").is_err());
    }
}
