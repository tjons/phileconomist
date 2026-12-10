//! U.S. Census Bureau, Quarterly Workforce Indicators: jobs by county, and
//! by the age, sex, education and race of the people holding them.
//!
//! The Census data API needs a key, so this reads the public-use bulk files:
//! three per state (sex by age, sex by education, race by ethnicity), each a
//! gzipped CSV of every county, industry and quarter since the 1990s. They
//! total about 900 MB compressed across the four states the metro area
//! touches. Each is read as it downloads and reduced on the fly to the rows
//! for this area's counties, all industries together; only that extract, a
//! few megabytes, is kept and parsed.
//!
//! A release is identified by a small version file per state. The bulk files
//! are downloaded only when one of those changes.

use std::collections::BTreeMap;
use std::io::Read;

use anyhow::{Context, Result, bail};
use flate2::read::MultiGzDecoder;

use crate::catalog::{self, COUNTIES};
use crate::model::{Adjust, Freq, Observation, Period, Series, SourceRef, Status};
use crate::sources::{self, Cadence, Fetch, FetchCx, RawDoc, Source};

const BASE_URL: &str = "https://lehd.ces.census.gov/data/qwi/latest_release";
const HOME_URL: &str = "https://lehd.ces.census.gov/data/";
const SOURCE_NAME: &str = "U.S. Census Bureau, Quarterly Workforce Indicators";

/// States with a county in the metro area, as the file names spell them.
const STATES: [&str; 4] = ["pa", "nj", "de", "md"];

/// The three tabulations collected, by the name each has in the file names.
const TABLES: [&str; 3] = ["sa", "se", "rh"];

/// All industries together, and state and local government plus the private
/// sector (the widest ownership the files carry; federal jobs are not in QWI).
const ALL_INDUSTRIES: &[u8] = b"00";
const ALL_OWNERS: &[u8] = b"A00";

pub const AGES: [(&str, &str); 8] = [
    ("A01", "14 to 18"),
    ("A02", "19 to 21"),
    ("A03", "22 to 24"),
    ("A04", "25 to 34"),
    ("A05", "35 to 44"),
    ("A06", "45 to 54"),
    ("A07", "55 to 64"),
    ("A08", "65 and older"),
];

pub const SEXES: [(&str, &str); 2] = [("1", "Men"), ("2", "Women")];

/// Education is tabulated only for workers 25 and older; `E5` is everyone
/// younger, for whom it is not reported.
pub const EDUCATION: [(&str, &str); 5] = [
    ("E1", "Less than high school"),
    ("E2", "High school or equivalent"),
    ("E3", "Some college or associate degree"),
    ("E4", "Bachelor's degree or higher"),
    ("E5", "Not reported (workers 24 or younger)"),
];

pub const RACES: [(&str, &str); 6] = [
    ("A1", "White"),
    ("A2", "Black or African American"),
    ("A3", "American Indian or Alaska Native"),
    ("A4", "Asian"),
    ("A5", "Native Hawaiian or Other Pacific Islander"),
    ("A7", "Two or more races"),
];

fn data_url(state: &str, table: &str) -> String {
    format!("{BASE_URL}/{state}/qwi_{state}_{table}_f_gc_ns_oslp_u.csv.gz")
}

fn version_url(state: &str) -> String {
    format!("{BASE_URL}/{state}/version_qwi.txt")
}

fn doc_name(state: &str, table: &str) -> String {
    format!("qwi_{state}_{table}.csv")
}

pub struct Qwi;

impl Source for Qwi {
    fn id(&self) -> &'static str {
        "qwi"
    }

    fn label(&self) -> &'static str {
        "Jobs by county and by worker age, sex, education and race"
    }

    fn publisher(&self) -> &'static str {
        "U.S. Census Bureau"
    }

    fn home_url(&self) -> &'static str {
        HOME_URL
    }

    fn terms(&self) -> &'static str {
        "Public information. Cite the U.S. Census Bureau, Quarterly Workforce Indicators, as the source."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Weekly
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        // The first line of each state's version file names its release.
        let mut versions = Vec::new();
        for state in STATES {
            let got = cx.fetcher.get(&version_url(state))?;
            let text = String::from_utf8_lossy(&got.bytes);
            let line = text.lines().next().unwrap_or("").trim().to_string();
            if !line.starts_with("QWI") {
                bail!("{state}: the version file does not look like one: {line:?}");
            }
            versions.push(line);
        }
        let marker = versions.join("\n");
        if cx.previous.is_some() && cx.marker == Some(marker.as_str()) {
            return Ok(Fetch::unchanged());
        }

        let mut docs = Vec::new();
        for state in STATES {
            for table in TABLES {
                let url = data_url(state, table);
                let body = cx.fetcher.open(&url)?;
                let bytes = extract(MultiGzDecoder::new(body)).with_context(|| format!("reading {url}"))?;
                docs.push(RawDoc {
                    name: doc_name(state, table),
                    url,
                    bytes,
                });
            }
        }
        Ok(Fetch::full(docs).with_marker(marker))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        // series key -> county -> quarter -> observation
        let mut data: BTreeMap<String, BTreeMap<&'static str, BTreeMap<Period, Observation>>> = BTreeMap::new();
        for doc in docs {
            let table = TABLES
                .iter()
                .find(|t| doc.name.ends_with(&format!("_{t}.csv")))
                .with_context(|| format!("{}: not a file name this source wrote", doc.name))?;
            read_extract(&doc.bytes, table, &mut data).with_context(|| doc.name.clone())?;
        }

        let mut out = Vec::new();
        for (key, title) in series_keys() {
            let by_county = data.get(&key).with_context(|| format!("no rows for {key}"))?;
            for county in &COUNTIES {
                let rows = by_county
                    .get(county.fips)
                    .with_context(|| format!("{key}: no rows for {} County", county.name))?;
                out.push(Series {
                    id: format!("qwi.{key}.c{}", county.fips),
                    title: title.clone(),
                    geo: sources::county_geo(county),
                    freq: Freq::Quarterly,
                    unit: "jobs".into(),
                    adjust: Adjust::Nsa,
                    source: SourceRef {
                        name: SOURCE_NAME.into(),
                        url: HOME_URL.into(),
                        code: Some("Emp".into()),
                    },
                    notes: Vec::new(),
                    // Rows are every quarter in order; `fill_gaps` covers any
                    // the file leaves out.
                    obs: rows.values().cloned().collect(),
                });
            }
        }
        Ok(out)
    }
}

/// Every series this source produces per county: the key used in its
/// identifier, and its title.
fn series_keys() -> Vec<(String, String)> {
    let mut keys = vec![("emp".to_string(), "Jobs at the start of the quarter".to_string())];
    for (code, label) in AGES {
        keys.push((format!("age.{code}"), format!("Jobs held by workers aged {label}")));
    }
    for (code, label) in SEXES {
        keys.push((format!("sex.{code}"), format!("Jobs held by {}", label.to_lowercase())));
    }
    for (code, label) in EDUCATION {
        keys.push((format!("edu.{code}"), format!("Jobs by workers' education: {label}")));
    }
    for (code, label) in RACES {
        keys.push((format!("race.{code}"), format!("Jobs by workers' race: {label}")));
    }
    keys
}

/// The columns kept in an extract, in order.
const KEPT: [&str; 10] = [
    "geography",
    "sex",
    "agegrp",
    "race",
    "ethnicity",
    "education",
    "year",
    "quarter",
    "Emp",
    "sEmp",
];

/// Reduce one bulk file, read as a stream, to the rows this project uses:
/// the metro area's counties, all industries, all owners, no split by firm
/// age or size. Returns a small CSV with only the columns in [`KEPT`].
pub fn extract(input: impl Read) -> Result<Vec<u8>> {
    let mut reader = csv::ReaderBuilder::new().from_reader(input);
    let headers = reader.byte_headers().context("reading the header row")?.clone();
    let col = |name: &str| -> Result<usize> {
        headers
            .iter()
            .position(|h| h == name.as_bytes())
            .with_context(|| format!("the file has no {name} column"))
    };
    let (geo_level, geography, industry, owner) = (
        col("geo_level")?,
        col("geography")?,
        col("industry")?,
        col("ownercode")?,
    );
    let (firm_age, firm_size) = (col("firmage")?, col("firmsize")?);
    let kept: Vec<usize> = KEPT.iter().map(|name| col(name)).collect::<Result<_>>()?;

    let mut out = csv::Writer::from_writer(Vec::new());
    out.write_record(KEPT)?;
    let mut record = csv::ByteRecord::new();
    let mut rows = 0u64;
    while reader.read_byte_record(&mut record).context("reading a row")? {
        rows += 1;
        if &record[geo_level] != b"C"
            || &record[industry] != ALL_INDUSTRIES
            || &record[owner] != ALL_OWNERS
            || &record[firm_age] != b"0"
            || &record[firm_size] != b"0"
        {
            continue;
        }
        let is_ours = std::str::from_utf8(&record[geography]).is_ok_and(|fips| catalog::county(fips).is_some());
        if !is_ours {
            continue;
        }
        out.write_record(kept.iter().map(|&i| &record[i]))?;
    }
    if rows == 0 {
        bail!("the file has a header but no rows");
    }
    Ok(out.into_inner()?)
}

/// Read an extract into the series it holds.
fn read_extract(
    bytes: &[u8],
    table: &str,
    data: &mut BTreeMap<String, BTreeMap<&'static str, BTreeMap<Period, Observation>>>,
) -> Result<()> {
    let mut reader = csv::ReaderBuilder::new().from_reader(bytes);
    let headers = reader.headers().context("reading the header row")?.clone();
    if headers.iter().collect::<Vec<_>>() != KEPT {
        bail!("this is not an extract written by this source");
    }
    for (i, record) in reader.records().enumerate() {
        let record = record.with_context(|| format!("line {}", i + 2))?;
        let (fips, sex, age, race, ethnicity, education) =
            (&record[0], &record[1], &record[2], &record[3], &record[4], &record[5]);
        let Some(county) = catalog::county(fips) else {
            continue;
        };
        // Which series a row belongs to, if any. Each table carries totals
        // (code ending in 0) along with its breakdowns; a row is used when
        // exactly one dimension is broken down, or none for the overall total.
        let key = match table {
            "sa" => match (sex, age) {
                ("0", "A00") => Some("emp".to_string()),
                ("0", a) if AGES.iter().any(|(c, _)| *c == a) => Some(format!("age.{a}")),
                (s, "A00") if SEXES.iter().any(|(c, _)| *c == s) => Some(format!("sex.{s}")),
                _ => None,
            },
            "se" => match (sex, education) {
                ("0", e) if EDUCATION.iter().any(|(c, _)| *c == e) => Some(format!("edu.{e}")),
                _ => None,
            },
            "rh" => match (race, ethnicity) {
                (r, "A0") if RACES.iter().any(|(c, _)| *c == r) => Some(format!("race.{r}")),
                _ => None,
            },
            other => bail!("unknown table {other:?}"),
        };
        let Some(key) = key else { continue };

        let year: i32 = record[6].parse().with_context(|| format!("line {}: year", i + 2))?;
        let quarter: u8 = record[7].parse().with_context(|| format!("line {}: quarter", i + 2))?;
        if !(1..=4).contains(&quarter) {
            bail!("line {}: quarter {quarter}", i + 2);
        }
        let period = Period::Quarter { year, quarter };
        // The flag says what to make of the value: 1 is a normal estimate, 5
        // is withheld, 9 is released but heavily distorted to protect
        // confidentiality, and negative codes mean no estimate exists.
        let flag = &record[9];
        let value = record[8].trim();
        let obs = match (flag, value.parse::<f64>()) {
            ("5", _) => Observation::missing(period, Status::Suppressed),
            (_, Ok(v)) if !flag.starts_with('-') => Observation {
                p: period,
                v: Some(v),
                st: if flag == "9" { Status::Estimated } else { Status::Final },
                footnotes: if flag == "1" {
                    Vec::new()
                } else {
                    vec![flag.to_string()]
                },
            },
            _ => Observation::missing(period, Status::NotAvailable),
        };
        data.entry(key)
            .or_default()
            .entry(county.fips)
            .or_default()
            .insert(period, obs);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SA: &[u8] = include_bytes!("../../tests/fixtures/qwi/qwi_de_sa.csv.gz");
    const SE: &[u8] = include_bytes!("../../tests/fixtures/qwi/qwi_de_se.csv.gz");
    const RH: &[u8] = include_bytes!("../../tests/fixtures/qwi/qwi_de_rh.csv.gz");

    fn q(text: &str) -> Period {
        text.parse().unwrap()
    }

    fn extracted(gz: &[u8]) -> String {
        String::from_utf8(extract(MultiGzDecoder::new(gz)).unwrap()).unwrap()
    }

    #[test]
    fn the_extract_keeps_only_this_areas_counties_and_all_industries() {
        let text = extracted(SA);
        let mut lines = text.lines();
        assert_eq!(lines.next().unwrap(), KEPT.join(","));
        let rows: Vec<&str> = lines.collect();
        // The saved file also has rows for another Delaware county, for one
        // industry, and for the state: none of those may come through.
        assert!(!rows.is_empty());
        assert!(
            rows.iter().all(|r| r.starts_with("10003,")),
            "only New Castle County is ours"
        );
        // 9 quarters (2024 Q1 to 2026 Q1), 3 sexes by 9 age groups each.
        assert_eq!(rows.len(), 9 * 27);
    }

    #[test]
    fn reads_totals_and_each_breakdown_from_its_own_table() {
        let mut data = BTreeMap::new();
        read_extract(extracted(SA).as_bytes(), "sa", &mut data).unwrap();
        read_extract(extracted(SE).as_bytes(), "se", &mut data).unwrap();
        read_extract(extracted(RH).as_bytes(), "rh", &mut data).unwrap();
        let keys: Vec<&str> = data.keys().map(String::as_str).collect();
        // 1 total, 8 ages, 2 sexes, 5 education levels, 6 races.
        assert_eq!(keys.len(), 22, "{keys:?}");
        for key in ["emp", "age.A07", "sex.2", "edu.E4", "race.A2"] {
            assert!(data.contains_key(key), "missing {key}");
        }
        let total = &data["emp"]["10003"];
        assert_eq!(total.len(), 9);
        let latest = total.get(&q("2026-Q1")).unwrap();
        assert!(
            latest.v.unwrap() > 200_000.0,
            "New Castle County has well over 200,000 jobs"
        );

        // The parts add up to the whole: men plus women, and the age groups.
        let at = q("2025-Q2");
        let whole = total[&at].v.unwrap();
        let by_sex: f64 = ["sex.1", "sex.2"]
            .iter()
            .map(|k| data[*k]["10003"][&at].v.unwrap())
            .sum();
        let by_age: f64 = AGES
            .iter()
            .map(|(c, _)| data[&format!("age.{c}")]["10003"][&at].v.unwrap())
            .sum();
        // To within the rounding and noise each published cell carries.
        assert!((by_sex - whole).abs() / whole < 0.005, "{by_sex} vs {whole}");
        assert!((by_age - whole).abs() / whole < 0.005, "{by_age} vs {whole}");
    }

    #[test]
    fn flags_decide_what_a_value_means() {
        let csv = format!(
            "{}\n10003,0,A00,A0,A0,E0,2025,1,1000,1\n10003,0,A00,A0,A0,E0,2025,2,,5\n10003,0,A00,A0,A0,E0,2025,3,900,9\n10003,0,A00,A0,A0,E0,2025,4,,-1\n99999,0,A00,A0,A0,E0,2025,4,5,1\n",
            KEPT.join(",")
        );
        let mut data = BTreeMap::new();
        read_extract(csv.as_bytes(), "sa", &mut data).unwrap();
        let rows: Vec<_> = data["emp"]["10003"].values().map(|o| (o.v, o.st)).collect();
        assert_eq!(
            rows,
            vec![
                (Some(1000.0), Status::Final),
                (None, Status::Suppressed),
                (Some(900.0), Status::Estimated),
                (None, Status::NotAvailable),
            ]
        );
        assert_eq!(data["emp"].len(), 1, "a county outside the area is ignored");
    }

    #[test]
    fn files_that_are_not_what_they_should_be_are_rejected() {
        assert!(extract(&b"<html>Request Rejected</html>"[..]).is_err());
        assert!(extract(MultiGzDecoder::new(&b"not gzip at all"[..])).is_err());
        let mut data = BTreeMap::new();
        assert!(read_extract(b"a,b\n1,2\n", "sa", &mut data).is_err());
    }

    #[test]
    fn every_county_must_be_present_for_every_series() {
        // Only Delaware's files: the other ten counties are missing.
        let docs: Vec<RawDoc> = [("sa", SA), ("se", SE), ("rh", RH)]
            .iter()
            .map(|(t, gz)| RawDoc {
                name: doc_name("de", t),
                url: data_url("de", t),
                bytes: extract(MultiGzDecoder::new(*gz)).unwrap(),
            })
            .collect();
        let err = Qwi.parse(&docs).unwrap_err();
        assert!(err.to_string().contains("no rows for Philadelphia County"), "{err}");
    }

    #[test]
    fn addresses_and_names_follow_the_published_pattern() {
        assert_eq!(
            data_url("pa", "sa"),
            "https://lehd.ces.census.gov/data/qwi/latest_release/pa/qwi_pa_sa_f_gc_ns_oslp_u.csv.gz"
        );
        assert_eq!(
            version_url("de"),
            "https://lehd.ces.census.gov/data/qwi/latest_release/de/version_qwi.txt"
        );
        assert_eq!(series_keys().len(), 22);
    }
}
