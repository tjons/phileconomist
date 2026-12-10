//! U.S. Census Bureau, Population Estimates Program: county population and
//! the components of its change, from the "all data" file of the current
//! vintage.
//!
//! The Census data API no longer carries these estimates, and needs a key in
//! any case, so the file is the route. Its address contains the vintage, so
//! each run looks for a newer vintage before settling for the one it knows.
//!
//! One trap: this server answers a request for a file that does not exist
//! with status 200 and an HTML error page, so a download counts only if it
//! starts like the file it should be.

use anyhow::{Context, Result, bail};

use crate::catalog::{self, COUNTIES, TIME_ZONE};
use crate::model::{Adjust, Freq, Observation, Period, Series, SourceRef};
use crate::sources::{self, Cadence, Fetch, FetchCx, RawDoc, Source};

const HOME_URL: &str = "https://www.census.gov/programs-surveys/popest.html";
const SOURCE_NAME: &str = "U.S. Census Bureau, Population Estimates Program";
/// The oldest vintage worth asking for: the one this was written against.
const FIRST_VINTAGE: i32 = 2025;
/// The decade the estimates count forward from.
const BASE_YEAR: i32 = 2020;

/// Columns collected for each year, and what each is called here. A year's
/// components cover the twelve months to July 1, except the base year's,
/// which cover only April 1 to July 1.
const MEASURES: [(&str, &str, &str); 5] = [
    ("POPESTIMATE", "pop", "Resident population, July 1"),
    ("NPOPCHG", "pop.change", "Change in population"),
    ("NATURALCHG", "pop.natural", "Natural change (births minus deaths)"),
    ("INTERNATIONALMIG", "pop.intl", "Net international migration"),
    ("DOMESTICMIG", "pop.domestic", "Net domestic migration"),
];

fn url_for(vintage: i32) -> String {
    format!(
        "https://www2.census.gov/programs-surveys/popest/datasets/{BASE_YEAR}-{vintage}/counties/totals/co-est{vintage}-alldata.csv"
    )
}

/// Whether a download is the estimates file and not an error page.
fn is_estimates_file(bytes: &[u8]) -> bool {
    bytes.starts_with(b"SUMLEV,")
}

pub struct PopEst;

impl Source for PopEst {
    fn id(&self) -> &'static str {
        "popest"
    }

    fn label(&self) -> &'static str {
        "Population and components of change by county"
    }

    fn publisher(&self) -> &'static str {
        "U.S. Census Bureau"
    }

    fn home_url(&self) -> &'static str {
        HOME_URL
    }

    fn terms(&self) -> &'static str {
        "Public information. Cite the U.S. Census Bureau as the source."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Monthly
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let this_year = i32::from(
            cx.now
                .in_tz(TIME_ZONE)
                .with_context(|| format!("loading time zone {TIME_ZONE}"))?
                .year(),
        );
        // Newest first: a vintage is named for the year its estimates run to.
        for vintage in (FIRST_VINTAGE..=this_year).rev() {
            let Some(got) = cx.fetcher.get_if_exists(&url_for(vintage))? else {
                continue;
            };
            if is_estimates_file(&got.bytes) {
                return Ok(Fetch::full(vec![RawDoc {
                    name: format!("co-est{vintage}-alldata.csv"),
                    url: got.url,
                    bytes: got.bytes,
                }]));
            }
        }
        bail!("no vintage from {FIRST_VINTAGE} to {this_year} returned an estimates file")
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let doc = docs.first().context("the estimates file is missing")?;
        parse_csv(&doc.bytes)
    }
}

pub fn parse_csv(bytes: &[u8]) -> Result<Vec<Series>> {
    if !is_estimates_file(bytes) {
        bail!("this is not the estimates file (it does not start with its header)");
    }
    // Place names are Latin-1, not UTF-8, so the file is read as bytes. Only
    // the code and number columns are used, and those are plain ASCII.
    let mut reader = csv::ReaderBuilder::new().from_reader(bytes);
    let headers: Vec<String> = reader
        .byte_headers()
        .context("reading the header row")?
        .iter()
        .map(|h| String::from_utf8_lossy(h).trim().to_string())
        .collect();
    let col = |name: &str| headers.iter().position(|h| h == name);
    let (state_col, county_col) = (
        col("STATE").context("the file has no STATE column")?,
        col("COUNTY").context("the file has no COUNTY column")?,
    );
    let base_col = col(&format!("ESTIMATESBASE{BASE_YEAR}"))
        .with_context(|| format!("the file has no ESTIMATESBASE{BASE_YEAR} column"))?;

    // The years the file covers: every POPESTIMATE column, base year onward.
    let last_year = (BASE_YEAR..BASE_YEAR + 20)
        .take_while(|y| col(&format!("POPESTIMATE{y}")).is_some())
        .last()
        .context("the file has no POPESTIMATE columns")?;
    let mut columns: Vec<Vec<(i32, usize)>> = Vec::new();
    for (prefix, _, _) in MEASURES {
        let mut cols = Vec::new();
        for year in BASE_YEAR..=last_year {
            let name = format!("{prefix}{year}");
            cols.push((
                year,
                col(&name).with_context(|| format!("the file has no {name} column"))?,
            ));
        }
        columns.push(cols);
    }

    let number = |record: &csv::ByteRecord, i: usize, what: &str| -> Result<f64> {
        let text = std::str::from_utf8(&record[i]).unwrap_or("").trim();
        text.parse()
            .with_context(|| format!("{what}: {text:?} is not a number"))
    };

    let mut out = Vec::new();
    for record in reader.byte_records() {
        let record = record.context("reading a row")?;
        let fips = format!(
            "{}{}",
            String::from_utf8_lossy(&record[state_col]).trim(),
            String::from_utf8_lossy(&record[county_col]).trim()
        );
        let Some(county) = catalog::county(&fips) else {
            continue;
        };
        let source = |column: &str| SourceRef {
            name: SOURCE_NAME.into(),
            url: HOME_URL.into(),
            code: Some(column.to_string()),
        };
        let series = |id: String, title: &str, column: &str, obs: Vec<Observation>| Series {
            id,
            title: title.to_string(),
            geo: sources::county_geo(county),
            freq: Freq::Annual,
            unit: "persons".into(),
            adjust: Adjust::None,
            source: source(column),
            notes: Vec::new(),
            obs,
        };
        // The April 1 base the estimates start from: one figure, filed under
        // the base year.
        out.push(series(
            format!("pop.base.c{fips}"),
            "Resident population, April 1 estimates base",
            &format!("ESTIMATESBASE{BASE_YEAR}"),
            vec![Observation::new(
                Period::Year(BASE_YEAR),
                number(&record, base_col, &format!("{fips} base"))?,
            )],
        ));
        for ((prefix, key, title), cols) in MEASURES.iter().zip(&columns) {
            let mut obs = Vec::with_capacity(cols.len());
            for &(year, i) in cols {
                obs.push(Observation::new(
                    Period::Year(year),
                    number(&record, i, &format!("{fips} {prefix}{year}"))?,
                ));
            }
            out.push(series(format!("{key}.c{fips}"), title, prefix, obs));
        }
    }

    let expected = COUNTIES.len() * (MEASURES.len() + 1);
    if out.len() != expected {
        bail!(
            "found {} of the {expected} series expected (11 counties, six measures each)",
            out.len()
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &[u8] = include_bytes!("../../tests/fixtures/popest/co-est2025-alldata.csv");

    fn find<'a>(series: &'a [Series], id: &str) -> &'a Series {
        series
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("no series {id}"))
    }

    #[test]
    fn parses_the_published_file() {
        let series = parse_csv(FILE).unwrap();
        assert_eq!(series.len(), 66);
        let pop = find(&series, "pop.c42101");
        assert_eq!(pop.obs.first().unwrap().p, Period::Year(2020));
        assert_eq!(pop.value_at(Period::Year(2020)), Some(1_600_737.0));
        assert_eq!(pop.value_at(Period::Year(2025)), Some(1_574_281.0));
        assert_eq!(pop.obs.len(), 6);
        assert_eq!(
            find(&series, "pop.base.c42101").value_at(Period::Year(2020)),
            Some(1_603_800.0)
        );
    }

    #[test]
    fn components_carry_their_signs() {
        let series = parse_csv(FILE).unwrap();
        assert_eq!(
            find(&series, "pop.domestic.c42101").value_at(Period::Year(2022)),
            Some(-33_573.0)
        );
        assert_eq!(
            find(&series, "pop.intl.c42101").value_at(Period::Year(2023)),
            Some(18_436.0)
        );
        assert_eq!(
            find(&series, "pop.natural.c42101").value_at(Period::Year(2025)),
            Some(3_992.0)
        );
        assert_eq!(
            find(&series, "pop.change.c42101").value_at(Period::Year(2024)),
            Some(6_913.0)
        );
    }

    #[test]
    fn the_change_from_the_base_equals_the_sum_of_the_yearly_changes() {
        // The file's own arithmetic: base plus every year's change is the
        // latest estimate. If this fails, the columns are misread.
        let series = parse_csv(FILE).unwrap();
        for county in &COUNTIES {
            let base = find(&series, &format!("pop.base.c{}", county.fips)).obs[0].v.unwrap();
            let change: f64 = find(&series, &format!("pop.change.c{}", county.fips))
                .obs
                .iter()
                .filter_map(|o| o.v)
                .sum();
            let latest = find(&series, &format!("pop.c{}", county.fips))
                .latest()
                .unwrap()
                .v
                .unwrap();
            assert_eq!(base + change, latest, "{}", county.name);
        }
    }

    #[test]
    fn an_error_page_served_with_status_200_is_not_mistaken_for_the_file() {
        let page =
            b"<html><head><title>Request Rejected</title></head><body>The requested URL was rejected.</body></html>";
        assert!(!is_estimates_file(page));
        let err = parse_csv(page).unwrap_err();
        assert!(err.to_string().contains("not the estimates file"), "{err}");
        assert!(is_estimates_file(FILE));
    }

    #[test]
    fn a_file_without_all_the_counties_is_rejected() {
        let text = String::from_utf8_lossy(FILE);
        let without_salem: String = text
            .lines()
            .filter(|l| !l.contains("Salem County"))
            .map(|l| format!("{l}\n"))
            .collect();
        let err = parse_csv(without_salem.as_bytes()).unwrap_err();
        assert!(err.to_string().contains("60 of the 66"), "{err}");
    }

    #[test]
    fn the_address_follows_the_vintage() {
        assert_eq!(
            url_for(2025),
            "https://www2.census.gov/programs-surveys/popest/datasets/2020-2025/counties/totals/co-est2025-alldata.csv"
        );
        assert!(url_for(2026).contains("2020-2026/") && url_for(2026).contains("co-est2026-"));
    }
}
