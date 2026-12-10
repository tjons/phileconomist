//! Federal Reserve Bank of Philadelphia, Third District historical data: the
//! workbook for the Philadelphia-Camden-Wilmington metropolitan area.
//!
//! One sheet, one row per month from January 1990, seasonally adjusted. It
//! is the keyless source for the metro area's seasonally adjusted
//! unemployment rate and resident employment, which the BLS API does not
//! carry. Its payroll total repeats the BLS figure and is kept only so the
//! two can be compared.
//!
//! The file is a legacy `.xls`. The server sends no change headers for it,
//! so a change is detected from its content.

use std::io::Cursor;

use anyhow::{Context, Result, bail};
use calamine::{Data, Reader, Xls};

use crate::catalog;
use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, Series, SourceRef, Status};
use crate::sources::{Cadence, Fetch, FetchCx, RawDoc, Source, sheet};

const DATA_URL: &str = "https://www.philadelphiafed.org/-/media/FRBP/Assets/Surveys-And-Data/historical-data/msa-data/Philadelphia_Camden_Wilmington_MSA.xls";
const HOME_URL: &str = "https://www.philadelphiafed.org/surveys-and-data/regional-economic-analysis";
const SOURCE_NAME: &str = "Federal Reserve Bank of Philadelphia, Third District historical data";

struct Column {
    header: &'static str,
    id: &'static str,
    title: &'static str,
    unit: &'static str,
    /// Comes from the household survey, which skipped a month in 2025.
    household_survey: bool,
}

const COLUMNS: [Column; 4] = [
    Column {
        header: "Unemployment_Rate",
        id: "unemp_rate.sa.msa37980",
        title: "Unemployment rate",
        unit: "percent",
        household_survey: true,
    },
    Column {
        header: "Residential_Employment",
        id: "res_emp.sa.msa37980",
        title: "Employed residents",
        unit: "persons",
        household_survey: true,
    },
    Column {
        header: "Residential_Unemployment",
        id: "res_unemp.sa.msa37980",
        title: "Unemployed residents",
        unit: "persons",
        household_survey: true,
    },
    Column {
        header: "Total_All_Industries",
        id: "nonfarm.sa.fedcopy.msa37980",
        title: "Total nonfarm jobs, as repeated in the Philadelphia Fed workbook",
        unit: "thousands of jobs",
        household_survey: false,
    },
];

pub struct FedMsa;

impl Source for FedMsa {
    fn id(&self) -> &'static str {
        "fedmsa"
    }

    fn label(&self) -> &'static str {
        "Metro area labor market history (seasonally adjusted)"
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
            name: "Philadelphia_Camden_Wilmington_MSA.xls".into(),
            url: got.url,
            bytes: got.bytes,
        }]))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let doc = docs.first().context("the workbook is missing")?;
        parse_xls(&doc.bytes)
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
    let find = |name: &str| -> Result<usize> {
        header
            .iter()
            .position(|cell| matches!(cell, Data::String(s) if s.trim().eq_ignore_ascii_case(name)))
            .with_context(|| format!("the sheet has no {name:?} column"))
    };
    let area_col = find("area")?;
    let date_col = find("date")?;
    let cols: Vec<usize> = COLUMNS.iter().map(|c| find(c.header)).collect::<Result<_>>()?;

    let mut out: Vec<Vec<Observation>> = vec![Vec::new(); COLUMNS.len()];
    let mut expected: Option<Period> = None;
    for (i, row) in rows.enumerate() {
        let line = i + 2;
        if row.iter().all(|c| matches!(c, Data::Empty)) {
            continue;
        }
        match row.get(area_col) {
            Some(Data::String(area)) if area.contains("Philadelphia") => {}
            other => bail!("row {line}: area is {other:?}, expected the Philadelphia metro area"),
        }
        let period = sheet::month_of(row.get(date_col)).with_context(|| format!("row {line}: date"))?;
        if let Some(want) = expected
            && period != want
        {
            bail!("row {line}: month is {period} but the next month in sequence is {want}");
        }
        expected = Some(period.next());

        for ((column, &col), series) in COLUMNS.iter().zip(&cols).zip(out.iter_mut()) {
            let obs = match row.get(col) {
                Some(Data::Float(v)) => Observation::new(period, *v),
                Some(Data::Int(v)) => Observation::new(period, *v as f64),
                Some(Data::Empty) | None => Observation::missing(period, gap_status(column, period)),
                Some(Data::String(s)) if s.trim().is_empty() => {
                    Observation::missing(period, gap_status(column, period))
                }
                Some(other) => bail!("row {line}, {}: {other:?} is not a number", column.header),
            };
            series.push(obs);
        }
    }
    if out[0].is_empty() {
        bail!("the sheet has a header but no data rows");
    }

    Ok(COLUMNS
        .iter()
        .zip(out)
        .map(|(column, obs)| Series {
            id: column.id.into(),
            title: column.title.into(),
            geo: Geo {
                kind: GeoKind::Msa,
                code: "37980".into(),
                name: "Philadelphia-Camden-Wilmington, PA-NJ-DE-MD".into(),
            },
            freq: Freq::Monthly,
            unit: column.unit.into(),
            adjust: Adjust::Sa,
            source: SourceRef {
                name: SOURCE_NAME.into(),
                url: HOME_URL.into(),
                code: Some(column.header.into()),
            },
            notes: Vec::new(),
            obs,
        })
        .collect())
}

/// Why a blank cell is blank: a month the survey skipped, or just not there.
fn gap_status(column: &Column, period: Period) -> Status {
    if column.household_survey && catalog::household_survey_skipped(period) {
        Status::NotCollected
    } else {
        Status::NotAvailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKBOOK: &[u8] = include_bytes!("../../tests/fixtures/fedmsa/Philadelphia_Camden_Wilmington_MSA.xls");

    fn find<'a>(series: &'a [Series], id: &str) -> &'a Series {
        series
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("no series {id}"))
    }

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    #[test]
    fn parses_the_published_workbook() {
        let series = parse_xls(WORKBOOK).unwrap();
        assert_eq!(series.len(), 4);
        let rate = find(&series, "unemp_rate.sa.msa37980");
        assert_eq!(rate.obs[0].p, m("1990-01"));
        assert_eq!(rate.obs[0].v, Some(4.6));
        // The latest month in the saved copy.
        assert_eq!(rate.data_through(), Some(m("2026-10")));
        assert_eq!(rate.value_at(m("2026-10")), Some(3.8));
        assert_eq!(rate.value_at(m("2026-09")), Some(3.9));
        // Every month from January 1990 through October 2026, none skipped.
        assert_eq!(rate.obs.len(), 442);
    }

    #[test]
    fn resident_counts_and_payroll_total_are_read_in_their_own_units() {
        let series = parse_xls(WORKBOOK).unwrap();
        assert_eq!(
            find(&series, "res_emp.sa.msa37980").value_at(m("2026-10")),
            Some(3_217_915.0)
        );
        assert_eq!(
            find(&series, "res_unemp.sa.msa37980").value_at(m("2026-10")),
            Some(127_073.0)
        );
        assert_eq!(
            find(&series, "nonfarm.sa.fedcopy.msa37980").value_at(m("2026-10")),
            Some(3145.3)
        );
        assert_eq!(
            find(&series, "nonfarm.sa.fedcopy.msa37980").value_at(m("1990-01")),
            Some(2516.2)
        );
    }

    #[test]
    fn the_month_the_household_survey_skipped_is_an_explicit_gap() {
        let series = parse_xls(WORKBOOK).unwrap();
        let rate = find(&series, "unemp_rate.sa.msa37980");
        let gap = rate.obs.iter().find(|o| o.p == m("2025-10")).unwrap();
        assert_eq!(gap.v, None);
        assert_eq!(gap.st, Status::NotCollected);
        // The months either side are present, so the gap is one month wide.
        assert!(rate.value_at(m("2025-09")).is_some());
        assert!(rate.value_at(m("2025-11")).is_some());
        // The payroll survey was collected that month.
        assert!(
            find(&series, "nonfarm.sa.fedcopy.msa37980")
                .value_at(m("2025-10"))
                .is_some()
        );
    }

    #[test]
    fn something_that_is_not_the_workbook_is_rejected() {
        assert!(parse_xls(b"<html>Access Denied</html>").is_err());
        assert!(parse_xls(b"").is_err());
    }
}
