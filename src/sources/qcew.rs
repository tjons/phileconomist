//! U.S. Bureau of Labor Statistics, Quarterly Census of Employment and
//! Wages: annual averages for a handful of industries in each of the metro
//! area's counties, private sector only.
//!
//! The keyless route is the open-data CSV files, one per industry per year,
//! each covering every area in the country. They start in 2014.
//!
//! County by county is the only dependable level: the metro-area rows are
//! missing for the newest year and withheld for some industries in others.
//! Counties have gaps of their own. Where one employer dominates an industry
//! in a county, BLS withholds that county's employment and wages (it still
//! gives the number of establishments), so a metro total built from counties
//! is a count of the counties that were published, and says so on the page.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use crate::catalog::{self, COUNTIES, TIME_ZONE};
use crate::model::{Adjust, Freq, Observation, Period, Series, SourceRef, Status};
use crate::sources::{self, Cadence, Fetch, FetchCx, RawDoc, Source};

const HOME_URL: &str = "https://www.bls.gov/cew/";
const SOURCE_NAME: &str = "U.S. Bureau of Labor Statistics, Quarterly Census of Employment and Wages";
/// The first year the open-data files cover.
pub const FIRST_YEAR: i32 = 2014;
/// Years refetched on a routine run, to pick up revisions.
const RECENT_YEARS: i32 = 2;
const FULL_REFRESH_SECS: i64 = 180 * 24 * 3600;
/// Ownership code for the private sector.
const PRIVATE: &str = "5";

pub struct Industry {
    /// NAICS code as it appears in the data.
    pub naics: &'static str,
    /// The same code as it appears in file names and series identifiers.
    pub key: &'static str,
    pub name: &'static str,
}

/// The industries collected: the region's hospitals, universities and life
/// sciences, with all of manufacturing for scale.
pub const INDUSTRIES: [Industry; 5] = [
    Industry {
        naics: "622",
        key: "622",
        name: "Hospitals",
    },
    Industry {
        naics: "6113",
        key: "6113",
        name: "Colleges and universities",
    },
    Industry {
        naics: "3254",
        key: "3254",
        name: "Pharmaceutical and medicine manufacturing",
    },
    Industry {
        naics: "5417",
        key: "5417",
        name: "Scientific research and development",
    },
    Industry {
        naics: "31-33",
        key: "31_33",
        name: "All manufacturing",
    },
];

/// What is kept for each industry in each county.
pub const MEASURES: [(&str, &str, &str); 3] = [
    ("estabs", "Establishments", "establishments"),
    ("jobs", "Employment, annual average", "jobs"),
    ("wages", "Total annual wages", "dollars"),
];

fn url_for(year: i32, industry: &Industry) -> String {
    format!(
        "https://data.bls.gov/cew/data/api/{year}/a/industry/{}.csv",
        industry.key
    )
}

fn name_for(year: i32, industry: &Industry) -> String {
    format!("qcew_{year}_{}.csv", industry.key)
}

pub struct Qcew;

impl Source for Qcew {
    fn id(&self) -> &'static str {
        "qcew"
    }

    fn label(&self) -> &'static str {
        "Jobs, establishments and wages in selected industries, by county"
    }

    fn publisher(&self) -> &'static str {
        "U.S. Bureau of Labor Statistics"
    }

    fn home_url(&self) -> &'static str {
        HOME_URL
    }

    fn terms(&self) -> &'static str {
        "Public information. Cite the U.S. Bureau of Labor Statistics as the source."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Weekly
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let this_year = i32::from(
            cx.now
                .in_tz(TIME_ZONE)
                .with_context(|| format!("loading time zone {TIME_ZONE}"))?
                .year(),
        );
        let full_is_stale = cx
            .last_full
            .is_none_or(|t| cx.now.duration_since(t).as_secs() >= FULL_REFRESH_SECS);
        let full = cx.starting_over() || full_is_stale;

        // Annual averages for a year appear in the middle of the next one,
        // so find the newest year that exists by asking for one file.
        let probe = &INDUSTRIES[0];
        let mut newest = None;
        for year in (this_year - 2..=this_year).rev() {
            if let Some(got) = cx.fetcher.get_if_exists(&url_for(year, probe))? {
                newest = Some((year, got));
                break;
            }
        }
        let (latest, probed) = newest.context("no annual file exists for any of the last three years")?;
        let first = if full { FIRST_YEAR } else { latest - RECENT_YEARS + 1 };

        let mut docs = vec![RawDoc {
            name: name_for(latest, probe),
            url: probed.url,
            bytes: probed.bytes,
        }];
        for year in first..=latest {
            for industry in &INDUSTRIES {
                if year == latest && industry.key == probe.key {
                    continue;
                }
                let got = cx.fetcher.get(&url_for(year, industry))?;
                docs.push(RawDoc {
                    name: name_for(year, industry),
                    url: got.url,
                    bytes: got.bytes,
                });
            }
        }
        Ok(Fetch::of(docs, full))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        // industry key -> year -> county -> row
        let mut data: BTreeMap<&'static str, BTreeMap<i32, BTreeMap<String, Row>>> = BTreeMap::new();
        for doc in docs {
            let (year, industry) =
                identify(&doc.name).with_context(|| format!("{}: not a file name this source wrote", doc.name))?;
            let rows = parse_file(&doc.bytes, industry, year).with_context(|| doc.name.clone())?;
            data.entry(industry.key).or_default().insert(year, rows);
        }

        let mut out = Vec::new();
        for industry in &INDUSTRIES {
            let years = data
                .get(industry.key)
                .with_context(|| format!("no files for {}", industry.name))?;
            let (first, last) = (*years.keys().next().unwrap(), *years.keys().next_back().unwrap());
            if years.len() != usize::try_from(last - first + 1).unwrap_or(0) {
                bail!("{}: a year between {first} and {last} is missing", industry.name);
            }
            for county in &COUNTIES {
                for (m, (key, title, unit)) in MEASURES.iter().enumerate() {
                    let obs = years
                        .iter()
                        .map(|(&year, rows)| {
                            let period = Period::Year(year);
                            match rows.get(county.fips) {
                                // No row at all: the county has no private
                                // establishments in the industry.
                                None => Observation::new(period, 0.0),
                                Some(row) if m == 0 => Observation::new(period, row.estabs),
                                Some(row) if row.withheld => Observation::missing(period, Status::Suppressed),
                                Some(row) => Observation::new(period, if m == 1 { row.jobs } else { row.wages }),
                            }
                        })
                        .collect();
                    out.push(Series {
                        id: format!("qcew.{}.{key}.c{}", industry.key, county.fips),
                        title: format!("{title}: {}, private sector", industry.name),
                        geo: sources::county_geo(county),
                        freq: Freq::Annual,
                        unit: (*unit).into(),
                        adjust: Adjust::None,
                        source: SourceRef {
                            name: SOURCE_NAME.into(),
                            url: HOME_URL.into(),
                            code: Some(format!("NAICS {}, ownership {PRIVATE}", industry.naics)),
                        },
                        notes: Vec::new(),
                        obs,
                    });
                }
            }
        }
        Ok(out)
    }
}

/// The year and industry in a name such as `qcew_2025_31_33.csv`.
fn identify(name: &str) -> Option<(i32, &'static Industry)> {
    let rest = name.strip_prefix("qcew_")?.strip_suffix(".csv")?;
    let (year, key) = rest.split_once('_')?;
    Some((year.parse().ok()?, INDUSTRIES.iter().find(|i| i.key == key)?))
}

#[derive(Debug)]
struct Row {
    estabs: f64,
    jobs: f64,
    wages: f64,
    /// BLS withheld employment and wages to protect an employer's identity.
    withheld: bool,
}

/// The private-sector rows for the metro area's counties from one file.
fn parse_file(bytes: &[u8], industry: &Industry, year: i32) -> Result<BTreeMap<String, Row>> {
    let mut reader = csv::ReaderBuilder::new().from_reader(bytes);
    let headers = reader.headers().context("reading the header row")?.clone();
    let col = |name: &str| -> Result<usize> {
        headers
            .iter()
            .position(|h| h.trim() == name)
            .with_context(|| format!("the file has no {name} column"))
    };
    let (area, own, ind, yr) = (col("area_fips")?, col("own_code")?, col("industry_code")?, col("year")?);
    let (disc, estabs, jobs, wages) = (
        col("disclosure_code")?,
        col("annual_avg_estabs")?,
        col("annual_avg_emplvl")?,
        col("total_annual_wages")?,
    );

    let mut out = BTreeMap::new();
    let mut seen_any = false;
    for (i, record) in reader.records().enumerate() {
        let record = record.with_context(|| format!("line {}", i + 2))?;
        seen_any = true;
        if record[ind].trim() != industry.naics {
            bail!(
                "line {}: industry is {:?}, expected {:?}",
                i + 2,
                &record[ind],
                industry.naics
            );
        }
        if record[yr].trim() != year.to_string() {
            bail!("line {}: year is {:?}, expected {year}", i + 2, &record[yr]);
        }
        let fips = record[area].trim();
        if record[own].trim() != PRIVATE || catalog::county(fips).is_none() {
            continue;
        }
        let number = |c: usize, what: &str| -> Result<f64> {
            record[c]
                .trim()
                .parse()
                .with_context(|| format!("line {}, {what}: {:?} is not a number", i + 2, &record[c]))
        };
        out.insert(
            fips.to_string(),
            Row {
                estabs: number(estabs, "establishments")?,
                jobs: number(jobs, "employment")?,
                wages: number(wages, "wages")?,
                withheld: record[disc].trim() == "N",
            },
        );
    }
    if !seen_any {
        bail!("the file has a header but no rows");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHARMA_2024: &[u8] = include_bytes!("../../tests/fixtures/qcew/2024_3254.csv");
    const PHARMA_2025: &[u8] = include_bytes!("../../tests/fixtures/qcew/2025_3254.csv");
    const HOSPITALS_2025: &[u8] = include_bytes!("../../tests/fixtures/qcew/2025_622.csv");
    const MANUFACTURING_2025: &[u8] = include_bytes!("../../tests/fixtures/qcew/2025_31_33.csv");

    fn industry(key: &str) -> &'static Industry {
        INDUSTRIES.iter().find(|i| i.key == key).unwrap()
    }

    #[test]
    fn reads_the_private_rows_for_the_metro_counties() {
        let rows = parse_file(PHARMA_2025, industry("3254"), 2025).unwrap();
        // All eleven counties have at least one establishment.
        assert_eq!(rows.len(), 11);
        let montgomery = &rows["42091"];
        assert!(!montgomery.withheld);
        assert_eq!((montgomery.estabs, montgomery.jobs), (26.0, 11_878.0));
        // Average pay is total wages over jobs. The file's own figure, $203,736,
        // is a rounded weekly wage times 52, so the two differ by a few dollars.
        assert!((montgomery.wages / montgomery.jobs - 203_736.0).abs() < 60.0);
    }

    #[test]
    fn withheld_employment_is_flagged_while_establishments_are_kept() {
        let rows = parse_file(PHARMA_2025, industry("3254"), 2025).unwrap();
        let camden = &rows["34007"];
        assert!(camden.withheld);
        assert_eq!(camden.estabs, 5.0);
        // The same county was published the year before: what is withheld
        // changes from year to year.
        let earlier = parse_file(PHARMA_2024, industry("3254"), 2024).unwrap();
        assert!(!earlier["34007"].withheld);
        assert_eq!(earlier["34007"].jobs, 755.0);
    }

    #[test]
    fn other_ownerships_are_left_out() {
        // The hospitals file has federal, state and local rows as well; only
        // the private one is taken for each county.
        let rows = parse_file(HOSPITALS_2025, industry("622"), 2025).unwrap();
        assert_eq!(rows["42101"].jobs, 64_166.0);
        assert_eq!(rows["10003"].jobs, 19_665.0);
    }

    #[test]
    fn the_hyphenated_manufacturing_code_is_matched() {
        let rows = parse_file(MANUFACTURING_2025, industry("31_33"), 2025).unwrap();
        assert_eq!(rows["42091"].jobs, 45_491.0);
        assert!(
            rows["10003"].withheld,
            "New Castle's manufacturing employment is withheld"
        );
        assert_eq!(rows["10003"].estabs, 508.0);
    }

    #[test]
    fn a_file_for_the_wrong_industry_or_year_is_rejected() {
        let err = parse_file(PHARMA_2025, industry("622"), 2025).unwrap_err();
        assert!(err.to_string().contains("industry is"), "{err}");
        let err = parse_file(PHARMA_2025, industry("3254"), 2024).unwrap_err();
        assert!(err.to_string().contains("year is"), "{err}");
        assert!(parse_file(b"<html>Not Found</html>", industry("3254"), 2025).is_err());
    }

    #[test]
    fn file_names_identify_year_and_industry() {
        let (year, ind) = identify("qcew_2025_31_33.csv").unwrap();
        assert_eq!((year, ind.naics), (2025, "31-33"));
        assert_eq!(identify(&name_for(2014, industry("6113"))).unwrap().1.key, "6113");
        assert!(identify("qcew_2025_9999.csv").is_none());
        assert!(identify("bls_2020_2026.json").is_none());
        assert_eq!(
            url_for(2025, industry("31_33")),
            "https://data.bls.gov/cew/data/api/2025/a/industry/31_33.csv"
        );
    }

    /// Every industry for the given years, using the pharma files' layout
    /// with the industry code swapped in.
    fn docs_for(years: &[(i32, &[u8], &str)]) -> Vec<RawDoc> {
        let mut docs = Vec::new();
        for &(year, bytes, from_year) in years {
            for ind in &INDUSTRIES {
                let text = String::from_utf8_lossy(bytes)
                    .replace("\"3254\"", &format!("\"{}\"", ind.naics))
                    .replace(&format!("\"{from_year}\""), &format!("\"{year}\""));
                docs.push(RawDoc {
                    name: name_for(year, ind),
                    url: url_for(year, ind),
                    bytes: text.into_bytes(),
                });
            }
        }
        docs
    }

    #[test]
    fn counties_become_series_with_suppression_kept_as_a_status() {
        let series = Qcew
            .parse(&docs_for(&[(2024, PHARMA_2024, "2024"), (2025, PHARMA_2025, "2025")]))
            .unwrap();
        assert_eq!(series.len(), INDUSTRIES.len() * COUNTIES.len() * MEASURES.len());
        let find = |id: &str| series.iter().find(|s| s.id == id).unwrap_or_else(|| panic!("no {id}"));

        let camden_jobs = find("qcew.3254.jobs.c34007");
        let got: Vec<_> = camden_jobs.obs.iter().map(|o| (o.p.to_string(), o.v, o.st)).collect();
        assert_eq!(
            got,
            vec![
                ("2024".to_string(), Some(755.0), Status::Final),
                ("2025".to_string(), None, Status::Suppressed),
            ]
        );
        // Establishments are published either way.
        assert_eq!(find("qcew.3254.estabs.c34007").value_at(Period::Year(2025)), Some(5.0));
        assert_eq!(
            find("qcew.3254.jobs.c42091").value_at(Period::Year(2025)),
            Some(11_878.0)
        );
    }

    #[test]
    fn a_missing_year_is_an_error() {
        let err = Qcew
            .parse(&docs_for(&[(2023, PHARMA_2024, "2024"), (2025, PHARMA_2025, "2025")]))
            .unwrap_err();
        assert!(
            err.to_string().contains("a year between 2023 and 2025 is missing"),
            "{err}"
        );
    }
}
