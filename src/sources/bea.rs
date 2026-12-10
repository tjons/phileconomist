//! U.S. Bureau of Economic Analysis, county gross domestic product (table
//! CAGDP1), from the bulk download: one zip holding a CSV per state and one
//! for all areas.
//!
//! BEA stopped publishing GDP for metropolitan areas in February 2026, so
//! the metro figure on the page is the sum of its counties, which is also
//! all this source collects, along with the national total.

use std::io::{Cursor, Read};

use anyhow::{Context, Result, bail};

use crate::catalog::{self, COUNTIES};
use crate::model::{Adjust, Freq, Observation, Period, Series, SourceRef, Status};
use crate::sources::{self, Cadence, Fetch, FetchCx, RawDoc, Source};

const DATA_URL: &str = "https://apps.bea.gov/regional/zip/CAGDP1.zip";
const HOME_URL: &str = "https://www.bea.gov/data/gdp/gdp-county-metro-and-other-areas";
const SOURCE_NAME: &str = "U.S. Bureau of Economic Analysis, GDP by county (table CAGDP1)";
/// The national row's area code.
const US_FIPS: &str = "00000";

/// The table's lines that are collected, and what each is called here.
const LINES: [(&str, &str, &str); 2] = [
    ("1", "real", "Real gross domestic product"),
    ("3", "current", "Gross domestic product"),
];

pub struct Bea;

impl Source for Bea {
    fn id(&self) -> &'static str {
        "bea"
    }

    fn label(&self) -> &'static str {
        "Gross domestic product by county"
    }

    fn publisher(&self) -> &'static str {
        "U.S. Bureau of Economic Analysis"
    }

    fn home_url(&self) -> &'static str {
        HOME_URL
    }

    fn terms(&self) -> &'static str {
        "Public information. Cite the U.S. Bureau of Economic Analysis as the source."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Weekly
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let got = cx.fetcher.get(DATA_URL)?;
        Ok(Fetch::full(vec![RawDoc {
            name: "CAGDP1.zip".into(),
            url: got.url,
            bytes: got.bytes,
        }]))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let doc = docs.first().context("the archive is missing")?;
        parse_csv(&all_areas_csv(&doc.bytes)?)
    }
}

/// Pull the all-areas CSV out of the archive.
fn all_areas_csv(zip_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).context("opening the archive")?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).context("reading the archive")?;
        // An entry whose name cannot be read is not the one wanted.
        let name = file.name().map(|n| n.into_owned()).unwrap_or_default();
        if name.contains("ALL_AREAS") && name.ends_with(".csv") {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).context("unpacking the all-areas file")?;
            return Ok(bytes);
        }
    }
    bail!("the archive has no all-areas CSV")
}

/// A field as BEA writes it: padded, and sometimes quoted after the padding.
fn clean(field: &str) -> &str {
    field.trim().trim_matches('"').trim()
}

pub fn parse_csv(bytes: &[u8]) -> Result<Vec<Series>> {
    let mut reader = csv::ReaderBuilder::new().flexible(true).from_reader(bytes);
    let headers = reader.headers().context("reading the header row")?.clone();
    let col = |name: &str| -> Result<usize> {
        headers
            .iter()
            .position(|h| clean(h).eq_ignore_ascii_case(name))
            .with_context(|| format!("the file has no {name} column"))
    };
    let (fips_col, line_col, unit_col) = (col("GeoFIPS")?, col("LineCode")?, col("Unit")?);
    // Every column headed by a year is that year's value.
    let years: Vec<(usize, i32)> = headers
        .iter()
        .enumerate()
        .filter_map(|(i, h)| {
            let h = clean(h);
            (h.len() == 4).then(|| h.parse::<i32>().ok()).flatten().map(|y| (i, y))
        })
        .collect();
    if years.is_empty() {
        bail!("the file has no year columns");
    }
    if let Some(pair) = years.windows(2).find(|w| w[1].1 != w[0].1 + 1) {
        bail!("year columns skip from {} to {}", pair[0].1, pair[1].1);
    }

    let mut out = Vec::new();
    for (row_no, record) in reader.records().enumerate() {
        // The file ends with a few lines of notes, which are not rows.
        let Ok(record) = record else { continue };
        if record.len() < headers.len() {
            continue;
        }
        let fips = clean(&record[fips_col]);
        let Some((_, key, title)) = LINES.iter().find(|(code, _, _)| *code == clean(&record[line_col])) else {
            continue;
        };
        let (id, geo) = if fips == US_FIPS {
            (format!("gdp.{key}.us"), sources::us_geo())
        } else if let Some(county) = catalog::county(fips) {
            (format!("gdp.{key}.c{fips}"), sources::county_geo(county))
        } else {
            continue;
        };
        let mut obs = Vec::with_capacity(years.len());
        for &(i, year) in &years {
            let cell = clean(&record[i]);
            let period = Period::Year(year);
            obs.push(match cell {
                "(D)" => Observation::missing(period, Status::Suppressed),
                "(NA)" | "(NM)" | "(L)" | "" => Observation::missing(period, Status::NotAvailable),
                number => Observation::new(
                    period,
                    number
                        .parse()
                        .with_context(|| format!("row {}, {year}: {number:?} is not a number", row_no + 2))?,
                ),
            });
        }
        out.push(Series {
            id,
            title: (*title).to_string(),
            geo,
            freq: Freq::Annual,
            // Kept as published, so a change of base year shows up here.
            unit: clean(&record[unit_col]).to_lowercase(),
            adjust: Adjust::None,
            source: SourceRef {
                name: SOURCE_NAME.into(),
                url: HOME_URL.into(),
                code: Some(format!("CAGDP1 line {}", clean(&record[line_col]))),
            },
            notes: Vec::new(),
            obs,
        });
    }

    // Every county and the nation, both lines: anything less is a broken file.
    let expected = (COUNTIES.len() + 1) * LINES.len();
    if out.len() != expected {
        bail!(
            "found {} of the {expected} series expected (11 counties and the U.S., two lines each)",
            out.len()
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCHIVE: &[u8] = include_bytes!("../../tests/fixtures/bea/CAGDP1.zip");

    fn find<'a>(series: &'a [Series], id: &str) -> &'a Series {
        series
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("no series {id}"))
    }

    fn parsed() -> Vec<Series> {
        Bea.parse(&[RawDoc {
            name: "CAGDP1.zip".into(),
            url: DATA_URL.into(),
            bytes: ARCHIVE.to_vec(),
        }])
        .unwrap()
    }

    #[test]
    fn parses_the_published_archive() {
        let series = parsed();
        assert_eq!(series.len(), 24);
        let philadelphia = find(&series, "gdp.current.c42101");
        assert_eq!(philadelphia.obs.first().unwrap().p, Period::Year(2001));
        assert_eq!(philadelphia.data_through(), Some(Period::Year(2025)));
        // Thousands of dollars, as published.
        assert_eq!(philadelphia.value_at(Period::Year(2025)), Some(143_733_892.0));
        assert_eq!(philadelphia.value_at(Period::Year(2001)), Some(54_557_566.0));
        assert_eq!(philadelphia.unit, "thousands of dollars");
        assert_eq!(philadelphia.geo.name, "Philadelphia County, PA");
    }

    #[test]
    fn real_and_current_dollars_are_separate_series_with_their_own_units() {
        let series = parsed();
        let real = find(&series, "gdp.real.c42101");
        assert_eq!(real.value_at(Period::Year(2025)), Some(112_506_002.0));
        assert_eq!(real.unit, "thousands of chained 2017 dollars");
        let us = find(&series, "gdp.real.us");
        assert_eq!(us.value_at(Period::Year(2001)), Some(14_230_726_000.0));
        assert_eq!(us.geo.name, "United States");
    }

    #[test]
    fn every_county_has_both_measures() {
        let series = parsed();
        for county in &COUNTIES {
            for key in ["real", "current"] {
                let s = find(&series, &format!("gdp.{key}.c{}", county.fips));
                assert_eq!(s.obs.len(), 25, "{}", s.id);
            }
        }
    }

    #[test]
    fn withheld_and_unavailable_cells_are_gaps_with_a_reason() {
        let header =
            "GeoFIPS,GeoName,Region,TableName,LineCode,IndustryClassification,Description,Unit,2023,2024,2025\n";
        let mut text = String::from(header);
        for county in &COUNTIES {
            for line in ["1", "3"] {
                text.push_str(&format!(
                    " \"{}\",\"X\",2,CAGDP1,{line},\"...\",\"d\",\"Thousands of dollars\",(D),(NA),7\n",
                    county.fips
                ));
            }
        }
        text.push_str(" \"00000\",\"United States\", ,CAGDP1,1,\"...\",\"d\",\"u\",1,2,3\n");
        text.push_str(" \"00000\",\"United States\", ,CAGDP1,3,\"...\",\"d\",\"u\",1,2,3\n");
        text.push_str("\"Note: See the included footnote file.\"\n");
        let series = parse_csv(text.as_bytes()).unwrap();
        let got: Vec<_> = find(&series, "gdp.real.c42101")
            .obs
            .iter()
            .map(|o| (o.v, o.st))
            .collect();
        assert_eq!(
            got,
            vec![
                (None, Status::Suppressed),
                (None, Status::NotAvailable),
                (Some(7.0), Status::Final)
            ]
        );
    }

    #[test]
    fn a_file_missing_a_county_or_not_a_zip_at_all_is_rejected() {
        let text = "GeoFIPS,GeoName,Region,TableName,LineCode,IndustryClassification,Description,Unit,2025\n \"42101\",\"Philadelphia, PA\",2,CAGDP1,1,\"...\",\"d\",\"u\",5\n";
        let err = parse_csv(text.as_bytes()).unwrap_err();
        assert!(err.to_string().contains("1 of the 24"), "{err}");
        assert!(all_areas_csv(b"<html>Request Rejected</html>").is_err());
        assert!(parse_csv(b"<html>Request Rejected</html>").is_err());
    }
}
