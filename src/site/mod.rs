//! The site builder. It reads the last good data for every source and writes
//! a complete static site: one HTML page, hashed assets, a JSON file per
//! chart, CSV downloads and a status file. It never touches the network.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use askama::Template;
use jiff::Timestamp;
use serde::Serialize;

use crate::catalog;
use crate::model::Series;
use crate::sources;
use crate::store::{self, State, Store};

pub mod chart;
pub mod downloads;
pub mod fmt;
pub mod sections;
pub mod table;
pub mod tiles;

use chart::OutFile;
use sections::{FigureView, SectionView};
use tiles::TileView;

const CSS: &[u8] = include_bytes!("../../assets/site.css");
const JS: &[u8] = include_bytes!("../../assets/site.js");
const CHART_JS: &[u8] = include_bytes!("../../assets/vendor/chart.umd.min.js");

pub struct SiteConfig {
    pub title: String,
}

pub struct BuildReport {
    pub files: usize,
    /// Hash of everything a reader can see. It ignores `status.json`, whose
    /// timestamps change on every run, so two runs over unchanged data agree.
    pub content_hash: String,
    /// True when at least one source is serving older data than it should.
    pub degraded: bool,
    /// Things worth a look that did not stop the build.
    pub warnings: Vec<String>,
}

/// Every accepted series from every source, by series id.
pub struct Dataset {
    series: BTreeMap<String, Series>,
    /// Which source each series came from.
    origin: BTreeMap<String, &'static str>,
}

impl Dataset {
    pub fn load(store: &Store) -> Result<Self> {
        let mut series = BTreeMap::new();
        let mut origin = BTreeMap::new();
        for source in sources::all() {
            if let Some(data) = store.load_norm(source.id())? {
                for s in data.series {
                    origin.insert(s.id.clone(), source.id());
                    series.insert(s.id.clone(), s);
                }
            }
        }
        Ok(Dataset { series, origin })
    }

    pub fn get(&self, id: &str) -> Option<&Series> {
        self.series.get(id)
    }

    /// The source a stored series came from. Series calculated on the page
    /// have none of their own; they are credited to what they were made from.
    pub fn origin(&self, id: &str) -> Option<&'static str> {
        self.origin.get(id).copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Series> {
        self.series.values()
    }
}

/// Whether a source's data on the page is as fresh as the publisher's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    Current,
    /// The latest attempt failed; the page shows the last good data.
    Delayed,
    /// Nothing has ever been accepted from this source.
    Missing,
}

impl Freshness {
    fn label(&self) -> &'static str {
        match self {
            Freshness::Current => "Current",
            Freshness::Delayed => "Delayed",
            Freshness::Missing => "Not loaded",
        }
    }
}

struct SourceView {
    label: &'static str,
    publisher: &'static str,
    url: &'static str,
    terms: &'static str,
    data_through: String,
    updated: String,
    state: Freshness,
}

impl SourceView {
    fn state_class(&self) -> &'static str {
        match self.state {
            Freshness::Current => "ok",
            Freshness::Delayed => "warn",
            Freshness::Missing => "none",
        }
    }
}

struct AssetPaths {
    css: String,
    js: String,
    chartjs: String,
}

#[derive(Template)]
#[template(path = "index.html")]
struct IndexPage<'a> {
    title: &'a str,
    region: &'a str,
    updated: Option<String>,
    tiles: &'a [TileView],
    sections: &'a [SectionView],
    sources: &'a [SourceView],
    assets: &'a AssetPaths,
    workbook_url: &'a str,
    all_series_url: &'a str,
    reference_url: &'a str,
    reference_title: &'a str,
    reference_author: &'a str,
}

#[derive(Serialize)]
struct StatusFile<'a> {
    generated_at: String,
    content_hash: &'a str,
    degraded: bool,
    sources: BTreeMap<&'a str, SourceStatus<'a>>,
}

#[derive(Serialize)]
struct SourceStatus<'a> {
    label: &'a str,
    state: Freshness,
    data_through: Option<&'a str>,
    last_checked: Option<&'a str>,
    last_success: Option<&'a str>,
    last_changed: Option<&'a str>,
    last_error: Option<&'a str>,
}

/// Build the whole site into `out`, replacing whatever was there in one step.
pub fn build(store: &Store, state: &State, cfg: &SiteConfig, out: &Path) -> Result<BuildReport> {
    let dataset = Dataset::load(store)?;
    let page = sections::build(&dataset)?;
    if page.sections.is_empty() {
        bail!("no source has loaded any data yet, so there is nothing to build");
    }
    let warnings = cross_checks(&dataset);
    let mut files: Vec<OutFile> = page.files;
    let mut section_views = page.sections;
    let tile_views = page.tiles;

    let assets = AssetPaths {
        css: hashed_asset(&mut files, "site", "css", CSS),
        js: hashed_asset(&mut files, "site", "js", JS),
        chartjs: hashed_asset(&mut files, "chart", "js", CHART_JS),
    };

    let mut source_views = Vec::new();
    let mut newest_change: Option<&str> = None;
    for source in sources::all() {
        let st = state.sources.get(source.id());
        let has_data = store.load_norm(source.id())?.is_some();
        let freshness = match (has_data, st.and_then(|s| s.last_error.as_ref())) {
            (false, _) => Freshness::Missing,
            (true, Some(_)) => Freshness::Delayed,
            (true, None) => Freshness::Current,
        };
        let changed = st.and_then(|s| s.last_changed.as_deref());
        if changed > newest_change {
            newest_change = changed;
        }
        source_views.push(SourceView {
            label: source.label(),
            publisher: source.publisher(),
            url: source.home_url(),
            terms: source.terms(),
            data_through: st
                .and_then(|s| s.data_through.as_deref())
                .and_then(|p| p.parse::<crate::model::Period>().ok())
                .map(|p| p.label())
                .unwrap_or_else(|| "n/a".into()),
            updated: changed.map(fmt::long_date).transpose()?.unwrap_or_else(|| "n/a".into()),
            state: freshness,
        });
    }
    let degraded = source_views.iter().any(|s| s.state != Freshness::Current);

    // A figure whose source is behind says so, right where the reader is.
    let behind: Vec<&str> = sources::all()
        .iter()
        .zip(&source_views)
        .filter(|(_, view)| view.state == Freshness::Delayed)
        .map(|(source, _)| source.id())
        .collect();
    for section in &mut section_views {
        for figure in &mut section.figures {
            match figure {
                FigureView::Chart(c) => {
                    c.delayed = c.sources.iter().any(|l| l.origin.is_some_and(|o| behind.contains(&o)));
                }
                FigureView::Table(t) => {
                    t.delayed = t.sources.iter().any(|l| l.origin.is_some_and(|o| behind.contains(&o)));
                }
            }
        }
    }

    // Everything at once: a workbook with a sheet per figure, and every
    // stored series in one long table.
    let updated = newest_change.map(fmt::long_date).transpose()?;
    let created = newest_change
        .and_then(|t| t.parse::<Timestamp>().ok())
        .map_or(946_684_800, |t| t.as_second());
    let source_lines: Vec<downloads::SourceLine> = source_views
        .iter()
        .map(|v| downloads::SourceLine {
            label: v.label.to_string(),
            publisher: v.publisher.to_string(),
            data_through: v.data_through.clone(),
            retrieved: v.updated.clone(),
            terms: v.terms.to_string(),
        })
        .collect();
    let workbook_url = "downloads/philadelphia-economic-data.xlsx";
    let all_series_url = "downloads/all-series.csv";
    let workbook = {
        let sheets: Vec<downloads::Sheet<'_>> = files
            .iter()
            .filter_map(|f| {
                let name = f.path.strip_prefix("downloads/")?.strip_suffix(".csv")?;
                Some(downloads::Sheet { name, csv: &f.bytes })
            })
            .collect();
        downloads::workbook(&cfg.title, updated.as_deref(), &source_lines, &sheets, created)?
    };
    files.push(OutFile {
        path: workbook_url.into(),
        bytes: workbook,
    });
    files.push(OutFile {
        path: all_series_url.into(),
        bytes: downloads::all_series(dataset.iter())?,
    });

    let page = IndexPage {
        title: &cfg.title,
        region: catalog::REGION_NAME,
        updated,
        tiles: &tile_views,
        sections: &section_views,
        sources: &source_views,
        assets: &assets,
        workbook_url,
        all_series_url,
        reference_url: catalog::REFERENCE_URL,
        reference_title: catalog::REFERENCE_TITLE,
        reference_author: catalog::REFERENCE_AUTHOR,
    };
    files.push(OutFile {
        path: "index.html".into(),
        bytes: page.render().context("rendering index.html")?.into_bytes(),
    });

    files.sort_by(|a, b| a.path.cmp(&b.path));
    if let Some(pair) = files.windows(2).find(|w| w[0].path == w[1].path) {
        bail!("two outputs want the same path: {}", pair[0].path);
    }
    let content_hash = hash_tree(&files);

    let all_sources = sources::all();
    let status = StatusFile {
        generated_at: Timestamp::from_second(Timestamp::now().as_second())?.to_string(),
        content_hash: &content_hash,
        degraded,
        sources: all_sources
            .iter()
            .zip(&source_views)
            .map(|(source, view)| {
                let st = state.sources.get(source.id());
                (
                    source.id(),
                    SourceStatus {
                        label: source.label(),
                        state: view.state,
                        data_through: st.and_then(|s| s.data_through.as_deref()),
                        last_checked: st.and_then(|s| s.last_checked.as_deref()),
                        last_success: st.and_then(|s| s.last_success.as_deref()),
                        last_changed: st.and_then(|s| s.last_changed.as_deref()),
                        last_error: st.and_then(|s| s.last_error.as_deref()),
                    },
                )
            })
            .collect(),
    };
    files.push(OutFile {
        path: "status.json".into(),
        bytes: serde_json::to_vec_pretty(&status)?,
    });

    write_tree(out, &files)?;
    store::write_atomic(&sibling(out, "content-hash")?, format!("{content_hash}\n").as_bytes())?;
    Ok(BuildReport {
        files: files.len(),
        content_hash,
        degraded,
        warnings,
    })
}

/// Figures that two sources both publish should agree. The Philadelphia Fed
/// workbook repeats the BLS payroll total, so a difference between them means
/// one of the two has changed in a way worth knowing about.
fn cross_checks(ds: &Dataset) -> Vec<String> {
    const MONTHS: usize = 12;
    const TOLERANCE: f64 = 0.051; // both are published to one decimal place
    let mut warnings = Vec::new();
    if let (Some(bls), Some(fed)) = (ds.get("nonfarm.sa.msa37980"), ds.get("nonfarm.sa.fedcopy.msa37980")) {
        let differing: Vec<String> = fed
            .obs
            .iter()
            .rev()
            .filter_map(|o| Some((o.p, o.v?, bls.value_at(o.p)?)))
            .take(MONTHS)
            .filter(|(_, a, b)| (a - b).abs() > TOLERANCE)
            .map(|(p, a, b)| format!("{p}: {a} against {b}"))
            .collect();
        if !differing.is_empty() {
            warnings.push(format!(
                "payroll totals in the Philadelphia Fed workbook and from BLS differ ({})",
                differing.join(", ")
            ));
        }
    }
    warnings
}

/// Add an asset under a name that changes whenever its content does, so it
/// can be cached forever. Returns the path the page should reference.
fn hashed_asset(files: &mut Vec<OutFile>, stem: &str, ext: &str, bytes: &[u8]) -> String {
    let hash = store::sha256_hex(bytes);
    let path = format!("assets/{stem}.{}.{ext}", &hash[..12]);
    files.push(OutFile {
        path: path.clone(),
        bytes: bytes.to_vec(),
    });
    path
}

fn hash_tree(files: &[OutFile]) -> String {
    let mut listing = String::new();
    for f in files {
        listing.push_str(&f.path);
        listing.push(' ');
        listing.push_str(&store::sha256_hex(&f.bytes));
        listing.push('\n');
    }
    store::sha256_hex(listing.as_bytes())
}

/// `<parent>/<name>.<suffix>` for an output directory `<parent>/<name>`.
fn sibling(out: &Path, suffix: &str) -> Result<PathBuf> {
    let name = out
        .file_name()
        .and_then(|n| n.to_str())
        .context("the output path needs a directory name")?;
    Ok(out.with_file_name(format!("{name}.{suffix}")))
}

/// Write the whole tree next to its destination and swap it in, so the
/// destination is always a complete site: the old one or the new one.
fn write_tree(out: &Path, files: &[OutFile]) -> Result<()> {
    let pid = std::process::id();
    let tmp = sibling(out, &format!("tmp-{pid}"))?;
    let old = sibling(out, &format!("old-{pid}"))?;
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    if tmp.exists() {
        fs::remove_dir_all(&tmp).with_context(|| format!("clearing {}", tmp.display()))?;
    }
    for f in files {
        let path = tmp.join(&f.path);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        fs::write(&path, &f.bytes).with_context(|| format!("writing {}", path.display()))?;
    }
    let had_previous = out.exists();
    if had_previous {
        fs::rename(out, &old).with_context(|| format!("moving the previous {} aside", out.display()))?;
    }
    if let Err(e) = fs::rename(&tmp, out) {
        if had_previous {
            // Put the previous site back; a failed swap must not leave nothing.
            let _ = fs::rename(&old, out);
        }
        return Err(e).with_context(|| format!("moving the new site into {}", out.display()));
    }
    if had_previous {
        fs::remove_dir_all(&old).with_context(|| format!("removing {}", old.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::COUNTIES;
    use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, SourceData, SourceRef, Status};
    use crate::sources::{
        RawDoc, Source, airport, bea, bps, cityrev, coincident, fhfa, mbos, nbos, phlopen, popest, qcew, qwi, rtt,
        septa,
    };
    use crate::store::SourceState;

    const CHECKED: &str = "2026-12-09T15:00:00Z";
    /// January 1990 through October 2026.
    const MONTHS: usize = 442;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("phillydata-site-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// A survey file in the published layout, May 1968 through November
    /// 2026, with made-up values. Long enough to reach the chart's window.
    fn survey_csv() -> String {
        const ABBR: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let mut text = String::from("DATE,GAC,GAF\n");
        let (mut year, mut month) = (1968, 5);
        for i in 0..703 {
            let wave = (f64::from(i) / 9.0).sin() * 30.0;
            text.push_str(&format!(
                "{}-{:02},{:.1},{:.1}\n",
                ABBR[month - 1],
                year % 100,
                wave,
                wave / 2.0 + 20.0
            ));
            month += 1;
            if month > 12 {
                month = 1;
                year += 1;
            }
        }
        text
    }

    /// A monthly series from January 1990 with values from `f`.
    fn monthly(id: &str, months: usize, f: impl Fn(usize) -> Option<f64>) -> Series {
        let mut p = Period::Month { year: 1990, month: 1 };
        let mut obs = Vec::with_capacity(months);
        for i in 0..months {
            obs.push(match f(i) {
                Some(v) => Observation::new(p, v),
                None => Observation::missing(p, Status::NotCollected),
            });
            p = p.next();
        }
        Series {
            id: id.into(),
            title: id.into(),
            geo: Geo {
                kind: GeoKind::Msa,
                code: "37980".into(),
                name: "Test metro".into(),
            },
            freq: Freq::Monthly,
            unit: "test".into(),
            adjust: Adjust::Sa,
            source: SourceRef {
                name: format!("Test source for {id}"),
                url: "https://example.org/source".into(),
                code: None,
            },
            notes: Vec::new(),
            obs,
        }
    }

    /// October 2025, the month the household survey skipped.
    const SKIPPED: usize = 429;

    /// Made-up but internally consistent labor market data. Payroll jobs
    /// rise by a thousand a month; the metro rate sits at 4.0% and ends at
    /// 3.8%; the national rate is 4.3% throughout.
    fn labor_series() -> (Vec<Series>, Vec<Series>) {
        let jobs = |i: usize| 2500.0 + i as f64;
        let skip = |i: usize, v: f64| (i != SKIPPED).then_some(v);
        // Shares of the ten industry groups; they sum to 1.
        let shares = [
            ("edh", 0.24),
            ("ttu", 0.17),
            ("pbs", 0.16),
            ("govt", 0.11),
            ("leis", 0.09),
            ("fin", 0.07),
            ("mfg", 0.06),
            ("mlc", 0.04),
            ("other", 0.04),
            ("info", 0.02),
        ];
        let mut bls = vec![
            monthly("nonfarm.sa.msa37980", MONTHS, |i| Some(jobs(i))),
            monthly("nonfarm.nsa.msa37980", MONTHS, |i| Some(jobs(i))),
            monthly("nonfarm.sa.us", MONTHS + 1, |i| Some(100_000.0 + 100.0 * i as f64)),
            monthly("unemp_rate.sa.us", MONTHS + 1, |i| skip(i, 4.3)),
        ];
        for (key, share) in shares {
            // Manufacturing shrinks over time and health grows by as much.
            let drift = |i: usize| match key {
                "mfg" => -0.00005 * i as f64,
                "edh" => 0.00005 * i as f64,
                _ => 0.0,
            };
            bls.push(monthly(&format!("jobs.{key}.nsa.msa37980"), MONTHS, |i| {
                Some(((share + drift(i)) * jobs(i) * 10.0).round() / 10.0)
            }));
        }
        let fed = vec![
            monthly("unemp_rate.sa.msa37980", MONTHS, |i| {
                skip(i, if i == MONTHS - 1 { 3.8 } else { 4.0 })
            }),
            monthly("res_emp.sa.msa37980", MONTHS, |i| {
                skip(i, 2_600_000.0 + 1_000.0 * i as f64)
            }),
            monthly("res_unemp.sa.msa37980", MONTHS, |i| skip(i, 120_000.0)),
            monthly("nonfarm.sa.fedcopy.msa37980", MONTHS, |i| Some(jobs(i))),
        ];
        (bls, fed)
    }

    fn save(store: &Store, state: &mut State, source: &str, series: Vec<Series>) {
        let data = SourceData {
            source: source.into(),
            fetched_at: CHECKED.into(),
            series,
        };
        let through = data.data_through().map(|p| p.to_string());
        store.save_norm(&data).unwrap();
        state.sources.insert(
            source.into(),
            SourceState {
                last_checked: Some(CHECKED.into()),
                last_success: Some(CHECKED.into()),
                last_changed: Some(CHECKED.into()),
                data_through: through,
                ..SourceState::default()
            },
        );
    }

    fn doc(name: &str, bytes: &[u8]) -> RawDoc {
        RawDoc {
            name: name.into(),
            url: "test://fixture".into(),
            bytes: bytes.to_vec(),
        }
    }

    /// The sources that read files, parsed from the saved copies of the real
    /// ones. Permits and QCEW come one file per year, so the saved 2025 files
    /// stand in for the years before as well.
    fn file_sources() -> Vec<(&'static str, Vec<Series>)> {
        let gdp = bea::Bea
            .parse(&[doc("CAGDP1.zip", include_bytes!("../../tests/fixtures/bea/CAGDP1.zip"))])
            .unwrap();
        let pop = popest::parse_csv(include_bytes!("../../tests/fixtures/popest/co-est2025-alldata.csv")).unwrap();
        let prices = fhfa::Fhfa
            .parse(&[
                doc(
                    "hpi_po_multid_metro.xlsx",
                    include_bytes!("../../tests/fixtures/fhfa/hpi_po_multid_metro.xlsx"),
                ),
                doc(
                    "hpi_po_us_and_census.txt",
                    include_bytes!("../../tests/fixtures/fhfa/hpi_po_us_and_census.txt"),
                ),
            ])
            .unwrap();
        let permits_2025 = include_bytes!("../../tests/fixtures/bps/co2025a.txt");
        let permits = bps::Bps
            .parse(&[
                doc("co2023a.txt", permits_2025),
                doc("co2024a.txt", permits_2025),
                doc("co2025a.txt", permits_2025),
            ])
            .unwrap();
        // Every industry gets the pharmaceutical file's rows under its own code.
        let mut qcew_docs = Vec::new();
        for (year, bytes) in [
            (2024, &include_bytes!("../../tests/fixtures/qcew/2024_3254.csv")[..]),
            (2025, &include_bytes!("../../tests/fixtures/qcew/2025_3254.csv")[..]),
        ] {
            for industry in &qcew::INDUSTRIES {
                let text = String::from_utf8_lossy(bytes).replace("\"3254\"", &format!("\"{}\"", industry.naics));
                qcew_docs.push(doc(&format!("qcew_{year}_{}.csv", industry.key), text.as_bytes()));
            }
        }
        let industries = qcew::Qcew.parse(&qcew_docs).unwrap();
        let surveys = nbos::parse_xlsx(include_bytes!("../../tests/fixtures/nbos/nboshistory.xlsx")).unwrap();
        let states =
            coincident::parse_xls(include_bytes!("../../tests/fixtures/coincident/coincident-revised.xls")).unwrap();
        let city = phlopen::PhlOpen
            .parse(&[
                doc(
                    "permits.csv",
                    include_bytes!("../../tests/fixtures/phlopen/permits.csv"),
                ),
                doc(
                    "licences.csv",
                    include_bytes!("../../tests/fixtures/phlopen/licences.csv"),
                ),
            ])
            .unwrap();
        let transit = septa::parse_json(include_bytes!("../../tests/fixtures/septa/ridership.json")).unwrap();
        vec![
            ("bea", gdp),
            ("popest", pop),
            ("fhfa", prices),
            ("bps", permits),
            ("qcew", industries),
            ("nbos", surveys),
            ("coincident", states),
            ("phlopen", city),
            ("septa", transit),
            ("qwi", workforce_series()),
            ("rtt", sales_series()),
            ("airport", airport_series()),
            ("cityrev", tax_series()),
        ]
    }

    /// Made-up workforce counts for every county and category, quarterly
    /// from 1999 to the first quarter of 2026: each county's jobs grow a
    /// little every quarter and split across categories in fixed shares.
    fn workforce_series() -> Vec<Series> {
        let mut keys: Vec<(String, f64)> = vec![("emp".into(), 1.0)];
        let groups: [(&str, Vec<&str>); 4] = [
            ("age", qwi::AGES.iter().map(|a| a.0).collect()),
            ("sex", qwi::SEXES.iter().map(|a| a.0).collect()),
            ("edu", qwi::EDUCATION.iter().map(|a| a.0).collect()),
            ("race", qwi::RACES.iter().map(|a| a.0).collect()),
        ];
        for (prefix, codes) in groups {
            let n = codes.len() as f64;
            for code in codes {
                keys.push((format!("{prefix}.{code}"), 1.0 / n));
            }
        }
        let mut out = Vec::new();
        for (c, county) in COUNTIES.iter().enumerate() {
            for (key, share) in &keys {
                let mut p = Period::Quarter { year: 1999, quarter: 1 };
                let mut obs = Vec::new();
                for i in 0..109 {
                    let jobs = (100_000.0 + 10_000.0 * c as f64) * (1.0 + 0.002 * f64::from(i));
                    obs.push(Observation::new(p, (jobs * share).round()));
                    p = p.next();
                }
                let mut s = monthly(&format!("qwi.{key}.c{}", county.fips), 0, |_| None);
                s.freq = Freq::Quarterly;
                s.obs = obs;
                out.push(s);
            }
        }
        out
    }

    /// Three years of made-up monthly sales figures, as the extract holds them.
    fn sales_series() -> Vec<Series> {
        let mut text = String::from("month,deeds,sales,median_price\n");
        let mut p = Period::Month { year: 2024, month: 1 };
        for i in 0..35 {
            text.push_str(&format!("{p},{},{},{}\n", 2000 + i, 1500 + i, 250_000 + 1000 * i));
            p = p.next();
        }
        rtt::parse_extract(text.as_bytes()).unwrap()
    }

    /// The saved September 2026 airport report, relabelled for each of the
    /// 26 months before it as well, so there are running totals to chart.
    fn airport_series() -> Vec<Series> {
        const NAMES: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let report = include_str!("../../tests/fixtures/airport/2026-09.txt");
        let mut docs = Vec::new();
        let mut p = Period::Month { year: 2024, month: 7 };
        for _ in 0..27 {
            let Period::Month { year, month } = p else {
                unreachable!()
            };
            let text = report.replace("September 2026", &format!("{} {year}", NAMES[usize::from(month) - 1]));
            docs.push(doc(&format!("{p}.txt"), text.as_bytes()));
            p = p.next();
        }
        airport::Airport.parse(&docs).unwrap()
    }

    /// Made-up but self-consistent tax statements for July 2024 through
    /// September 2026: every tax brings in 10 a month, so each year-to-date
    /// is ten times the number of months into the fiscal year.
    fn tax_series() -> Vec<Series> {
        let mut reports = BTreeMap::new();
        let mut p = Period::Month { year: 2024, month: 7 };
        for _ in 0..27 {
            let Period::Month { month, .. } = p else { unreachable!() };
            let months_in = f64::from(if month >= 7 { month - 6 } else { month + 6 });
            let report: cityrev::Report = cityrev::TAXES
                .iter()
                .map(|tax| {
                    (
                        tax.key,
                        cityrev::Figures {
                            last_year_total: Some(120e6),
                            month: 10e6,
                            month_year_ago: 9e6,
                            to_date: 10e6 * months_in,
                            to_date_year_ago: 9e6 * months_in,
                        },
                    )
                })
                .collect();
            reports.insert(p, report);
            p = p.next();
        }
        cityrev::assemble(&reports).unwrap()
    }

    /// A store with every source loaded, and a matching run ledger.
    fn loaded_store(dir: &Path) -> (Store, State) {
        let store = Store::open(&dir.join("var")).unwrap();
        let mut state = State::default();
        let (bls, fed) = labor_series();
        save(&store, &mut state, "bls", bls);
        save(&store, &mut state, "fedmsa", fed);
        for (source, series) in file_sources() {
            save(&store, &mut state, source, series);
        }
        save(
            &store,
            &mut state,
            "mbos",
            mbos::parse_csv(survey_csv().as_bytes()).unwrap(),
        );
        (store, state)
    }

    fn cfg() -> SiteConfig {
        SiteConfig {
            title: "Test Site".into(),
        }
    }

    #[test]
    fn builds_a_complete_site_that_credits_the_reference() {
        let dir = temp_dir("build");
        let (store, state) = loaded_store(&dir);
        let out = dir.join("out/public");
        let report = build(&store, &state, &cfg(), &out).unwrap();
        assert!(!report.degraded);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);

        let html = fs::read_to_string(out.join("index.html")).unwrap();
        // The credit to the page this project is modelled on must be present,
        // as a link, in both the About section and the footer.
        let link = format!("href=\"{}\"", catalog::REFERENCE_URL);
        assert_eq!(html.matches(&link).count(), 2, "expected the reference link twice");
        assert!(html.contains(catalog::REFERENCE_AUTHOR));
        assert!(html.contains("Test Site"));
        assert!(html.contains("December 9, 2026"));

        // Sections appear in reading order, each with its figures' files.
        let order: Vec<usize> = [
            "unemployment",
            "jobs",
            "industries",
            "output",
            "people",
            "housing",
            "workforce",
            "city-and-region",
            "about",
        ]
        .iter()
        .map(|id| {
            html.find(&format!("<section id=\"{id}\""))
                .unwrap_or_else(|| panic!("no section {id}"))
        })
        .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "sections out of order");
        for chart in [
            "unemployment-rate",
            "unemployment-gap",
            "jobs-index",
            "labor-force",
            "industry-change",
            "industry-share",
            "manufacturing-jobs",
            "real-gdp",
            "population",
            "population-change",
            "house-prices",
            "house-price-change",
            "housing-permits",
            "jobs-by-age",
            "jobs-by-education",
            "jobs-by-race",
            "jobs-by-sex",
            "mbos-activity",
            "nbos-activity",
            "state-indexes",
            "city-permits",
            "city-licences",
            "city-sales",
            "city-sale-price",
            "septa-ridership",
            "airport-passengers",
            "airport-cargo",
            "city-wage-tax",
            "city-other-taxes",
        ] {
            assert!(out.join(format!("data/{chart}.json")).exists(), "{chart}.json");
            assert!(out.join(format!("downloads/{chart}.csv")).exists(), "{chart}.csv");
            assert!(html.contains(&format!("id=\"fig-{chart}\"")), "figure {chart}");
        }
        // Tables are static: a figure and a download, no chart data.
        for table in [
            "industry-spotlight",
            "gdp-by-county",
            "population-by-county",
            "permits-by-county",
            "jobs-by-county",
            "city-taxes",
        ] {
            assert!(out.join(format!("downloads/{table}.csv")).exists(), "{table}.csv");
            assert!(
                !out.join(format!("data/{table}.json")).exists(),
                "{table} needs no chart data"
            );
            assert!(html.contains(&format!("id=\"fig-{table}\"")), "figure {table}");
        }
        assert_eq!(html.matches("<li class=\"tile\">").count(), 6);
        // The two downloads that carry everything, linked from the page.
        for all in ["downloads/philadelphia-economic-data.xlsx", "downloads/all-series.csv"] {
            assert!(out.join(all).exists(), "{all}");
            assert!(html.contains(&format!("href=\"{all}\"")), "{all} is not linked");
        }

        assert!(out.join("status.json").exists());
        let hash = fs::read_to_string(dir.join("out/public.content-hash")).unwrap();
        assert_eq!(hash.trim(), report.content_hash);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_summaries_say_what_the_data_says() {
        let dir = temp_dir("text");
        let (store, state) = loaded_store(&dir);
        let out = dir.join("public");
        build(&store, &state, &cfg(), &out).unwrap();
        let html = fs::read_to_string(out.join("index.html")).unwrap();
        for sentence in [
            // October 2025 was not collected, so the comparison names the
            // nearest earlier month instead of saying "a year earlier".
            "The metro area&#39;s unemployment rate was 3.8% in October 2026, below the national rate of 4.3%. In September 2025 it was 4.0%.",
            "It has been below the national rate in each of the last 441 months for which both were published.",
            "Employers in the metro area had 2.94 million jobs on their payrolls in October 2026, 12,000 more than a year earlier, a gain of 0.4%.",
            "That is 2.8% above the level of February 2020, the last month before the pandemic. Across the United States, payrolls are 5.9% above it.",
            "Counting people rather than jobs, 3.04 million of the area&#39;s residents were employed in October 2026 and about 120,000 were out of work and looking, a labor force of 3.16 million.",
            "Manufacturers in the area employed an average of",
            // From the saved copies of the real files.
            "The area&#39;s eleven counties produced $615.3 billion of goods and services in 2025. Adjusted for inflation, that was 2.2% more than in 2024; the national economy grew 2.3% over the same year.",
            "Philadelphia County produces the largest share, 23.4%, followed by Montgomery County with 18.9%.",
            "About 6.33 million people lived in the eleven counties on July 1, 2025, 84,100 more than on April 1, 2020 (+1.3%).",
            "Over that time births outnumbered deaths by 25,500. Migration from abroad added a net 133,900 residents, and moves to and from the rest of the country took away a net 78,600.",
            "Ten of the eleven counties have more residents than in 2020. Chester County grew fastest (+4.2%); Philadelphia County lost the largest share (\u{2212}1.8%).",
            "House prices in the metro area were 4.6% higher in the third quarter of 2026 than a year earlier, by the Federal Housing Finance Agency&#39;s purchase-only index. Nationally the change was +2.5%.",
            "Prices here are 3.9 times what they were in the first quarter of 1991; nationally they are 4.4 times.",
            // The test store holds the 2025 permits file for 2024 as well.
            "Permits were issued for 12,900 homes in the eleven counties in 2025, the same as the 12,900 of 2024. 43.8% of them were in buildings of two or more units.",
            // The made-up workforce splits every county's jobs evenly: two
            // of the eight age groups are 55 and older, one of two sexes.
            "Workers 55 and older held 25.0% of the area&#39;s jobs in 2025, compared with 25.0% in 2000.",
            "Women held 50.0% of jobs in 2025.",
            // Sales run to November 2026, the last two months preliminary:
            // the total stops at September, and so does the price quoted.
            "18,318 properties were sold in the city in the twelve months to September 2026, up from 18,174 a year earlier. The median price in September 2026 was $282,000.",
            // Every made-up tax brings in $10 million a month.
            "The city collected $0.12 billion in wage, earnings and net profits taxes in the twelve months to September 2026, about the same as in the twelve months before.",
        ] {
            assert!(html.contains(sentence), "missing: {sentence}");
        }
        // The education chart shows one year's mix and no comparison.
        assert!(html.contains("Jobs by the worker&#39;s education, 2025"));
        assert!(!html.contains("bachelor&#39;s degree or more, compared with"));
        // Tiles: value, change and period for each headline figure.
        for text in [
            "<p class=\"tile-value\">3.8%</p>",
            "Down 0.2 points from September 2025",
            "<p class=\"tile-value\">2.94 million</p>",
            "Up 12,000 from a year earlier",
            "<p class=\"tile-value\">3.16 million</p>",
            "Up 13,000 from September 2025",
            "October 2026, seasonally adjusted",
            "<p class=\"tile-value\">+2.2%</p>",
            "United States: +2.3%",
            "<p class=\"tile-value\">6.33 million</p>",
            "Up 16,000 from a year earlier",
            "July 1, 2025",
            "<p class=\"tile-value\">25.0%</p>",
            "The same as in 2000",
            "2025, share of all jobs",
            // The county tables: a body row, and the row for the whole.
            "<th scope=\"row\">Philadelphia, PA</th><td class=\"num\">$143.7B</td>",
            "<th scope=\"row\">All eleven counties</th><td class=\"num\">6,329,118</td>",
        ] {
            assert!(html.contains(text), "missing: {text}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_page_loads_nothing_from_another_origin() {
        let dir = temp_dir("origin");
        let (store, state) = loaded_store(&dir);
        let out = dir.join("public");
        build(&store, &state, &cfg(), &out).unwrap();
        let html = fs::read_to_string(out.join("index.html")).unwrap();
        // Every script and stylesheet reference is a relative path into assets/.
        for tag in html
            .split('<')
            .filter(|t| t.starts_with("script") || t.starts_with("link"))
        {
            assert!(!tag.contains("http"), "external resource in <{tag}");
            assert!(tag.contains("assets/"), "unexpected resource in <{tag}");
        }
        // No inline script or style, so a strict Content-Security-Policy holds.
        assert!(!html.contains("style=\""));
        assert!(!html.contains("<style"));
        assert!(!html.contains("onclick="));
        for asset in fs::read_dir(out.join("assets")).unwrap() {
            let name = asset.unwrap().file_name().into_string().unwrap();
            assert!(html.contains(&name), "{name} is written but never referenced");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rebuilding_unchanged_data_gives_the_same_hash_and_replaces_cleanly() {
        let dir = temp_dir("rebuild");
        let (store, state) = loaded_store(&dir);
        let out = dir.join("public");
        let first = build(&store, &state, &cfg(), &out).unwrap();
        fs::write(out.join("stale.txt"), "left over").unwrap();
        let second = build(&store, &state, &cfg(), &out).unwrap();
        assert_eq!(first.content_hash, second.content_hash);
        assert!(
            !out.join("stale.txt").exists(),
            "the old tree must be replaced, not merged into"
        );
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains(".tmp-") || n.contains(".old-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failing_source_keeps_its_data_and_is_marked_delayed() {
        let dir = temp_dir("delayed");
        let (store, mut state) = loaded_store(&dir);
        state.sources.get_mut("mbos").unwrap().last_error = Some("server answered HTTP 503".into());
        let out = dir.join("public");
        let report = build(&store, &state, &cfg(), &out).unwrap();
        assert!(report.degraded);
        let html = fs::read_to_string(out.join("index.html")).unwrap();
        // Once in the sources table, and once on each figure the survey feeds.
        let badges = html.matches("<span class=\"state warn\">Delayed</span>").count();
        assert_eq!(badges, 2, "the sources table and the one chart from that source");
        let chart = html.split("id=\"fig-mbos-activity\"").nth(1).unwrap();
        assert!(chart.split("</figure>").next().unwrap().contains("class=\"delayed\""));
        let other = html.split("id=\"fig-unemployment-rate\"").nth(1).unwrap();
        assert!(!other.split("</figure>").next().unwrap().contains("class=\"delayed\""));
        assert!(
            html.contains("id=\"city-and-region\""),
            "last good data must still be shown"
        );
        let status: serde_json::Value = serde_json::from_slice(&fs::read(out.join("status.json")).unwrap()).unwrap();
        assert_eq!(status["sources"]["mbos"]["state"], "delayed");
        assert_eq!(status["sources"]["mbos"]["last_error"], "server answered HTTP 503");
        assert_eq!(status["sources"]["bls"]["state"], "current");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_source_that_never_loaded_leaves_out_its_sections_and_nothing_else() {
        let dir = temp_dir("partial");
        let store = Store::open(&dir.join("var")).unwrap();
        let mut state = State::default();
        save(
            &store,
            &mut state,
            "mbos",
            mbos::parse_csv(survey_csv().as_bytes()).unwrap(),
        );
        let out = dir.join("public");
        let report = build(&store, &state, &cfg(), &out).unwrap();
        assert!(report.degraded, "fifteen sources are missing");
        let html = fs::read_to_string(out.join("index.html")).unwrap();
        assert!(html.contains("<section id=\"city-and-region\""));
        for absent in [
            "<section id=\"unemployment\"",
            "<section id=\"jobs\"",
            "<section id=\"output\"",
            "<section id=\"housing\"",
            "class=\"tile\"",
        ] {
            assert!(!html.contains(absent), "{absent} should not be on the page");
        }
        assert_eq!(html.matches("Not loaded").count(), 15);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn if_the_adjusted_unemployment_series_stops_the_unadjusted_one_takes_over() {
        let dir = temp_dir("fallback");
        let store = Store::open(&dir.join("var")).unwrap();
        let mut state = State::default();
        let (mut bls, mut fed) = labor_series();
        // The Fed workbook stopped four months ago; BLS kept publishing.
        for s in &mut fed {
            s.obs.truncate(MONTHS - 4);
        }
        bls.push(monthly("unemp_rate.nsa.msa37980", MONTHS, |i| {
            (i != SKIPPED).then_some(if i == MONTHS - 1 { 3.6 } else { 4.1 })
        }));
        save(&store, &mut state, "bls", bls);
        save(&store, &mut state, "fedmsa", fed);
        let out = dir.join("public");
        build(&store, &state, &cfg(), &out).unwrap();
        let html = fs::read_to_string(out.join("index.html")).unwrap();
        assert!(
            html.contains(
                "The metro area&#39;s unemployment rate was 3.6% in October 2026, not adjusted for the season."
            )
        );
        assert!(html.contains("Percent of the labor force, not seasonally adjusted, monthly"));
        assert!(
            html.contains("October 2026, not seasonally adjusted"),
            "the tile says so too"
        );
        // No comparison with the national rate, which is adjusted.
        assert!(!html.contains("id=\"fig-unemployment-gap\""));
        assert!(!html.contains("below the national rate"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn disagreement_between_two_sources_for_one_figure_is_reported() {
        let dir = temp_dir("cross");
        let store = Store::open(&dir.join("var")).unwrap();
        let mut state = State::default();
        let (bls, mut fed) = labor_series();
        let copy = fed.iter_mut().find(|s| s.id == "nonfarm.sa.fedcopy.msa37980").unwrap();
        copy.obs.last_mut().unwrap().v = Some(9999.0);
        save(&store, &mut state, "bls", bls);
        save(&store, &mut state, "fedmsa", fed);
        let report = build(&store, &state, &cfg(), &dir.join("public")).unwrap();
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        assert!(
            report.warnings[0].contains("2026-10: 9999 against 2941"),
            "{:?}",
            report.warnings
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn building_with_no_data_fails_and_leaves_the_existing_site_alone() {
        let dir = temp_dir("empty");
        let store = Store::open(&dir.join("var")).unwrap();
        let out = dir.join("public");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("index.html"), "previous site").unwrap();
        assert!(build(&store, &State::default(), &cfg(), &out).is_err());
        assert_eq!(fs::read_to_string(out.join("index.html")).unwrap(), "previous site");
        fs::remove_dir_all(&dir).unwrap();
    }
}
