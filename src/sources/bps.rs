//! U.S. Census Bureau, Building Permits Survey: housing units authorized by
//! permit, by county, from the annual county files (one per year, 1990 on).
//!
//! History is many small files, so it is fetched once; after that only the
//! most recent years are fetched and laid over what is stored.
//!
//! Like the population files, these sit on a server that answers a request
//! for a missing file with status 200 and an HTML error page, so a download
//! counts only if it starts like a permits file.

use anyhow::{Context, Result, bail};

use crate::catalog::{self, COUNTIES, TIME_ZONE};
use crate::model::{Adjust, Freq, Observation, Period, Series, SourceRef};
use crate::sources::{self, Cadence, Fetch, FetchCx, RawDoc, Source};

const HOME_URL: &str = "https://www.census.gov/construction/bps/";
const SOURCE_NAME: &str = "U.S. Census Bureau, Building Permits Survey";
const FIRST_YEAR: i32 = 1990;
/// Years refetched on a routine run, to pick up revisions.
const RECENT_YEARS: i32 = 2;
/// Refetch the whole history once the last full fetch is this old.
const FULL_REFRESH_SECS: i64 = 180 * 24 * 3600;

fn url_for(year: i32) -> String {
    format!("https://www2.census.gov/econ/bps/County/co{year}a.txt")
}

fn name_for(year: i32) -> String {
    format!("co{year}a.txt")
}

/// Whether a download is a permits file and not an error page.
fn is_permits_file(bytes: &[u8]) -> bool {
    bytes.trim_ascii_start().starts_with(b"Survey")
}

pub struct Bps;

impl Source for Bps {
    fn id(&self) -> &'static str {
        "bps"
    }

    fn label(&self) -> &'static str {
        "Housing units authorized by building permits, by county"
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
        let full_is_stale = cx
            .last_full
            .is_none_or(|t| cx.now.duration_since(t).as_secs() >= FULL_REFRESH_SECS);
        let full = cx.starting_over() || full_is_stale;
        let first = if full { FIRST_YEAR } else { this_year - RECENT_YEARS };

        let mut docs = Vec::new();
        for year in first..=this_year {
            let got = cx.fetcher.get_if_exists(&url_for(year))?;
            match got.filter(|g| is_permits_file(&g.bytes)) {
                Some(got) => docs.push(RawDoc {
                    name: name_for(year),
                    url: got.url,
                    bytes: got.bytes,
                }),
                // The newest year or two may not be published yet. A hole
                // anywhere earlier means something is wrong.
                None if year >= this_year - 1 => break,
                None => bail!("the permits file for {year} is missing"),
            }
        }
        if docs.is_empty() {
            bail!("no permits file from {first} to {this_year} could be fetched");
        }
        Ok(Fetch::of(docs, full))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let mut years: Vec<(i32, Vec<CountyYear>)> = Vec::new();
        for doc in docs {
            let year = year_of(&doc.name).with_context(|| format!("{}: no year in the file name", doc.name))?;
            years.push((year, parse_file(&doc.bytes).with_context(|| doc.name.clone())?));
        }
        years.sort_by_key(|(y, _)| *y);
        if let Some(pair) = years.windows(2).find(|w| w[1].0 != w[0].0 + 1) {
            bail!("permits files skip from {} to {}", pair[0].0, pair[1].0);
        }
        if years.is_empty() {
            bail!("no permits files");
        }

        let mut out = Vec::new();
        for county in &COUNTIES {
            let mut single = Vec::new();
            let mut multi = Vec::new();
            for (year, rows) in &years {
                let row = rows
                    .iter()
                    .find(|r| r.fips == county.fips)
                    .with_context(|| format!("{}: no row for {} County in {year}", name_for(*year), county.name))?;
                single.push(Observation::new(Period::Year(*year), row.single));
                multi.push(Observation::new(Period::Year(*year), row.multi));
            }
            for (key, title, obs) in [
                ("single", "Housing units authorized, single-family", single),
                (
                    "multi",
                    "Housing units authorized, in buildings of two or more units",
                    multi,
                ),
            ] {
                out.push(Series {
                    id: format!("permits.{key}.c{}", county.fips),
                    title: title.into(),
                    geo: sources::county_geo(county),
                    freq: Freq::Annual,
                    unit: "housing units".into(),
                    adjust: Adjust::None,
                    source: SourceRef {
                        name: SOURCE_NAME.into(),
                        url: HOME_URL.into(),
                        code: None,
                    },
                    notes: Vec::new(),
                    obs,
                });
            }
        }
        Ok(out)
    }
}

/// The year in a file name such as `co2025a.txt`.
fn year_of(name: &str) -> Option<i32> {
    name.strip_prefix("co")?.strip_suffix("a.txt")?.parse().ok()
}

#[derive(Debug)]
struct CountyYear {
    fips: String,
    single: f64,
    multi: f64,
}

/// One year's rows for the metro area's counties.
///
/// A row is: survey date, state, county, region, division, county name, then
/// buildings, units and value for each of four structure sizes (one unit,
/// two, three or four, five or more), then the same again counting only
/// permit offices that reported. The first set, which includes the Bureau's
/// estimates for offices that did not report, is the one used. Fields are
/// padded with spaces in the older files.
fn parse_file(bytes: &[u8]) -> Result<Vec<CountyYear>> {
    if !is_permits_file(bytes) {
        bail!("this is not a permits file (it does not start with its header)");
    }
    const UNITS: [usize; 4] = [7, 10, 13, 16];
    let text = String::from_utf8_lossy(bytes);
    let mut rows = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        // Header and blank lines have no numeric state code.
        if fields.len() <= UNITS[3] || fields[1].is_empty() || !fields[1].bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let fips = format!("{:0>2}{:0>3}", fields[1], fields[2]);
        if catalog::county(&fips).is_none() {
            continue;
        }
        let mut units = [0.0; 4];
        for (slot, &col) in units.iter_mut().zip(&UNITS) {
            *slot = fields[col]
                .parse()
                .with_context(|| format!("line {}, field {}: {:?} is not a number", i + 1, col + 1, fields[col]))?;
        }
        rows.push(CountyYear {
            fips,
            single: units[0],
            multi: units[1] + units[2] + units[3],
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(year: i32, bytes: &[u8]) -> RawDoc {
        RawDoc {
            name: name_for(year),
            url: url_for(year),
            bytes: bytes.to_vec(),
        }
    }

    const Y1990: &[u8] = include_bytes!("../../tests/fixtures/bps/co1990a.txt");
    const Y1999: &[u8] = include_bytes!("../../tests/fixtures/bps/co1999a.txt");
    const Y2025: &[u8] = include_bytes!("../../tests/fixtures/bps/co2025a.txt");

    fn row<'a>(rows: &'a [CountyYear], fips: &str) -> &'a CountyYear {
        rows.iter()
            .find(|r| r.fips == fips)
            .unwrap_or_else(|| panic!("no row {fips}"))
    }

    #[test]
    fn parses_the_current_layout() {
        let rows = parse_file(Y2025).unwrap();
        assert_eq!(rows.len(), 11);
        let philadelphia = row(&rows, "42101");
        assert_eq!(philadelphia.single, 656.0);
        // 148 in two-unit buildings, 383 in three- and four-unit, 2,179 in larger ones.
        assert_eq!(philadelphia.multi, 2710.0);
    }

    #[test]
    fn parses_the_space_padded_layout_of_the_oldest_files() {
        let rows = parse_file(Y1990).unwrap();
        assert_eq!(rows.len(), 11);
        let philadelphia = row(&rows, "42101");
        assert_eq!(philadelphia.single, 179.0);
        assert_eq!(philadelphia.multi, 36.0 + 0.0 + 532.0);
        let philadelphia = parse_file(Y1999).unwrap();
        assert_eq!(row(&philadelphia, "42101").single, 97.0);
        assert_eq!(row(&philadelphia, "42101").multi, 16.0 + 59.0 + 195.0);
    }

    #[test]
    fn consecutive_years_become_series_for_every_county() {
        let y2000 = String::from_utf8_lossy(Y1999).replace("1999,", "2000,");
        let series = Bps.parse(&[doc(2000, y2000.as_bytes()), doc(1999, Y1999)]).unwrap();
        assert_eq!(series.len(), 22);
        let single = series.iter().find(|s| s.id == "permits.single.c42101").unwrap();
        let got: Vec<_> = single.obs.iter().map(|o| (o.p.to_string(), o.v)).collect();
        assert_eq!(
            got,
            vec![("1999".to_string(), Some(97.0)), ("2000".to_string(), Some(97.0))]
        );
    }

    #[test]
    fn a_missing_year_or_a_missing_county_is_an_error() {
        let err = Bps.parse(&[doc(1990, Y1990), doc(1999, Y1999)]).unwrap_err();
        assert!(err.to_string().contains("skip from 1990 to 1999"), "{err}");

        let without_salem: String = String::from_utf8_lossy(Y2025)
            .lines()
            .filter(|l| !l.contains("Salem County"))
            .map(|l| format!("{l}\n"))
            .collect();
        let err = Bps.parse(&[doc(2025, without_salem.as_bytes())]).unwrap_err();
        assert!(
            format!("{err:#}").contains("no row for Salem County in 2025"),
            "{err:#}"
        );
    }

    #[test]
    fn an_error_page_served_with_status_200_is_not_mistaken_for_a_file() {
        let page =
            b"<html><head><title>Request Rejected</title></head><body>The requested URL was rejected.</body></html>";
        assert!(!is_permits_file(page));
        assert!(parse_file(page).is_err());
        assert!(is_permits_file(Y1990) && is_permits_file(Y2025));
    }

    #[test]
    fn file_names_carry_the_year() {
        assert_eq!(year_of("co2025a.txt"), Some(2025));
        assert_eq!(year_of("co1990a.txt"), Some(1990));
        assert_eq!(year_of("cbsa2610c.txt"), None);
        assert_eq!(year_of(&name_for(2011)), Some(2011));
    }
}
