//! U.S. Bureau of Labor Statistics, Public Data API version 1 (no key).
//!
//! The keyless API allows 25 queries a day, 25 series a query and 10 years a
//! query. All of this project's BLS series fit in one query, so history from
//! 1990 takes four queries and a routine refresh takes one: most days only
//! the latest ten years are fetched and laid over the stored history, and
//! about once a month the whole history is fetched again to pick up
//! benchmark revisions.
//!
//! Terms of service: https://www.bls.gov/developers/termsOfService.htm

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;

use crate::catalog::TIME_ZONE;
use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, Series, SourceRef, Status};
use crate::sources::{Cadence, Fetch, FetchCx, RawDoc, Source};

const API_URL: &str = "https://api.bls.gov/publicAPI/v1/timeseries/data/";
const FIRST_YEAR: i32 = 1990;
/// The API's limit on the span of one query.
const WINDOW_YEARS: i32 = 10;
/// Fetch the whole history again once the last full fetch is this old.
const FULL_REFRESH_SECS: i64 = 27 * 24 * 3600;

#[derive(Clone, Copy)]
enum Program {
    /// Local Area Unemployment Statistics.
    Laus,
    /// Current Employment Statistics, state and metro area.
    Sae,
    /// Current Employment Statistics, national.
    Ces,
    /// Current Population Survey.
    Cps,
}

impl Program {
    fn name(self) -> &'static str {
        match self {
            Program::Laus => "U.S. Bureau of Labor Statistics, Local Area Unemployment Statistics",
            Program::Sae => "U.S. Bureau of Labor Statistics, State and Metro Area Employment",
            Program::Ces => "U.S. Bureau of Labor Statistics, Current Employment Statistics",
            Program::Cps => "U.S. Bureau of Labor Statistics, Current Population Survey",
        }
    }

    fn url(self) -> &'static str {
        match self {
            Program::Laus => "https://www.bls.gov/lau/",
            Program::Sae => "https://www.bls.gov/sae/",
            Program::Ces => "https://www.bls.gov/ces/",
            Program::Cps => "https://www.bls.gov/cps/",
        }
    }
}

struct Def {
    /// The BLS series identifier.
    code: &'static str,
    id: &'static str,
    title: &'static str,
    unit: &'static str,
    adjust: Adjust,
    national: bool,
    program: Program,
}

const fn metro(
    code: &'static str,
    id: &'static str,
    title: &'static str,
    unit: &'static str,
    adjust: Adjust,
    program: Program,
) -> Def {
    Def {
        code,
        id,
        title,
        unit,
        adjust,
        national: false,
        program,
    }
}

const THOUSANDS: &str = "thousands of jobs";

/// Every series fetched, in one query. Keep this at 25 or fewer.
const SERIES: [Def; 18] = [
    metro(
        "LAUMT423798000000003",
        "unemp_rate.nsa.msa37980",
        "Unemployment rate",
        "percent",
        Adjust::Nsa,
        Program::Laus,
    ),
    metro(
        "LAUMT423798000000004",
        "unemployed.nsa.msa37980",
        "Unemployed residents",
        "persons",
        Adjust::Nsa,
        Program::Laus,
    ),
    metro(
        "LAUMT423798000000005",
        "employed.nsa.msa37980",
        "Employed residents",
        "persons",
        Adjust::Nsa,
        Program::Laus,
    ),
    metro(
        "LAUMT423798000000006",
        "labor_force.nsa.msa37980",
        "Labor force",
        "persons",
        Adjust::Nsa,
        Program::Laus,
    ),
    metro(
        "SMS42379800000000001",
        "nonfarm.sa.msa37980",
        "Total nonfarm jobs",
        THOUSANDS,
        Adjust::Sa,
        Program::Sae,
    ),
    metro(
        "SMU42379800000000001",
        "nonfarm.nsa.msa37980",
        "Total nonfarm jobs",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379801500000001",
        "jobs.mlc.nsa.msa37980",
        "Mining, logging and construction",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379803000000001",
        "jobs.mfg.nsa.msa37980",
        "Manufacturing",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379804000000001",
        "jobs.ttu.nsa.msa37980",
        "Trade, transportation and utilities",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379805000000001",
        "jobs.info.nsa.msa37980",
        "Information",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379805500000001",
        "jobs.fin.nsa.msa37980",
        "Financial activities",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379806000000001",
        "jobs.pbs.nsa.msa37980",
        "Professional and business services",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379806500000001",
        "jobs.edh.nsa.msa37980",
        "Private education and health services",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379807000000001",
        "jobs.leis.nsa.msa37980",
        "Leisure and hospitality",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379808000000001",
        "jobs.other.nsa.msa37980",
        "Other services",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    metro(
        "SMU42379809000000001",
        "jobs.govt.nsa.msa37980",
        "Government",
        THOUSANDS,
        Adjust::Nsa,
        Program::Sae,
    ),
    Def {
        code: "LNS14000000",
        id: "unemp_rate.sa.us",
        title: "Unemployment rate",
        unit: "percent",
        adjust: Adjust::Sa,
        national: true,
        program: Program::Cps,
    },
    Def {
        code: "CES0000000001",
        id: "nonfarm.sa.us",
        title: "Total nonfarm jobs",
        unit: THOUSANDS,
        adjust: Adjust::Sa,
        national: true,
        program: Program::Ces,
    },
];

pub struct Bls;

impl Source for Bls {
    fn id(&self) -> &'static str {
        "bls"
    }

    fn label(&self) -> &'static str {
        "Unemployment, labor force and payroll jobs"
    }

    fn publisher(&self) -> &'static str {
        "U.S. Bureau of Labor Statistics"
    }

    fn home_url(&self) -> &'static str {
        "https://www.bls.gov/developers/"
    }

    /// The API's terms require this sentence to be shown as written.
    fn terms(&self) -> &'static str {
        "BLS.gov cannot vouch for the data or analyses derived from these data after the data have been retrieved from BLS.gov."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Daily
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let year = i32::from(
            cx.now
                .in_tz(TIME_ZONE)
                .with_context(|| format!("loading time zone {TIME_ZONE}"))?
                .year(),
        );
        let full_is_stale = cx
            .last_full
            .is_none_or(|t| cx.now.duration_since(t).as_secs() >= FULL_REFRESH_SECS);
        let full = cx.starting_over() || full_is_stale;
        let spans = if full {
            windows(FIRST_YEAR, year)
        } else {
            vec![(year - WINDOW_YEARS + 1, year)]
        };
        let codes: Vec<&str> = SERIES.iter().map(|d| d.code).collect();
        let mut docs = Vec::new();
        for (start, end) in spans {
            let body = json!({
                "seriesid": codes,
                "startyear": start.to_string(),
                "endyear": end.to_string(),
            });
            let got = cx.fetcher.post_json(API_URL, &body)?;
            docs.push(RawDoc {
                name: format!("bls_{start}_{end}.json"),
                url: got.url,
                bytes: got.bytes,
            });
        }
        Ok(Fetch::of(docs, full))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let mut by_code: BTreeMap<String, BTreeMap<Period, Observation>> = BTreeMap::new();
        for doc in docs {
            parse_response(&doc.bytes, &mut by_code).with_context(|| doc.name.clone())?;
        }
        SERIES
            .iter()
            .map(|def| assemble(def, by_code.remove(def.code)))
            .collect()
    }
}

/// Query spans of at most ten years covering `first..=last`.
fn windows(first: i32, last: i32) -> Vec<(i32, i32)> {
    let mut spans = Vec::new();
    let mut start = first;
    while start <= last {
        let end = (start + WINDOW_YEARS - 1).min(last);
        spans.push((start, end));
        start = end + 1;
    }
    spans
}

#[derive(Deserialize)]
struct Response {
    status: String,
    #[serde(default)]
    message: Vec<String>,
    #[serde(rename = "Results", default)]
    results: Results,
}

#[derive(Deserialize, Default)]
struct Results {
    #[serde(default)]
    series: Vec<SeriesData>,
}

#[derive(Deserialize)]
struct SeriesData {
    #[serde(rename = "seriesID")]
    id: String,
    #[serde(default)]
    data: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    year: String,
    period: String,
    value: String,
    #[serde(default)]
    footnotes: Vec<Footnote>,
}

/// Footnotes arrive as objects that are sometimes empty.
#[derive(Deserialize)]
struct Footnote {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

fn parse_response(bytes: &[u8], by_code: &mut BTreeMap<String, BTreeMap<Period, Observation>>) -> Result<()> {
    let response: Response = serde_json::from_slice(bytes).context("the response is not the expected JSON")?;
    if response.status != "REQUEST_SUCCEEDED" {
        bail!("BLS answered {}: {}", response.status, response.message.join(" "));
    }
    // A wrong identifier comes back as a message on an otherwise successful
    // response, so it has to be looked for.
    if let Some(msg) = response.message.iter().find(|m| m.contains("does not exist")) {
        bail!("BLS says: {msg}");
    }
    for series in response.results.series {
        let obs = by_code.entry(series.id.clone()).or_default();
        for row in series.data {
            // M01 to M12 are months. M13 is an annual average, which this
            // project computes for itself where it needs one.
            let Some(month) = row.period.strip_prefix('M').and_then(|m| m.parse::<u8>().ok()) else {
                continue;
            };
            if month > 12 {
                continue;
            }
            let year: i32 = row
                .year
                .parse()
                .with_context(|| format!("{}: year {:?}", series.id, row.year))?;
            let period = Period::month(year, month)?;
            obs.insert(period, observation(&series.id, period, &row)?);
        }
    }
    Ok(())
}

fn observation(code: &str, period: Period, row: &Row) -> Result<Observation> {
    let footnotes: Vec<String> = row
        .footnotes
        .iter()
        .filter_map(|f| f.code.clone())
        .filter(|c| !c.is_empty())
        .collect();
    let text = row.value.trim();
    if text.is_empty() || text == "-" {
        // BLS marks the month its surveys were not run with a footnote
        // rather than leaving the row out.
        let not_collected = row
            .footnotes
            .iter()
            .filter_map(|f| f.text.as_deref())
            .any(|t| t.contains("lapse in appropriations"));
        let st = if not_collected {
            Status::NotCollected
        } else {
            Status::NotAvailable
        };
        return Ok(Observation {
            p: period,
            v: None,
            st,
            footnotes,
        });
    }
    let v: f64 = text
        .replace(',', "")
        .parse()
        .with_context(|| format!("{code} {period}: {text:?} is not a number"))?;
    let st = if footnotes.iter().any(|c| c == "P") {
        Status::Prelim
    } else {
        Status::Final
    };
    Ok(Observation {
        p: period,
        v: Some(v),
        st,
        footnotes,
    })
}

/// Build one series from the rows gathered for it, with any month the API
/// left out entirely filled in as an explicit gap.
fn assemble(def: &Def, rows: Option<BTreeMap<Period, Observation>>) -> Result<Series> {
    let rows = rows.filter(|r| !r.is_empty());
    let Some(rows) = rows else {
        bail!("BLS returned no data for {} ({})", def.code, def.title);
    };
    let first = *rows.keys().next().expect("checked non-empty");
    let last = *rows.keys().next_back().expect("checked non-empty");
    let mut obs = Vec::with_capacity(rows.len());
    let mut p = first;
    while p <= last {
        obs.push(
            rows.get(&p)
                .cloned()
                .unwrap_or_else(|| Observation::missing(p, Status::NotAvailable)),
        );
        p = p.next();
    }
    let geo = if def.national {
        Geo {
            kind: GeoKind::Us,
            code: "US".into(),
            name: "United States".into(),
        }
    } else {
        Geo {
            kind: GeoKind::Msa,
            code: "37980".into(),
            name: "Philadelphia-Camden-Wilmington, PA-NJ-DE-MD".into(),
        }
    };
    Ok(Series {
        id: def.id.into(),
        title: def.title.into(),
        geo,
        freq: Freq::Monthly,
        unit: def.unit.into(),
        adjust: def.adjust,
        source: SourceRef {
            name: def.program.name().into(),
            url: def.program.url().into(),
            code: Some(def.code.into()),
        },
        notes: Vec::new(),
        obs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: &[u8] = include_bytes!("../../tests/fixtures/bls/window_2025_2026.json");

    fn doc(bytes: &[u8]) -> RawDoc {
        RawDoc {
            name: "bls_test.json".into(),
            url: API_URL.into(),
            bytes: bytes.to_vec(),
        }
    }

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
    fn parses_a_real_response() {
        let series = Bls.parse(&[doc(WINDOW)]).unwrap();
        assert_eq!(series.len(), SERIES.len());
        let jobs = find(&series, "nonfarm.sa.msa37980");
        assert_eq!(jobs.value_at(m("2026-10")), Some(3145.3));
        assert_eq!(jobs.obs.first().unwrap().p, m("2025-01"));
        assert_eq!(
            find(&series, "jobs.mlc.nsa.msa37980").value_at(m("2026-10")),
            Some(127.9)
        );
        assert_eq!(
            find(&series, "unemp_rate.nsa.msa37980").value_at(m("2026-10")),
            Some(3.6)
        );
        assert_eq!(
            find(&series, "employed.nsa.msa37980").value_at(m("2026-10")),
            Some(3_228_665.0)
        );
        // The national series run a month ahead of the metro ones.
        assert_eq!(find(&series, "unemp_rate.sa.us").data_through(), Some(m("2026-11")));
        assert_eq!(jobs.source.url, "https://www.bls.gov/sae/");
    }

    #[test]
    fn the_latest_month_is_flagged_preliminary() {
        let series = Bls.parse(&[doc(WINDOW)]).unwrap();
        let jobs = find(&series, "nonfarm.sa.msa37980");
        let latest = jobs.latest().unwrap();
        assert_eq!(latest.st, Status::Prelim);
        assert_eq!(latest.footnotes, vec!["P"]);
        let settled = jobs.obs.iter().find(|o| o.p == m("2025-03")).unwrap();
        assert_eq!(settled.st, Status::Final);
        assert!(settled.footnotes.is_empty());
    }

    #[test]
    fn the_month_the_surveys_were_not_run_is_an_explicit_gap() {
        let series = Bls.parse(&[doc(WINDOW)]).unwrap();
        for id in [
            "unemp_rate.nsa.msa37980",
            "labor_force.nsa.msa37980",
            "unemp_rate.sa.us",
        ] {
            let gap = find(&series, id).obs.iter().find(|o| o.p == m("2025-10")).unwrap();
            assert_eq!(gap.v, None, "{id}");
            assert_eq!(gap.st, Status::NotCollected, "{id}");
        }
        // Payroll jobs come from a different survey, which was collected.
        assert_eq!(
            find(&series, "nonfarm.sa.msa37980").value_at(m("2025-10")),
            Some(3128.9)
        );
    }

    #[test]
    fn a_refused_request_is_an_error_that_says_why() {
        let body = br#"{"status":"REQUEST_NOT_PROCESSED","responseTime":0,"message":["daily threshold for total number of requests allocated to the user has been reached."],"Results":{}}"#;
        let err = Bls.parse(&[doc(body)]).unwrap_err();
        assert!(format!("{err:#}").contains("daily threshold"), "{err:#}");
    }

    #[test]
    fn a_wrong_series_identifier_is_an_error() {
        let body = br#"{"status":"REQUEST_SUCCEEDED","responseTime":1,"message":["Series does not exist for Series LASMT423798000000003"],"Results":{"series":[{"seriesID":"LASMT423798000000003","data":[]}]}}"#;
        let err = Bls.parse(&[doc(body)]).unwrap_err();
        assert!(format!("{err:#}").contains("does not exist"), "{err:#}");
    }

    #[test]
    fn a_series_missing_from_the_response_is_an_error() {
        let body = br#"{"status":"REQUEST_SUCCEEDED","responseTime":1,"message":[],"Results":{"series":[]}}"#;
        let err = Bls.parse(&[doc(body)]).unwrap_err();
        assert!(format!("{err:#}").contains("returned no data"), "{err:#}");
        assert!(Bls.parse(&[doc(b"<html>busy</html>")]).is_err());
    }

    #[test]
    fn a_month_left_out_of_the_response_becomes_a_gap_and_annual_rows_are_ignored() {
        let mut by_code = BTreeMap::new();
        let body = br#"{"status":"REQUEST_SUCCEEDED","message":[],"Results":{"series":[{"seriesID":"X","data":[
            {"year":"2026","period":"M13","value":"9.9","footnotes":[{}]},
            {"year":"2026","period":"M03","value":"3.0","footnotes":[{}]},
            {"year":"2026","period":"M01","value":"1,000.5","footnotes":[{"code":"P","text":"Preliminary"}]}
        ]}]}}"#;
        parse_response(body, &mut by_code).unwrap();
        let series = assemble(&SERIES[0], by_code.remove("X")).unwrap();
        let got: Vec<_> = series.obs.iter().map(|o| (o.p.to_string(), o.v, o.st)).collect();
        assert_eq!(
            got,
            vec![
                ("2026-01".to_string(), Some(1000.5), Status::Prelim),
                ("2026-02".to_string(), None, Status::NotAvailable),
                ("2026-03".to_string(), Some(3.0), Status::Final),
            ]
        );
    }

    #[test]
    fn history_is_split_into_spans_the_api_accepts() {
        assert_eq!(
            windows(1990, 2026),
            vec![(1990, 1999), (2000, 2009), (2010, 2019), (2020, 2026)]
        );
        assert_eq!(windows(2020, 2029), vec![(2020, 2029)]);
        assert_eq!(windows(2026, 2026), vec![(2026, 2026)]);
        assert!(windows(1990, 2026).len() as u32 <= 4, "a full fetch must stay cheap");
    }

    #[test]
    fn every_series_fits_in_one_query_and_ids_are_unique() {
        assert!(SERIES.len() <= 25);
        let mut ids: Vec<_> = SERIES.iter().map(|d| d.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SERIES.len());
        let mut codes: Vec<_> = SERIES.iter().map(|d| d.code).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), SERIES.len());
    }
}
