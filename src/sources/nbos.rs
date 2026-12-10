//! Federal Reserve Bank of Philadelphia, Nonmanufacturing Business Outlook
//! Survey: seasonally adjusted diffusion indexes, monthly from March 2011.
//!
//! One workbook; the `Diffusion` sheet has a date column and one column per
//! index. Service-sector firms answer about their own business and,
//! separately, about business in the region.

use std::io::Cursor;

use anyhow::{Context, Result, bail};
use calamine::{Data, Reader, Xlsx};

use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Series, SourceRef, Status};
use crate::sources::{Cadence, Fetch, FetchCx, RawDoc, Source, sheet};

const DATA_URL: &str = "https://www.philadelphiafed.org/-/media/FRBP/Assets/Surveys-And-Data/NBOS/nboshistory.xlsx";
const HOME_URL: &str = "https://www.philadelphiafed.org/surveys-and-data/regional-economic-analysis/nonmanufacturing-business-outlook-survey";
const SHEET: &str = "Diffusion";

/// Columns this project names. Any other column is kept under its own code,
/// so a new index from the publisher is not silently dropped.
const TITLES: [(&str, &str); 4] = [
    ("garbndif_sa", "General business activity in the region, current"),
    ("gabndif_sa", "General business activity at the firm, current"),
    (
        "garfbndif_sa",
        "General business activity in the region, six months ahead",
    ),
    ("gafbndif_sa", "General business activity at the firm, six months ahead"),
];

pub struct Nbos;

impl Source for Nbos {
    fn id(&self) -> &'static str {
        "nbos"
    }

    fn label(&self) -> &'static str {
        "Nonmanufacturing Business Outlook Survey"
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
            name: "nboshistory.xlsx".into(),
            url: got.url,
            bytes: got.bytes,
        }]))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        parse_xlsx(&docs.first().context("the workbook is missing")?.bytes)
    }
}

pub fn parse_xlsx(bytes: &[u8]) -> Result<Vec<Series>> {
    let mut workbook: Xlsx<_> = Xlsx::new(Cursor::new(bytes)).context("opening the workbook")?;
    let range = workbook
        .worksheet_range(SHEET)
        .with_context(|| format!("the workbook has no {SHEET} sheet"))?;
    let mut rows = range.rows();
    let header = rows.next().context("the sheet is empty")?;
    let date_col = sheet::column(header, "date")?;
    let codes: Vec<(usize, String)> = header
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != date_col)
        .filter_map(|(i, cell)| match cell {
            Data::String(s) if !s.trim().is_empty() => Some((i, s.trim().to_lowercase())),
            _ => None,
        })
        .collect();
    if codes.is_empty() {
        bail!("the sheet has no index columns");
    }

    let mut columns: Vec<Vec<Observation>> = vec![Vec::new(); codes.len()];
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
        for ((col, code), out) in codes.iter().zip(columns.iter_mut()) {
            let v = sheet::number(row.get(*col)).with_context(|| format!("row {}, {code}", i + 2))?;
            out.push(match v {
                Some(v) => Observation::new(period, v),
                None => Observation::missing(period, Status::NotAvailable),
            });
        }
    }
    if columns[0].is_empty() {
        bail!("the sheet has a header but no data rows");
    }

    Ok(codes
        .into_iter()
        .zip(columns)
        .map(|((_, code), obs)| {
            let key = code.strip_suffix("_sa").unwrap_or(&code).to_string();
            let title = TITLES
                .iter()
                .find(|(c, _)| *c == code)
                .map_or_else(|| code.clone(), |(_, t)| (*t).to_string());
            Series {
                id: format!("nbos.{key}"),
                title,
                geo: Geo {
                    kind: GeoKind::District,
                    code: "3".into(),
                    name: "Third Federal Reserve District".into(),
                },
                freq: Freq::Monthly,
                unit: "diffusion index".into(),
                adjust: Adjust::Sa,
                source: SourceRef {
                    name: "Federal Reserve Bank of Philadelphia, Nonmanufacturing Business Outlook Survey".into(),
                    url: HOME_URL.into(),
                    code: Some(code),
                },
                notes: Vec::new(),
                obs,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Period;

    const WORKBOOK: &[u8] = include_bytes!("../../tests/fixtures/nbos/nboshistory.xlsx");

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    #[test]
    fn parses_the_published_workbook() {
        let series = parse_xlsx(WORKBOOK).unwrap();
        assert_eq!(series.len(), 16);
        let region = series.iter().find(|s| s.id == "nbos.garbndif").unwrap();
        assert_eq!(region.title, "General business activity in the region, current");
        assert_eq!(region.obs.first().unwrap().p, m("2011-03"));
        assert_eq!(region.value_at(m("2011-03")), Some(21.9));
        assert_eq!(region.value_at(m("2026-11")), Some(-1.5));
        let firm = series.iter().find(|s| s.id == "nbos.gabndif").unwrap();
        assert_eq!(firm.value_at(m("2026-11")), Some(14.3));
        assert_eq!(firm.value_at(m("2011-04")), Some(51.8));
        // March 2011 through November 2026, no month skipped.
        assert_eq!(firm.obs.len(), 189);
    }

    #[test]
    fn an_unnamed_column_keeps_its_code_as_its_title() {
        let series = parse_xlsx(WORKBOOK).unwrap();
        let orders = series.iter().find(|s| s.id == "nbos.nobndif").unwrap();
        assert_eq!(orders.title, "nobndif_sa");
    }

    #[test]
    fn something_that_is_not_the_workbook_is_rejected() {
        assert!(parse_xlsx(b"<html>Access Denied</html>").is_err());
    }
}
