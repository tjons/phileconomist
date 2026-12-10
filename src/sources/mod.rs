//! Data sources. Each one knows how to download its raw documents and how to
//! turn them into series. Parsing is pure, so it is tested offline against
//! saved documents.

use anyhow::Result;
use jiff::Timestamp;

use crate::catalog::County;
use crate::fetch::Fetcher;
use crate::model::{Geo, GeoKind, Series, SourceData};

pub mod airport;
pub mod bea;
pub mod bls;
pub mod bps;
pub mod cityrev;
pub mod coincident;
pub mod fedmsa;
pub mod fhfa;
pub mod mbos;
pub mod nbos;
pub mod phlopen;
pub mod popest;
pub mod qcew;
pub mod qwi;
pub mod rtt;
pub mod septa;
pub mod sheet;

pub fn us_geo() -> Geo {
    Geo {
        kind: GeoKind::Us,
        code: "US".into(),
        name: "United States".into(),
    }
}

pub fn metro_geo() -> Geo {
    Geo {
        kind: GeoKind::Msa,
        code: "37980".into(),
        name: "Philadelphia-Camden-Wilmington, PA-NJ-DE-MD".into(),
    }
}

pub fn county_geo(county: &County) -> Geo {
    Geo {
        kind: GeoKind::County,
        code: county.fips.into(),
        name: format!("{} County, {}", county.name, county.state),
    }
}

/// One downloaded document, exactly as the publisher served it.
#[derive(Clone, Debug)]
pub struct RawDoc {
    /// A stable file name, used for the raw archive and its extension.
    pub name: String,
    pub url: String,
    pub bytes: Vec<u8>,
}

/// What a source is given when asked to fetch.
pub struct FetchCx<'a> {
    pub fetcher: &'a mut Fetcher,
    /// The source's last accepted data, if any.
    pub previous: Option<&'a SourceData>,
    /// When the source's whole history was last fetched.
    pub last_full: Option<Timestamp>,
    /// The marker the source returned with its last accepted fetch.
    pub marker: Option<&'a str>,
    pub now: Timestamp,
}

impl FetchCx<'_> {
    /// Whether there is stored history to build on. When there is not, a
    /// source fetches everything it has. A forced full fetch arrives here
    /// with no marker and no record of an earlier full fetch, and sources
    /// treat that the same way.
    pub fn starting_over(&self) -> bool {
        self.previous.is_none() || (self.marker.is_none() && self.last_full.is_none())
    }
}

/// What a fetch brought back.
pub struct Fetch {
    pub docs: Vec<RawDoc>,
    /// True when the documents cover the source's whole history. False when
    /// they cover only some periods, which are then laid over the data
    /// already stored.
    pub full: bool,
    /// To be handed back on the next fetch; see [`FetchCx::marker`].
    pub marker: Option<String>,
    /// The publisher has nothing new, so nothing was downloaded.
    pub unchanged: bool,
}

impl Fetch {
    /// Documents covering the source's whole history.
    pub fn full(docs: Vec<RawDoc>) -> Self {
        Fetch::of(docs, true)
    }

    pub fn of(docs: Vec<RawDoc>, full: bool) -> Self {
        Fetch {
            docs,
            full,
            marker: None,
            unchanged: false,
        }
    }

    /// Nothing new since the fetch that returned the current marker.
    pub fn unchanged() -> Self {
        Fetch {
            docs: Vec::new(),
            full: false,
            marker: None,
            unchanged: true,
        }
    }

    pub fn with_marker(mut self, marker: impl Into<String>) -> Self {
        self.marker = Some(marker.into());
        self
    }
}

/// How often a source is worth asking for new data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cadence {
    Daily,
    Weekly,
    Monthly,
}

impl Cadence {
    /// A source is due again once its last success is at least this old.
    /// Slightly under the nominal interval, so a run that starts a few
    /// minutes early does not skip a whole cycle.
    pub fn min_age_secs(&self) -> i64 {
        const HOUR: i64 = 3600;
        match self {
            Cadence::Daily => 20 * HOUR,
            Cadence::Weekly => (6 * 24 + 12) * HOUR,
            Cadence::Monthly => 27 * 24 * HOUR,
        }
    }
}

pub trait Source {
    /// Short stable identifier; also the file name of the last-good data.
    fn id(&self) -> &'static str;
    /// What the About table calls this source.
    fn label(&self) -> &'static str;
    fn publisher(&self) -> &'static str;
    /// The publisher's own page about the data, for readers.
    fn home_url(&self) -> &'static str;
    /// Reuse terms, summarized for the About table.
    fn terms(&self) -> &'static str;
    fn cadence(&self) -> Cadence;
    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch>;
    /// Turn fetched documents into series. Pure: no network, no clock.
    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>>;
    /// A last pass over the source's whole history, after a fetch has been
    /// laid over what was stored and gaps have been made explicit. `parse`
    /// may see only the newest documents; anything that needs neighbouring
    /// periods, such as working out a missing month, belongs here. It must
    /// give the same answer when run again on its own output.
    fn finish(&self, _series: &mut [Series]) {}
}

/// Lay newly fetched periods over stored history. Each new observation
/// replaces the stored one for its period or is added; every other stored
/// observation is kept. So a fetch may bring a recent stretch of every
/// series, or a few scattered periods, and either way nothing already held
/// is lost. A series absent from the new data is kept as it was.
pub fn overlay(stored: &[Series], window: Vec<Series>) -> Vec<Series> {
    let mut merged: Vec<Series> = Vec::with_capacity(stored.len().max(window.len()));
    for mut fresh in window {
        if let Some(old) = stored.iter().find(|s| s.id == fresh.id) {
            let mut by_period: std::collections::BTreeMap<_, _> = old.obs.iter().map(|o| (o.p, o.clone())).collect();
            for o in fresh.obs.drain(..) {
                by_period.insert(o.p, o);
            }
            fresh.obs = by_period.into_values().collect();
        }
        merged.push(fresh);
    }
    for old in stored {
        if !merged.iter().any(|s| s.id == old.id) {
            merged.push(old.clone());
        }
    }
    merged
}

/// Make every series run without a skipped period from its first to its
/// last: a period with no observation gets an explicit gap. Sources built
/// from one document per period, where a document can be missing, rely on
/// this instead of each filling its own holes.
pub fn fill_gaps(series: &mut [Series]) {
    use crate::model::{Observation, Status};
    for s in series {
        let (Some(first), Some(last)) = (s.obs.first().map(|o| o.p), s.obs.last().map(|o| o.p)) else {
            continue;
        };
        if s.obs.windows(2).all(|w| w[1].p == w[0].p.next()) {
            continue;
        }
        let mut have: std::collections::BTreeMap<_, _> = s.obs.drain(..).map(|o| (o.p, o)).collect();
        let mut p = first;
        while p <= last {
            s.obs.push(
                have.remove(&p)
                    .unwrap_or_else(|| Observation::missing(p, Status::NotAvailable)),
            );
            p = p.next();
        }
    }
}

/// Every source, in the order the About table lists them.
pub fn all() -> Vec<Box<dyn Source>> {
    vec![
        Box::new(bls::Bls),
        Box::new(fedmsa::FedMsa),
        Box::new(qwi::Qwi),
        Box::new(qcew::Qcew),
        Box::new(bea::Bea),
        Box::new(popest::PopEst),
        Box::new(fhfa::Fhfa),
        Box::new(bps::Bps),
        Box::new(mbos::Mbos),
        Box::new(nbos::Nbos),
        Box::new(coincident::Coincident),
        Box::new(phlopen::PhlOpen),
        Box::new(rtt::Rtt),
        Box::new(septa::Septa),
        Box::new(airport::Airport),
        Box::new(cityrev::CityRev),
    ]
}

pub fn by_id(id: &str) -> Option<Box<dyn Source>> {
    all().into_iter().find(|s| s.id() == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, SourceRef};

    fn series(id: &str, start: &str, values: &[f64]) -> Series {
        let mut p: Period = start.parse().unwrap();
        let mut obs = Vec::new();
        for v in values {
            obs.push(Observation::new(p, *v));
            p = p.next();
        }
        Series {
            id: id.into(),
            title: id.into(),
            geo: Geo {
                kind: GeoKind::Us,
                code: "US".into(),
                name: "United States".into(),
            },
            freq: Freq::Monthly,
            unit: "units".into(),
            adjust: Adjust::None,
            source: SourceRef {
                name: "t".into(),
                url: "u".into(),
                code: None,
            },
            notes: Vec::new(),
            obs,
        }
    }

    fn values(s: &Series) -> Vec<(String, f64)> {
        s.obs.iter().map(|o| (o.p.to_string(), o.v.unwrap())).collect()
    }

    #[test]
    fn the_window_replaces_from_its_first_period_and_keeps_what_came_before() {
        let stored = [series("a", "2019-11", &[1.0, 2.0, 3.0, 4.0])];
        let window = vec![series("a", "2020-01", &[30.0, 40.0, 50.0])];
        let merged = overlay(&stored, window);
        assert_eq!(merged.len(), 1);
        assert_eq!(
            values(&merged[0]),
            vec![
                ("2019-11".to_string(), 1.0),
                ("2019-12".to_string(), 2.0),
                ("2020-01".to_string(), 30.0),
                ("2020-02".to_string(), 40.0),
                ("2020-03".to_string(), 50.0),
            ]
        );
    }

    #[test]
    fn scattered_new_periods_replace_only_themselves() {
        // A revised March and a new June arrive; April and May are not sent.
        let stored = [series("a", "2026-01", &[1.0, 2.0, 3.0, 4.0, 5.0])];
        let mut revised = series("a", "2026-03", &[30.0]);
        revised.obs.push(Observation::new("2026-06".parse().unwrap(), 60.0));
        let merged = overlay(&stored, vec![revised]);
        assert_eq!(
            values(&merged[0]),
            vec![
                ("2026-01".to_string(), 1.0),
                ("2026-02".to_string(), 2.0),
                ("2026-03".to_string(), 30.0),
                ("2026-04".to_string(), 4.0),
                ("2026-05".to_string(), 5.0),
                ("2026-06".to_string(), 60.0),
            ]
        );
    }

    #[test]
    fn a_skipped_period_becomes_an_explicit_gap() {
        let mut s = series("a", "2026-01", &[1.0]);
        s.obs.push(Observation::new("2026-04".parse().unwrap(), 4.0));
        let mut all = vec![s, series("b", "2026-01", &[1.0, 2.0])];
        fill_gaps(&mut all);
        let got: Vec<_> = all[0].obs.iter().map(|o| (o.p.to_string(), o.v)).collect();
        assert_eq!(
            got,
            vec![
                ("2026-01".to_string(), Some(1.0)),
                ("2026-02".to_string(), None),
                ("2026-03".to_string(), None),
                ("2026-04".to_string(), Some(4.0)),
            ]
        );
        assert_eq!(all[1].obs.len(), 2, "a series with no holes is left alone");
    }

    #[test]
    fn series_on_only_one_side_are_kept() {
        let stored = [series("old", "2020-01", &[1.0]), series("both", "2020-01", &[1.0])];
        let window = vec![series("both", "2020-01", &[9.0]), series("new", "2020-01", &[5.0])];
        let merged = overlay(&stored, window);
        let ids: Vec<_> = merged.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["both", "new", "old"]);
        assert_eq!(values(&merged[0]), vec![("2020-01".to_string(), 9.0)]);
    }

    #[test]
    fn source_ids_are_unique() {
        let mut ids: Vec<_> = all().iter().map(|s| s.id()).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count);
    }
}
