//! SEPTA ridership: average daily riders by mode, monthly from 2019, from
//! the open-data feature service the authority publishes.
//!
//! One request returns every row as JSON. The service caps a response at
//! 1,000 rows and says when it has cut one short; if that ever happens this
//! fails loudly rather than chart a truncated history.
//!
//! How riders are counted is not the same throughout: each row names its
//! method (automatic passenger counters, fare revenue, or an estimate from
//! revenue), and the method changes within some modes. The method is kept
//! with each figure and every change of method is recorded as a note.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::model::{Adjust, Freq, Geo, GeoKind, Note, Observation, Period, Series, SourceRef};
use crate::sources::{Cadence, Fetch, FetchCx, RawDoc, Source};

const DATA_URL: &str = "https://services2.arcgis.com/9U43PSoL47wawX5S/arcgis/rest/services/Average_Daily_Ridership_By_Mode/FeatureServer/0/query?where=1%3D1&outFields=Calendar_Year,Calendar_Month,Mode,Average_Daily_Ridership,Source&orderByFields=Calendar_Year,Calendar_Month,Mode&f=json";
const HOME_URL: &str = "https://opendataphilly.org/datasets/septa-ridership-statistics/";

/// The service's name for a mode, the key used here, and the name readers see.
pub const MODES: [(&str, &str, &str); 6] = [
    ("Bus", "bus", "Bus"),
    ("Heavy Rail", "heavy_rail", "Subway and elevated"),
    ("Regional Rail", "regional_rail", "Regional Rail"),
    ("Trolley", "trolley", "Trolley"),
    ("Trackless Trolley", "trackless_trolley", "Trackless trolley"),
    ("CCT", "cct", "Paratransit (CCT)"),
];

/// How a figure was counted, in plain words.
fn method(code: &str) -> &str {
    match code {
        "APC" => "automatic passenger counters",
        "Revenue" => "fare revenue",
        "Revenue_Estimate" => "an estimate from fare revenue",
        other => other,
    }
}

pub struct Septa;

impl Source for Septa {
    fn id(&self) -> &'static str {
        "septa"
    }

    fn label(&self) -> &'static str {
        "Transit ridership by mode"
    }

    fn publisher(&self) -> &'static str {
        "Southeastern Pennsylvania Transportation Authority"
    }

    fn home_url(&self) -> &'static str {
        HOME_URL
    }

    fn terms(&self) -> &'static str {
        "Published as open data. Cite SEPTA as the source."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Daily
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let got = cx.fetcher.get(DATA_URL)?;
        Ok(Fetch::full(vec![RawDoc {
            name: "ridership_by_mode.json".into(),
            url: got.url,
            bytes: got.bytes,
        }]))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        parse_json(&docs.first().context("the response is missing")?.bytes)
    }
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    features: Vec<Feature>,
    #[serde(default, rename = "exceededTransferLimit")]
    exceeded: Option<bool>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Feature {
    attributes: Attributes,
}

#[derive(Deserialize)]
struct Attributes {
    /// The year arrives as text, the month as a number.
    #[serde(rename = "Calendar_Year")]
    year: String,
    #[serde(rename = "Calendar_Month")]
    month: u8,
    #[serde(rename = "Mode")]
    mode: String,
    #[serde(rename = "Average_Daily_Ridership")]
    riders: Option<f64>,
    #[serde(rename = "Source")]
    source: Option<String>,
}

pub fn parse_json(bytes: &[u8]) -> Result<Vec<Series>> {
    let response: Response = serde_json::from_slice(bytes).context("the response is not the expected JSON")?;
    if let Some(error) = response.error {
        bail!("the service answered with an error: {error}");
    }
    if response.exceeded == Some(true) {
        bail!("the service cut the response short at its row limit; the request needs paging");
    }
    if response.features.is_empty() {
        bail!("the response has no rows");
    }

    let mut by_mode: BTreeMap<&'static str, BTreeMap<Period, Observation>> = BTreeMap::new();
    for feature in response.features {
        let a = feature.attributes;
        // A mode this project does not know is skipped, not guessed at.
        let Some((_, key, _)) = MODES.iter().find(|(name, _, _)| *name == a.mode) else {
            continue;
        };
        let year: i32 = a.year.trim().parse().with_context(|| format!("year {:?}", a.year))?;
        let period = Period::month(year, a.month)?;
        let Some(riders) = a.riders else { continue };
        by_mode.entry(key).or_default().insert(
            period,
            Observation {
                p: period,
                v: Some(riders),
                st: Default::default(),
                footnotes: a.source.into_iter().collect(),
            },
        );
    }

    let mut out = Vec::new();
    for (_, key, name) in MODES {
        let Some(rows) = by_mode.remove(key) else {
            bail!("the response has no rows for {name}");
        };
        let obs: Vec<Observation> = rows.into_values().collect();
        // A note wherever the counting method changes, so a step in the
        // line can be told from a step in ridership.
        let notes = obs
            .windows(2)
            .filter(|w| w[0].footnotes != w[1].footnotes)
            .map(|w| Note {
                period: Some(w[1].p),
                text: format!(
                    "From {}, {} is counted from {} rather than {}.",
                    w[1].p.label(),
                    name.to_lowercase(),
                    method(w[1].footnotes.first().map_or("an unstated method", String::as_str)),
                    method(w[0].footnotes.first().map_or("an unstated method", String::as_str)),
                ),
            })
            .collect();
        out.push(Series {
            id: format!("septa.{key}"),
            title: format!("Average daily ridership, {name}"),
            geo: Geo {
                kind: GeoKind::Facility,
                code: "SEPTA".into(),
                name: "SEPTA service area".into(),
            },
            freq: Freq::Monthly,
            unit: "riders per day".into(),
            adjust: Adjust::None,
            source: SourceRef {
                name: "SEPTA, ridership statistics".into(),
                url: HOME_URL.into(),
                code: None,
            },
            notes,
            obs,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESPONSE: &[u8] = include_bytes!("../../tests/fixtures/septa/ridership.json");

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    #[test]
    fn parses_a_real_response() {
        // The saved response holds the first and last thirty rows.
        let series = parse_json(RESPONSE).unwrap();
        assert_eq!(series.len(), 6);
        let bus = series.iter().find(|s| s.id == "septa.bus").unwrap();
        assert_eq!(bus.value_at(m("2019-01")), Some(459_160.0));
        assert_eq!(bus.title, "Average daily ridership, Bus");
        let trolley = series.iter().find(|s| s.id == "septa.trolley").unwrap();
        assert_eq!(trolley.value_at(m("2026-10")), Some(63_113.0));
        assert_eq!(trolley.obs.last().unwrap().footnotes, vec!["APC"]);
    }

    fn row(year: &str, month: u8, mode: &str, riders: f64, source: &str) -> String {
        format!(
            r#"{{"attributes":{{"Calendar_Year":"{year}","Calendar_Month":{month},"Mode":"{mode}","Average_Daily_Ridership":{riders},"Source":"{source}"}}}}"#
        )
    }

    fn response(rows: &[String], extra: &str) -> Vec<u8> {
        format!(r#"{{"features":[{}]{extra}}}"#, rows.join(",")).into_bytes()
    }

    fn all_modes(year: &str, month: u8, source: &str) -> Vec<String> {
        MODES
            .iter()
            .map(|(name, _, _)| row(year, month, name, 100.0, source))
            .collect()
    }

    #[test]
    fn a_change_of_counting_method_is_noted() {
        let mut rows = all_modes("2025", 12, "Revenue");
        rows.extend(all_modes("2026", 1, "Revenue"));
        rows.push(row("2026", 2, "Heavy Rail", 120.0, "APC"));
        let series = parse_json(&response(&rows, "")).unwrap();
        let rail = series.iter().find(|s| s.id == "septa.heavy_rail").unwrap();
        assert_eq!(rail.notes.len(), 1);
        assert_eq!(rail.notes[0].period, Some(m("2026-02")));
        assert_eq!(
            rail.notes[0].text,
            "From February 2026, subway and elevated is counted from automatic passenger counters rather than fare revenue."
        );
        assert!(series.iter().find(|s| s.id == "septa.bus").unwrap().notes.is_empty());
    }

    #[test]
    fn a_truncated_or_failed_response_is_an_error() {
        let rows = all_modes("2026", 1, "APC");
        let err = parse_json(&response(&rows, r#","exceededTransferLimit":true"#)).unwrap_err();
        assert!(err.to_string().contains("cut the response short"), "{err}");
        let err = parse_json(br#"{"error":{"code":400,"message":"Invalid query"}}"#).unwrap_err();
        assert!(err.to_string().contains("error"), "{err}");
        assert!(parse_json(br#"{"features":[]}"#).is_err());
        assert!(parse_json(b"<html>busy</html>").is_err());
    }

    #[test]
    fn a_missing_mode_is_an_error_and_an_unknown_one_is_ignored() {
        let mut rows = all_modes("2026", 1, "APC");
        rows.push(row("2026", 1, "Hovercraft", 5.0, "APC"));
        assert_eq!(parse_json(&response(&rows, "")).unwrap().len(), 6);
        let without_bus: Vec<String> = rows.into_iter().filter(|r| !r.contains("\"Bus\"")).collect();
        let err = parse_json(&response(&without_bus, "")).unwrap_err();
        assert!(err.to_string().contains("no rows for Bus"), "{err}");
    }
}
