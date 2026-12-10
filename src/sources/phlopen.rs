//! City of Philadelphia open data, through the city's Carto SQL API: monthly
//! counts of building permits and of new commercial activity licences.
//!
//! The API takes a SQL query in the address and answers with CSV, with no
//! key. Each query asks the database for monthly totals, so a few kilobytes
//! come back however large the tables are.
//!
//! Two things about the permits table shape the query. Its records come from
//! two systems with different codes for new construction, and both are
//! counted. And it records the number of homes in a permit only for the
//! newer system, so permitted units have no figures before that.

use anyhow::{Context, Result, bail};

use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, Series, SourceRef, Status};
use crate::sources::{Cadence, Fetch, FetchCx, RawDoc, Source};

const API_URL: &str = "https://phl.carto.com/api/v2/sql";
const HOME_URL: &str = "https://opendataphilly.org/";
const SOURCE_NAME: &str = "City of Philadelphia, Department of Licenses and Inspections";

/// Months are the city's own (Eastern time), and the month in progress is
/// left out because it is not yet whole.
const PERMITS_SQL: &str = "SELECT to_char(date_trunc('month', permitissuedate AT TIME ZONE 'America/New_York'),'YYYY-MM') AS month, \
count(*) FILTER (WHERE (permittype='BP_NEWCNST' AND typeofwork='ENTIRE') OR (permittype IN ('Residential Building','Building') AND typeofwork='New Construction')) AS newcon_permits, \
sum(numberofunits) FILTER (WHERE permittype IN ('Residential Building','Building') AND typeofwork='New Construction') AS units_permitted, \
count(*) AS all_permits \
FROM permits WHERE permitissuedate >= '2007-01-01' AND permitissuedate < date_trunc('month', now()) GROUP BY 1 ORDER BY 1";

const LICENCES_SQL: &str = "SELECT to_char(date_trunc('month', issuedate AT TIME ZONE 'America/New_York'),'YYYY-MM') AS month, \
count(*) AS new_licences \
FROM com_act_licenses WHERE issuedate >= '2007-01-01' AND issuedate < date_trunc('month', now()) GROUP BY 1 ORDER BY 1";

const PERMITS_DOC: &str = "permits.csv";
const LICENCES_DOC: &str = "licences.csv";

/// A value column: its name in the query result, then the series id, title,
/// unit, and the dataset's own page.
type Column = (&'static str, &'static str, &'static str, &'static str, &'static str);

const COLUMNS: [Column; 4] = [
    (
        "newcon_permits",
        "phl.permits.newcon",
        "Building permits issued for new construction",
        "permits",
        "https://opendataphilly.org/datasets/licenses-and-inspections-building-and-zoning-permits/",
    ),
    (
        "units_permitted",
        "phl.permits.units",
        "Homes in new-construction permits",
        "housing units",
        "https://opendataphilly.org/datasets/licenses-and-inspections-building-and-zoning-permits/",
    ),
    (
        "all_permits",
        "phl.permits.all",
        "Building and zoning permits issued, all kinds",
        "permits",
        "https://opendataphilly.org/datasets/licenses-and-inspections-building-and-zoning-permits/",
    ),
    (
        "new_licences",
        "phl.licences.commercial",
        "New commercial activity licences",
        "licences",
        "https://opendataphilly.org/datasets/licenses-and-inspections-commercial-activity-licenses/",
    ),
];

/// The address of a query: the SQL percent-encoded into the query string.
fn query_url(sql: &str) -> String {
    let mut encoded = String::with_capacity(sql.len() * 3);
    for byte in sql.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(byte as char),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    format!("{API_URL}?format=csv&q={encoded}")
}

pub struct PhlOpen;

impl Source for PhlOpen {
    fn id(&self) -> &'static str {
        "phlopen"
    }

    fn label(&self) -> &'static str {
        "Building permits and commercial activity licences"
    }

    fn publisher(&self) -> &'static str {
        "City of Philadelphia"
    }

    fn home_url(&self) -> &'static str {
        HOME_URL
    }

    fn terms(&self) -> &'static str {
        "City of Philadelphia open data licence: provided as is, without warranty."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Daily
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let mut docs = Vec::new();
        for (name, sql) in [(PERMITS_DOC, PERMITS_SQL), (LICENCES_DOC, LICENCES_SQL)] {
            let got = cx.fetcher.get(&query_url(sql))?;
            docs.push(RawDoc {
                name: name.into(),
                url: got.url,
                bytes: got.bytes,
            });
        }
        Ok(Fetch::full(docs))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let mut out = Vec::new();
        for name in [PERMITS_DOC, LICENCES_DOC] {
            let doc = docs
                .iter()
                .find(|d| d.name == name)
                .with_context(|| format!("{name} is missing"))?;
            out.extend(parse_monthly(&doc.bytes).with_context(|| name.to_string())?);
        }
        Ok(out)
    }
}

/// One series per value column of a `month,...` CSV. A blank cell is a gap;
/// a month the query returned no row for is one too.
fn parse_monthly(bytes: &[u8]) -> Result<Vec<Series>> {
    let mut reader = csv::ReaderBuilder::new().from_reader(bytes);
    let headers = reader.headers().context("reading the header row")?.clone();
    if headers.get(0) != Some("month") {
        bail!("first column is {:?}, expected month", headers.get(0));
    }
    let wanted: Vec<(usize, &Column)> = headers
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, h)| {
            COLUMNS
                .iter()
                .find(|c| c.0 == h)
                .map(|c| (i, c))
                .with_context(|| format!("unexpected column {h:?}"))
        })
        .collect::<Result<_>>()?;

    let mut columns: Vec<Vec<Observation>> = vec![Vec::new(); wanted.len()];
    let mut previous: Option<Period> = None;
    for (n, record) in reader.records().enumerate() {
        let record = record.with_context(|| format!("line {}", n + 2))?;
        let period: Period = record[0].parse().with_context(|| format!("line {}", n + 2))?;
        if !matches!(period, Period::Month { .. }) {
            bail!("line {}: {} is not a month", n + 2, &record[0]);
        }
        if previous.is_some_and(|p| period <= p) {
            bail!("line {}: months are out of order at {period}", n + 2);
        }
        previous = Some(period);
        for ((i, _), out) in wanted.iter().zip(columns.iter_mut()) {
            let cell = record.get(*i).unwrap_or("").trim();
            out.push(if cell.is_empty() {
                Observation::missing(period, Status::NotAvailable)
            } else {
                Observation::new(
                    period,
                    cell.parse()
                        .with_context(|| format!("line {}: {cell:?} is not a number", n + 2))?,
                )
            });
        }
    }
    if columns.first().is_none_or(Vec::is_empty) {
        bail!("the query returned no rows");
    }
    Ok(wanted
        .into_iter()
        .zip(columns)
        .map(|((_, (column, id, title, unit, page)), obs)| Series {
            id: (*id).into(),
            title: (*title).into(),
            geo: Geo {
                kind: GeoKind::City,
                code: "4260000".into(),
                name: "City of Philadelphia".into(),
            },
            freq: Freq::Monthly,
            unit: (*unit).into(),
            adjust: Adjust::None,
            source: SourceRef {
                name: SOURCE_NAME.into(),
                url: (*page).into(),
                code: Some((*column).into()),
            },
            notes: Vec::new(),
            obs,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERMITS: &[u8] = include_bytes!("../../tests/fixtures/phlopen/permits.csv");
    const LICENCES: &[u8] = include_bytes!("../../tests/fixtures/phlopen/licences.csv");

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    fn parsed() -> Vec<Series> {
        PhlOpen
            .parse(&[
                RawDoc {
                    name: PERMITS_DOC.into(),
                    url: String::new(),
                    bytes: PERMITS.to_vec(),
                },
                RawDoc {
                    name: LICENCES_DOC.into(),
                    url: String::new(),
                    bytes: LICENCES.to_vec(),
                },
            ])
            .unwrap()
    }

    #[test]
    fn parses_the_query_results() {
        let series = parsed();
        let ids: Vec<&str> = series.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "phl.permits.newcon",
                "phl.permits.units",
                "phl.permits.all",
                "phl.licences.commercial"
            ]
        );
        assert_eq!(series[0].value_at(m("2007-01")), Some(51.0));
        assert_eq!(series[0].value_at(m("2026-11")), Some(109.0));
        assert_eq!(series[2].value_at(m("2026-10")), Some(4067.0));
        assert_eq!(series[3].value_at(m("2026-11")), Some(1447.0));
        assert_eq!(series[3].obs.len(), 239);
    }

    #[test]
    fn permitted_homes_are_a_gap_before_the_newer_system_recorded_them() {
        let series = parsed();
        let units = &series[1];
        let early = units.obs.iter().find(|o| o.p == m("2007-01")).unwrap();
        assert_eq!((early.v, early.st), (None, Status::NotAvailable));
        assert_eq!(units.value_at(m("2026-11")), Some(542.0));
    }

    #[test]
    fn the_query_is_encoded_into_the_address() {
        let url = query_url("SELECT count(*) FROM permits WHERE a >= '2007-01-01'");
        assert_eq!(
            url,
            "https://phl.carto.com/api/v2/sql?format=csv&q=SELECT%20count%28%2A%29%20FROM%20permits%20WHERE%20a%20%3E%3D%20%272007-01-01%27"
        );
    }

    #[test]
    fn an_error_answer_or_scrambled_rows_are_rejected() {
        assert!(parse_monthly(br#"{"error":["column \"nope\" does not exist"]}"#).is_err());
        assert!(parse_monthly(b"month,new_licences\n").is_err());
        assert!(parse_monthly(b"month,new_licences\n2026-02,5\n2026-01,4\n").is_err());
        assert!(parse_monthly(b"month,surprise\n2026-01,4\n").is_err());
    }
}
