//! The page's content: which sections exist, what each one says, and which
//! figures it shows. A section is built only when its data is present, so a
//! source that has never loaded leaves a gap in the page, not an error.
//! Every sentence is assembled from the data and guarded by its presence.

use anyhow::Result;

use crate::catalog::{COUNTIES, County, SKIPPED_MONTH_NOTE};
use crate::derive;
use crate::model::{Period, Series, Status};
use crate::site::Dataset;
use crate::site::chart::{
    BarChart, BarGroup, ChartView, ColumnChart, Layer, Line, LineChart, Link, Marker, OutFile, Tone,
};
use crate::site::fmt;
use crate::site::table::{Cell, TableFigure, TableFigureView};
use crate::site::tiles::{self, Better, TileView};
use crate::sources::{cityrev, qcew, qwi, septa};

pub enum FigureView {
    Chart(ChartView),
    Table(TableFigureView),
}

pub struct SectionView {
    pub id: &'static str,
    pub title: &'static str,
    pub intro: Vec<String>,
    pub figures: Vec<FigureView>,
}

pub struct Page {
    pub tiles: Vec<TileView>,
    pub sections: Vec<SectionView>,
    pub files: Vec<OutFile>,
}

/// The month payrolls are indexed to: the last one before the pandemic.
const PRE_PANDEMIC: Period = Period::Month { year: 2020, month: 2 };

/// The ten industry groups BLS publishes for the metro area: series id
/// fragment and the name used on the page.
const INDUSTRIES: [(&str, &str); 10] = [
    ("edh", "Private education and health"),
    ("ttu", "Trade, transportation and utilities"),
    ("pbs", "Professional and business services"),
    ("govt", "Government"),
    ("leis", "Leisure and hospitality"),
    ("fin", "Financial activities"),
    ("mfg", "Manufacturing"),
    ("mlc", "Mining, logging and construction"),
    ("other", "Other services"),
    ("info", "Information"),
];

pub fn build(ds: &Dataset) -> Result<Page> {
    let mut page = Page {
        tiles: headline_tiles(ds),
        sections: Vec::new(),
        files: Vec::new(),
    };
    for section in [
        unemployment(ds)?,
        jobs(ds)?,
        industries(ds)?,
        output(ds)?,
        people(ds)?,
        housing(ds)?,
        workforce(ds)?,
        city_and_region(ds)?,
    ]
    .into_iter()
    .flatten()
    {
        page.sections.push(section.0);
        page.files.extend(section.1);
    }
    Ok(page)
}

type Built = Option<(SectionView, Vec<OutFile>)>;

/// Collects a section's figures and the files behind them.
#[derive(Default)]
struct Figures {
    views: Vec<FigureView>,
    files: Vec<OutFile>,
}

impl Figures {
    fn add_table(&mut self, table: &TableFigure<'_>) -> Result<()> {
        let rendered = table.render()?;
        self.views.push(FigureView::Table(rendered.view));
        self.files.extend(rendered.files);
        Ok(())
    }

    fn add(&mut self, rendered: crate::site::chart::Rendered) {
        self.views.push(FigureView::Chart(rendered.view));
        self.files.extend(rendered.files);
    }
}

/// The distinct sources behind a set of series, in first-use order.
fn sources(ds: &Dataset, series: &[&Series]) -> Vec<Link> {
    let mut links: Vec<Link> = Vec::new();
    for s in series {
        if !links.iter().any(|l| l.url == s.source.url) {
            links.push(Link::to_source(s, ds.origin(&s.id)));
        }
    }
    links
}

/// `3.15 million` from a count of people or jobs.
fn millions(count: f64) -> String {
    format!("{} million", fmt::num(count / 1e6, 2))
}

/// A count rounded to the nearest hundred, which is as fine as these
/// survey estimates should be read.
fn hundreds(count: f64) -> String {
    fmt::num((count / 100.0).round() * 100.0, 0)
}

fn percent(v: f64) -> String {
    format!("{}%", fmt::num(v, 1))
}

/// `above` or `below`, for comparing a figure with a benchmark.
fn side(delta: f64) -> &'static str {
    if delta >= 0.0 { "above" } else { "below" }
}

// --- Headline tiles -------------------------------------------------------

fn headline_tiles(ds: &Dataset) -> Vec<TileView> {
    let mut out = Vec::new();

    if let Some((rate, adjusted)) = metro_unemployment(ds)
        && let Some(latest) = rate.latest()
        && let Some(v) = latest.v
    {
        out.push(TileView {
            label: "Unemployment rate".into(),
            value: percent(v),
            delta: tiles::delta(rate, latest.p, Better::Lower, |d| {
                let size = fmt::num(d, 1);
                format!("{size} {}", if size == "1.0" { "point" } else { "points" })
            }),
            spark: tiles::sparkline(rate, 24),
            meta: format!(
                "{}, {}",
                latest.p.label(),
                if adjusted {
                    "seasonally adjusted"
                } else {
                    "not seasonally adjusted"
                }
            ),
        });
    }

    if let Some(jobs) = ds.get("nonfarm.sa.msa37980")
        && let Some(latest) = jobs.latest()
        && let Some(v) = latest.v
    {
        out.push(TileView {
            label: "Payroll jobs".into(),
            value: millions(v * 1000.0),
            delta: tiles::delta(jobs, latest.p, Better::Higher, |d| hundreds(d * 1000.0)),
            spark: tiles::sparkline(jobs, 24),
            meta: format!("{}, seasonally adjusted", latest.p.label()),
        });
    }

    if let Some(force) = labor_force(ds)
        && let Some(latest) = force.latest()
        && let Some(v) = latest.v
    {
        out.push(TileView {
            label: "Labor force".into(),
            value: millions(v),
            delta: tiles::delta(&force, latest.p, Better::Higher, hundreds),
            spark: tiles::sparkline(&force, 24),
            meta: format!("{}, seasonally adjusted", latest.p.label()),
        });
    }

    if let Some(real) = metro_sum(ds, "gdp.real", "gdp.real.msa37980", "Real GDP")
        && let Some(latest) = real.latest()
        && let Some(now) = latest.v
        && let Some(before) = real.value_at(latest.p.years_back(1))
        && let Some(growth) = derive::pct_change(before, now)
    {
        out.push(TileView {
            label: "Real GDP growth".into(),
            value: signed_percent(growth),
            // Not a change in the figure, so no arrow: the national rate, for scale.
            delta: ds
                .get("gdp.real.us")
                .and_then(|us| derive::pct_change(us.value_at(latest.p.years_back(1))?, us.value_at(latest.p)?))
                .map(|us| tiles::DeltaView {
                    arrow: "none",
                    tone: "neutral",
                    text: format!("United States: {}", signed_percent(us)),
                }),
            spark: tiles::sparkline(&real, 12),
            meta: format!("{}, from the year before, adjusted for inflation", latest.p.label()),
        });
    }

    if let Some(pop) = metro_sum(ds, "pop", "pop.msa37980", "Population")
        && let Some(latest) = pop.latest()
        && let Some(v) = latest.v
    {
        out.push(TileView {
            label: "Population".into(),
            value: millions(v),
            delta: tiles::delta(&pop, latest.p, Better::Higher, hundreds),
            spark: tiles::sparkline(&pop, 12),
            meta: format!("July 1, {}", latest.p.label()),
        });
    }

    if let Some(share) = older_worker_share(ds)
        && let Some(latest) = share.latest()
        && let Some(now) = latest.v
    {
        // Compared with the year the Workforce section starts from rather
        // than the year before: this figure moves slowly, and the long
        // shift is the point.
        let delta = share
            .value_at(WORKFORCE_BASE)
            .filter(|_| WORKFORCE_BASE < latest.p)
            .map(|then| {
                let change = now - then;
                let size = fmt::num(change.abs(), 1);
                let from = WORKFORCE_BASE.label();
                if size == "0.0" {
                    return tiles::DeltaView {
                        arrow: "flat",
                        tone: "neutral",
                        text: format!("The same as in {from}"),
                    };
                }
                tiles::DeltaView {
                    arrow: if change > 0.0 { "up" } else { "down" },
                    tone: "neutral",
                    text: format!("{} {size} points from {from}", if change > 0.0 { "Up" } else { "Down" }),
                }
            });
        out.push(TileView {
            label: "Jobs held by workers 55 and older".into(),
            value: percent(now),
            delta,
            spark: tiles::sparkline(&share, 30),
            meta: format!("{}, share of all jobs", latest.p.label()),
        });
    }
    out
}

/// A QWI measure for the whole area as calendar-year averages: the counties
/// added together quarter by quarter, then averaged over each year that has
/// all four quarters for every county.
fn qwi_annual(ds: &Dataset, key: &str) -> Option<Series> {
    let quarterly = metro_sum(ds, &format!("qwi.{key}"), &format!("qwi.{key}.msa37980"), key)?;
    let annual = derive::annual_average(&quarterly, &format!("qwi.{key}.annual"), key);
    annual.latest().is_some().then_some(annual)
}

/// Share of the area's jobs held by workers 55 and older, by year, percent.
fn older_worker_share(ds: &Dataset) -> Option<Series> {
    let total = qwi_annual(ds, "emp")?;
    let older = derive::combine(
        &qwi_annual(ds, "age.A07")?,
        &qwi_annual(ds, "age.A08")?,
        "qwi.age.55plus",
        "Jobs held by workers 55 and older",
        "jobs",
        |a, b| a + b,
    );
    let share = derive::combine(
        &older,
        &total,
        "qwi.share.55plus",
        "Share of jobs held by workers 55 and older",
        "percent",
        |o, t| o / t * 100.0,
    );
    share.latest().is_some().then_some(share)
}

/// One measure for each of the eleven counties: the series `prefix.c<fips>`.
/// `None` unless every county has it, so nothing is built on a partial set.
fn by_county<'a>(ds: &'a Dataset, prefix: &str) -> Option<Vec<(&'static County, &'a Series)>> {
    COUNTIES
        .iter()
        .map(|county| ds.get(&format!("{prefix}.c{}", county.fips)).map(|s| (county, s)))
        .collect()
}

/// The eleven counties added together.
fn metro_sum(ds: &Dataset, prefix: &str, id: &str, title: &str) -> Option<Series> {
    let counties = by_county(ds, prefix)?;
    let parts: Vec<&Series> = counties.iter().map(|(_, s)| *s).collect();
    derive::sum_all(&parts, id, title)
}

/// `+2.1%` or `−0.4%`.
fn signed_percent(v: f64) -> String {
    let text = percent(v);
    if v > 0.0 && text != "0.0%" {
        format!("+{text}")
    } else {
        text
    }
}

/// A small count spelled out to open a sentence: `Ten`, `All eleven`.
fn count_word(n: usize) -> String {
    const WORDS: [&str; 11] = [
        "None", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten",
    ];
    match WORDS.get(n) {
        Some(word) => (*word).to_string(),
        None if n == COUNTIES.len() => "All eleven".to_string(),
        None => n.to_string(),
    }
}

/// `third quarter of 2026`, for a sentence.
fn quarter_words(p: Period) -> String {
    match p {
        Period::Quarter { year, quarter } => {
            let nth = ["first", "second", "third", "fourth"][usize::from(quarter.clamp(1, 4)) - 1];
            format!("{nth} quarter of {year}")
        }
        other => other.label(),
    }
}

/// Residents working or looking for work: the employed plus the unemployed.
fn labor_force(ds: &Dataset) -> Option<Series> {
    let employed = ds.get("res_emp.sa.msa37980")?;
    let unemployed = ds.get("res_unemp.sa.msa37980")?;
    Some(derive::combine(
        employed,
        unemployed,
        "labor_force.sa.msa37980",
        "Labor force",
        "persons",
        |e, u| e + u,
    ))
}

// --- Unemployment ---------------------------------------------------------

/// The metro unemployment rate to show, and whether it is seasonally
/// adjusted. Normally that is the adjusted series from the Philadelphia Fed
/// workbook. That workbook is a convenience file the Fed could stop
/// updating, so if it falls more than two months behind the unadjusted BLS
/// series, the unadjusted one is shown instead, and labelled as such.
fn metro_unemployment(ds: &Dataset) -> Option<(&Series, bool)> {
    let adjusted = ds.get("unemp_rate.sa.msa37980").filter(|s| s.latest().is_some());
    let unadjusted = ds.get("unemp_rate.nsa.msa37980").filter(|s| s.latest().is_some());
    match (adjusted, unadjusted) {
        (Some(a), Some(u)) => {
            let behind = a.data_through().map(|p| p.next().next()) < u.data_through();
            Some(if behind { (u, false) } else { (a, true) })
        }
        (Some(a), None) => Some((a, true)),
        (None, Some(u)) => Some((u, false)),
        (None, None) => None,
    }
}

const UNADJUSTED_NOTE: &str = "The seasonally adjusted figures this chart normally shows have stopped arriving, so it \
                               shows unadjusted ones. They rise and fall with the seasons and cannot be compared \
                               with the national rate.";

fn unemployment(ds: &Dataset) -> Result<Built> {
    let Some((metro, adjusted)) = metro_unemployment(ds) else {
        return Ok(None);
    };
    // The national rate is seasonally adjusted, so it is shown only beside
    // a metro rate that is too.
    let us = ds.get("unemp_rate.sa.us").filter(|_| adjusted);
    let Some((at, rate)) = metro.latest().and_then(|o| o.v.map(|v| (o.p, v))) else {
        return Ok(None);
    };

    let mut text = format!(
        "The metro area's unemployment rate was {} in {}",
        percent(rate),
        at.label()
    );
    if !adjusted {
        text.push_str(", not adjusted for the season");
    }
    if let Some(national) = us.and_then(|u| u.value_at(at)) {
        let relation = if rate < national {
            "below"
        } else if rate > national {
            "above"
        } else {
            "the same as"
        };
        text.push_str(&format!(", {relation} the national rate of {}", percent(national)));
    }
    text.push('.');
    if let Some((base_period, base, exact)) = derive::year_earlier(metro, at) {
        if exact {
            text.push_str(&format!(" A year earlier it was {}.", percent(base)));
        } else {
            text.push_str(&format!(" In {} it was {}.", base_period.label(), percent(base)));
        }
    }
    let mut intro = vec![text];

    let mut second = String::new();
    if let Some(us) = us
        && let Some((months, lower)) = streak(metro, us, at)
        && months >= 6
    {
        second.push_str(&format!(
            "It has been {} the national rate in each of the last {months} months for which both were published. ",
            if lower { "below" } else { "above" },
        ));
    }
    if let (Some(low), Some(high)) = (extreme(metro, false), extreme(metro, true))
        && let Some(first) = metro.obs.first()
    {
        second.push_str(&format!(
            "Since {} it has been as low as {} ({}) and as high as {} ({}).",
            first.p.year(),
            percent(low.1),
            low.0.label(),
            percent(high.1),
            high.0.label(),
        ));
    }
    if !second.is_empty() {
        intro.push(second.trim_end().to_string());
    }

    let mut lines = vec![Line {
        label: "Philadelphia metro area",
        slot: 1,
        series: metro,
    }];
    let mut behind: Vec<&Series> = vec![metro];
    if let Some(us) = us {
        lines.push(Line {
            label: "United States",
            slot: 0,
            series: us,
        });
        behind.push(us);
    }
    let mut note = format!("Shaded bands are U.S. recessions. {SKIPPED_MONTH_NOTE}");
    if !adjusted {
        note.push(' ');
        note.push_str(UNADJUSTED_NOTE);
    }

    let mut figures = Figures::default();
    figures.add(
        LineChart {
            id: "unemployment-rate",
            title: if us.is_some() {
                "Unemployment rate, metro area and United States".into()
            } else {
                "Unemployment rate, metro area".into()
            },
            subtitle: format!(
                "Percent of the labor force, {}, monthly",
                if adjusted {
                    "seasonally adjusted"
                } else {
                    "not seasonally adjusted"
                }
            ),
            lines,
            from: None,
            decimals: 1,
            prefix: "",
            suffix: "%",
            zero_line: false,
            recessions: true,
            markers: Vec::new(),
            note: Some(note),
            sources: sources(ds, &behind),
            wide: true,
        }
        .render()?,
    );

    if let Some(us) = us {
        let gap = derive::combine(
            metro,
            us,
            "unemp_gap.sa.msa37980",
            "Metro rate minus U.S. rate",
            "points",
            |m, u| m - u,
        );
        if gap.latest().is_some() {
            figures.add(
                LineChart {
                    id: "unemployment-gap",
                    title: "Metro area rate minus the U.S. rate".into(),
                    subtitle: "Percentage points. Below zero, the metro area's rate is the lower one".into(),
                    lines: vec![Line {
                        label: "Metro area minus United States",
                        slot: 1,
                        series: &gap,
                    }],
                    from: None,
                    decimals: 1,
                    prefix: "",
                    suffix: "",
                    zero_line: true,
                    recessions: true,
                    markers: Vec::new(),
                    note: Some("Calculated here from the two rates in the chart above.".into()),
                    sources: sources(ds, &[metro, us]),
                    wide: true,
                }
                .render()?,
            );
        }
    }

    Ok(Some((
        SectionView {
            id: "unemployment",
            title: "Unemployment",
            intro,
            figures: figures.views,
        },
        figures.files,
    )))
}

/// How many consecutive months, counting back from `at`, the metro rate has
/// been on the same side of the national rate, and whether that side is
/// below. Months where either rate is missing are passed over: they neither
/// count nor end the run.
fn streak(metro: &Series, us: &Series, at: Period) -> Option<(usize, bool)> {
    let mut side: Option<bool> = None;
    let mut months = 0;
    for o in metro.obs.iter().rev().filter(|o| o.p <= at) {
        let (Some(m), Some(u)) = (o.v, us.value_at(o.p)) else {
            continue;
        };
        if m == u {
            break;
        }
        let lower = m < u;
        match side {
            None => side = Some(lower),
            Some(s) if s != lower => break,
            Some(_) => {}
        }
        months += 1;
    }
    side.map(|lower| (months, lower))
}

/// The series' highest or lowest value and when it happened. For a tie, the
/// most recent occurrence.
fn extreme(series: &Series, highest: bool) -> Option<(Period, f64)> {
    let valued = series.obs.iter().filter_map(|o| o.v.map(|v| (o.p, v)));
    if highest {
        valued.max_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)))
    } else {
        valued.min_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
    }
}

// --- Jobs -----------------------------------------------------------------

fn jobs(ds: &Dataset) -> Result<Built> {
    let (Some(metro), Some(us)) = (ds.get("nonfarm.sa.msa37980"), ds.get("nonfarm.sa.us")) else {
        return Ok(None);
    };
    let Some((at, count)) = metro.latest().and_then(|o| o.v.map(|v| (o.p, v))) else {
        return Ok(None);
    };

    let mut text = format!(
        "Employers in the metro area had {} jobs on their payrolls in {}",
        millions(count * 1000.0),
        at.label()
    );
    if let Some(base) = metro.value_at(at.years_back(1)) {
        let change = (count - base) * 1000.0;
        let size = hundreds(change.abs());
        if size == "0" {
            text.push_str(", about the same as a year earlier");
        } else {
            text.push_str(&format!(
                ", {size} {} than a year earlier",
                if change > 0.0 { "more" } else { "fewer" }
            ));
            if let Some(pct) = derive::pct_change(base, count) {
                text.push_str(&format!(
                    ", a {} of {}",
                    if pct >= 0.0 { "gain" } else { "loss" },
                    percent(pct.abs())
                ));
            }
        }
    }
    text.push('.');
    let mut intro = vec![text];

    if let (Some(metro_then), Some(us_then), Some(us_now)) =
        (metro.value_at(PRE_PANDEMIC), us.value_at(PRE_PANDEMIC), us.value_at(at))
        && let (Some(metro_pct), Some(us_pct)) = (
            derive::pct_change(metro_then, count),
            derive::pct_change(us_then, us_now),
        )
    {
        intro.push(format!(
            "That is {} {} the level of February 2020, the last month before the pandemic. Across the United States, payrolls are {} {} it.",
            percent(metro_pct.abs()),
            side(metro_pct),
            percent(us_pct.abs()),
            side(us_pct),
        ));
    }

    let force = labor_force(ds);
    let employed = ds.get("res_emp.sa.msa37980");
    if let (Some(force), Some(employed)) = (&force, employed)
        && let Some((p, total)) = force.latest().and_then(|o| o.v.map(|v| (o.p, v)))
        && let Some(working) = employed.value_at(p)
    {
        intro.push(format!(
            "Counting people rather than jobs, {} of the area's residents were employed in {} and about {} were out of work and looking, a labor force of {}.",
            millions(working),
            p.label(),
            fmt::num(((total - working) / 1000.0).round() * 1000.0, 0),
            millions(total),
        ));
    }

    let mut figures = Figures::default();
    let indexed = (
        derive::index_to(metro, PRE_PANDEMIC, "nonfarm.index.msa37980", "Payroll jobs index"),
        derive::index_to(us, PRE_PANDEMIC, "nonfarm.index.us", "Payroll jobs index"),
    );
    if let (Some(metro_index), Some(us_index)) = &indexed {
        figures.add(
            LineChart {
                id: "jobs-index",
                title: "Payroll jobs, metro area and United States".into(),
                subtitle: "Index, February 2020 = 100, seasonally adjusted, monthly".into(),
                lines: vec![
                    Line {
                        label: "Philadelphia metro area",
                        slot: 1,
                        series: metro_index,
                    },
                    Line {
                        label: "United States",
                        slot: 0,
                        series: us_index,
                    },
                ],
                from: None,
                decimals: 1,
                prefix: "",
                suffix: "",
                zero_line: false,
                recessions: true,
                markers: vec![Marker {
                    period: PRE_PANDEMIC,
                    label: "February 2020".into(),
                }],
                note: Some(
                    "Each line is its own job count divided by its February 2020 count, so the two can be compared \
                     despite their difference in size. Shaded bands are U.S. recessions. The latest month is preliminary."
                        .into(),
                ),
                sources: sources(ds, &[metro, us]),
                wide: true,
            }
            .render()?,
        );
    }

    if let (Some(force), Some(employed)) = (&force, employed) {
        let to_millions =
            |s: &Series, id: &str, title: &str| derive::map(s, id, title, "millions of persons", |v| v / 1e6);
        let force_m = to_millions(force, "labor_force.millions", "Labor force");
        let employed_m = to_millions(employed, "res_emp.millions", "Employed residents");
        if force_m.latest().is_some() && employed_m.latest().is_some() {
            figures.add(
                LineChart {
                    id: "labor-force",
                    title: "Labor force and employed residents, metro area".into(),
                    subtitle: "Millions of residents, seasonally adjusted, monthly".into(),
                    lines: vec![
                        Line {
                            label: "Labor force",
                            slot: 1,
                            series: &force_m,
                        },
                        Line {
                            label: "Employed",
                            slot: 2,
                            series: &employed_m,
                        },
                    ],
                    from: None,
                    decimals: 2,
                    prefix: "",
                    suffix: "M",
                    zero_line: false,
                    recessions: true,
                    markers: Vec::new(),
                    note: Some(format!(
                        "The labor force is residents who are working or looking for work; the space between the lines \
                         is the unemployed. These count people by where they live, while payroll jobs are counted by \
                         where the job is. {SKIPPED_MONTH_NOTE}"
                    )),
                    sources: sources(ds, &[employed]),
                    wide: true,
                }
                .render()?,
            );
        }
    }

    if let Some(table) = jobs_by_county(ds) {
        figures.add_table(&table)?;
    }

    Ok(Some((
        SectionView {
            id: "jobs",
            title: "Jobs",
            intro,
            figures: figures.views,
        },
        figures.files,
    )))
}

// --- Industries -----------------------------------------------------------

struct Industry<'a> {
    name: &'static str,
    series: &'a Series,
    /// Thousands of jobs in the latest month.
    now: f64,
}

fn industries(ds: &Dataset) -> Result<Built> {
    let Some(total) = ds.get("nonfarm.nsa.msa37980") else {
        return Ok(None);
    };
    let Some((at, total_now)) = total.latest().and_then(|o| o.v.map(|v| (o.p, v))) else {
        return Ok(None);
    };
    // Every group must have the latest month, or the comparison is lopsided.
    let mut groups: Vec<Industry<'_>> = Vec::new();
    for (key, name) in INDUSTRIES {
        let Some(series) = ds.get(&format!("jobs.{key}.nsa.msa37980")) else {
            return Ok(None);
        };
        let Some(now) = series.value_at(at) else {
            return Ok(None);
        };
        groups.push(Industry { name, series, now });
    }

    let mut intro = Vec::new();
    let mut figures = Figures::default();
    let all_sources = sources(ds, &[total]);
    let combined_note = "Mining, logging and construction are published as one group for this area.";

    // Change over the year: the same month a year apart, so the seasonal
    // pattern in unadjusted data cancels out.
    let year_ago = at.years_back(1);
    let changes: Option<Vec<(&'static str, f64)>> = groups
        .iter()
        .map(|g| {
            g.series
                .value_at(year_ago)
                .map(|then| (g.name, (g.now - then) * 1000.0))
        })
        .collect();
    if let Some(mut changes) = changes {
        changes.sort_by(|a, b| b.1.total_cmp(&a.1));
        let (top, bottom) = (changes[0], changes[changes.len() - 1]);
        let mut text = format!("Over the year to {}, ", at.label());
        if top.1 > 0.0 {
            text.push_str(&format!(
                "{} added the most jobs ({})",
                lower_first(top.0),
                signed_count(top.1)
            ));
            if bottom.1 < 0.0 {
                text.push_str(&format!(
                    " and {} lost the most ({}).",
                    lower_first(bottom.0),
                    signed_count(bottom.1)
                ));
            } else {
                text.push_str(", and none of the ten industry groups lost jobs.");
            }
        } else {
            text.push_str(&format!(
                "none of the ten industry groups added jobs; {} lost the most ({}).",
                lower_first(bottom.0),
                signed_count(bottom.1)
            ));
        }
        intro.push(text);

        figures.add(
            BarChart {
                id: "industry-change",
                title: format!("Change in jobs by industry, {} to {}", year_ago.label(), at.label()),
                subtitle: "Jobs gained or lost, not seasonally adjusted".into(),
                category_label: "Industry",
                categories: changes.iter().map(|c| c.0.to_string()).collect(),
                groups: vec![BarGroup {
                    label: "Change in jobs",
                    tone: Tone::Signed,
                    values: changes.iter().map(|c| Some((c.1 / 100.0).round() * 100.0)).collect(),
                }],
                decimals: 0,
                prefix: "",
                suffix: "",
                show_sign: true,
                note: Some(format!(
                    "Comparing the same month a year apart keeps seasonal swings out of the picture. {combined_note} \
                     The latest month is preliminary."
                )),
                sources: all_sources.clone(),
                wide: false,
            }
            .render()?,
        );
    }

    // Share of all jobs, then and now, again in the same calendar month.
    let first_year = total.obs.first().map(|o| o.p.year());
    let then = first_year.map(|y| at.years_back(at.year() - y));
    if let Some(then) = then
        && then < at
        && let Some(total_then) = total.value_at(then)
    {
        let shares: Option<Vec<(&'static str, f64, f64)>> = groups
            .iter()
            .map(|g| {
                g.series
                    .value_at(then)
                    .map(|v| (g.name, v / total_then * 100.0, g.now / total_now * 100.0))
            })
            .collect();
        if let Some(mut shares) = shares {
            shares.sort_by(|a, b| b.2.total_cmp(&a.2));
            let pick = |name: &str| shares.iter().find(|s| s.0 == name).copied();
            if let (Some(health), Some(factory)) = (pick("Private education and health"), pick("Manufacturing")) {
                intro.push(format!(
                    "Private education and health services provide {} of the area's jobs, compared with {} in {}. Manufacturing's share went from {} to {} over the same years.",
                    percent(health.2),
                    percent(health.1),
                    then.label(),
                    percent(factory.1),
                    percent(factory.2),
                ));
            }
            let then_label = then.label();
            let now_label = at.label();
            figures.add(
                BarChart {
                    id: "industry-share",
                    title: format!("Share of all jobs by industry, {then_label} and {now_label}"),
                    subtitle: "Percent of nonfarm payroll jobs, not seasonally adjusted".into(),
                    category_label: "Industry",
                    categories: shares.iter().map(|s| s.0.to_string()).collect(),
                    groups: vec![
                        BarGroup {
                            label: &then_label,
                            tone: Tone::Earlier,
                            values: shares.iter().map(|s| Some(round1(s.1))).collect(),
                        },
                        BarGroup {
                            label: &now_label,
                            tone: Tone::Later,
                            values: shares.iter().map(|s| Some(round1(s.2))).collect(),
                        },
                    ],
                    decimals: 1,
                    prefix: "",
                    suffix: "%",
                    show_sign: false,
                    note: Some(combined_note.to_string()),
                    sources: all_sources.clone(),
                    wide: false,
                }
                .render()?,
            );
        }
    }

    // Manufacturing over the long run, as calendar-year averages.
    if let Some(factory) = groups.iter().find(|g| g.name == "Manufacturing") {
        let annual = derive::annual_average(
            factory.series,
            "jobs.mfg.annual.msa37980",
            "Manufacturing jobs, annual average",
        );
        if let (Some(first), Some(last)) = (annual.obs.first(), annual.latest())
            && let (Some(first_v), Some(last_v)) = (first.v, last.v)
            && first.p < last.p
        {
            intro.push(format!(
                "Manufacturers in the area employed an average of {} people in {}, compared with {} in {}.",
                hundreds(last_v * 1000.0),
                last.p.label(),
                hundreds(first_v * 1000.0),
                first.p.label(),
            ));
            figures.add(
                LineChart {
                    id: "manufacturing-jobs",
                    title: "Manufacturing jobs, metro area".into(),
                    subtitle: "Thousands of jobs, average of the twelve months of each year".into(),
                    lines: vec![Line {
                        label: "Manufacturing jobs",
                        slot: 1,
                        series: &annual,
                    }],
                    from: None,
                    decimals: 1,
                    prefix: "",
                    suffix: "",
                    zero_line: false,
                    recessions: false,
                    markers: Vec::new(),
                    note: Some(
                        "Averaged here from the monthly figures; a year appears once all twelve of its months are published."
                            .into(),
                    ),
                    sources: sources(ds, &[factory.series]),
                    wide: true,
                }
                .render()?,
            );
        }
    }

    if let Some((table_intro, table)) = spotlight(ds) {
        intro.push(table_intro);
        figures.add_table(&table)?;
    }

    if figures.views.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        SectionView {
            id: "industries",
            title: "Industries",
            intro,
            figures: figures.views,
        },
        figures.files,
    )))
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// `+12,300` or `−1,200`: a change in a count, rounded to the hundred.
fn signed_count(change: f64) -> String {
    let size = hundreds(change.abs());
    if size == "0" {
        size
    } else if change > 0.0 {
        format!("+{size}")
    } else {
        format!("\u{2212}{size}")
    }
}

/// An industry name as it reads in the middle of a sentence.
fn lower_first(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

// --- Industry spotlight ---------------------------------------------------

/// One industry's private-sector totals across the counties, for one year.
struct IndustryTotals {
    establishments: f64,
    /// Jobs in the counties where BLS published them.
    jobs: f64,
    wages: f64,
    /// How many of the eleven counties those jobs come from.
    counted: usize,
}

/// Totals for an industry in `year`. Establishments are published for every
/// county; jobs and wages only where no single employer could be identified.
fn industry_totals(ds: &Dataset, key: &str, year: Period) -> Option<IndustryTotals> {
    let estabs = by_county(ds, &format!("qcew.{key}.estabs"))?;
    let jobs = by_county(ds, &format!("qcew.{key}.jobs"))?;
    let wages = by_county(ds, &format!("qcew.{key}.wages"))?;
    let mut totals = IndustryTotals {
        establishments: 0.0,
        jobs: 0.0,
        wages: 0.0,
        counted: 0,
    };
    for ((_, e), ((_, j), (_, w))) in estabs.iter().zip(jobs.iter().zip(&wages)) {
        totals.establishments += e.value_at(year)?;
        if let (Some(j), Some(w)) = (j.value_at(year), w.value_at(year)) {
            totals.jobs += j;
            totals.wages += w;
            totals.counted += 1;
        }
    }
    Some(totals)
}

/// Percent change in an industry's jobs between two years, counting only
/// the counties published in both. What is withheld changes from year to
/// year, so comparing two years' totals directly would mix real change with
/// counties dropping in and out.
fn matched_job_change(ds: &Dataset, key: &str, from: Period, to: Period) -> Option<(f64, usize)> {
    let jobs = by_county(ds, &format!("qcew.{key}.jobs"))?;
    let (mut then, mut now, mut matched) = (0.0, 0.0, 0);
    for (_, series) in &jobs {
        if let (Some(a), Some(b)) = (series.value_at(from), series.value_at(to)) {
            then += a;
            now += b;
            matched += 1;
        }
    }
    Some((derive::pct_change(then, now)?, matched))
}

/// The table of the region's hospitals, universities and life sciences.
fn spotlight(ds: &Dataset) -> Option<(String, TableFigure<'static>)> {
    let probe = ds.get(&format!(
        "qcew.{}.estabs.c{}",
        qcew::INDUSTRIES[0].key,
        COUNTIES[0].fips
    ))?;
    let year = probe.data_through()?;
    let first = probe.obs.first()?.p;
    let total_counties = COUNTIES.len();

    let mut rows = Vec::new();
    let mut headline: Vec<(&'static str, f64)> = Vec::new();
    for industry in &qcew::INDUSTRIES {
        let totals = industry_totals(ds, industry.key, year)?;
        let pay = if totals.jobs > 0.0 {
            let dollars = (totals.wages / totals.jobs / 100.0).round() * 100.0;
            Cell::number(format!("${}", fmt::num(dollars, 0)), dollars)
        } else {
            Cell::missing("withheld")
        };
        let change = match matched_job_change(ds, industry.key, first, year) {
            Some((pct, _)) if first < year => Cell::percent(pct, true),
            _ => Cell::missing("n/a"),
        };
        headline.push((industry.name, totals.jobs));
        rows.push(vec![
            Cell::text(industry.name),
            Cell::count(totals.establishments),
            Cell::count((totals.jobs / 100.0).round() * 100.0),
            Cell::number(format!("{} of {total_counties}", totals.counted), totals.counted as f64),
            pay,
            change,
        ]);
    }

    let pick = |name: &str| headline.iter().find(|h| h.0 == name).map(|h| h.1);
    let intro = format!(
        "A separate count of private employers puts at least {} people in the area's hospitals and at least {} in its colleges and universities in {}; \"at least\" because the figure is withheld for some counties.",
        hundreds(pick("Hospitals")?),
        hundreds(pick("Colleges and universities")?),
        year.label(),
    );

    let change_heading: &'static str = Box::leak(format!("Change in jobs since {}", first.label()).into_boxed_str());
    let table = TableFigure {
        id: "industry-spotlight",
        title: format!("Hospitals, universities and life sciences, {}", year.label()),
        subtitle: "Private employers in the eleven counties, annual averages".into(),
        columns: vec![
            "Industry",
            "Establishments",
            "Jobs",
            "Counties counted",
            "Average annual pay",
            change_heading,
        ],
        rows,
        total: None,
        note: Some(format!(
            "Where one or two employers dominate an industry in a county, the Bureau of Labor Statistics withholds that \
             county's jobs and wages so that no employer can be identified. Jobs and pay here are for the counties counted, \
             so they understate the area; establishments are published for all {total_counties}. The change since {} \
             compares only counties published in both years. Public hospitals and universities are not included.",
            first.label()
        )),
        sources: by_county(ds, &format!("qcew.{}.estabs", qcew::INDUSTRIES[0].key))
            .map(|c| sources(ds, &[c[0].1]))
            .unwrap_or_default(),
        wide: true,
    };
    Some((intro, table))
}

// --- Output ---------------------------------------------------------------

/// The year the chained-dollar figures are priced in, read from the unit
/// the publisher gives, so a re-basing is picked up without a code change.
fn chained_year(unit: &str) -> Option<&str> {
    unit.split_whitespace()
        .find(|w| w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit()))
}

fn billions(thousands: f64) -> String {
    format!("${} billion", fmt::num(thousands / 1e6, 1))
}

fn output(ds: &Dataset) -> Result<Built> {
    let (Some(real_by), Some(current_by)) = (by_county(ds, "gdp.real"), by_county(ds, "gdp.current")) else {
        return Ok(None);
    };
    let (Some(real), Some(current)) = (
        metro_sum(ds, "gdp.real", "gdp.real.msa37980", "Real gross domestic product"),
        metro_sum(ds, "gdp.current", "gdp.current.msa37980", "Gross domestic product"),
    ) else {
        return Ok(None);
    };
    let Some((at, level)) = current.latest().and_then(|o| o.v.map(|v| (o.p, v))) else {
        return Ok(None);
    };
    let before = at.years_back(1);
    let growth = |s: &Series| derive::pct_change(s.value_at(before)?, s.value_at(at)?);
    let dollars_of = chained_year(&real_by[0].1.unit).unwrap_or("constant");

    let mut text = format!(
        "The area's eleven counties produced {} of goods and services in {}.",
        billions(level),
        at.label()
    );
    if let Some(g) = growth(&real) {
        text.push_str(&format!(
            " Adjusted for inflation, that was {} {} than in {}",
            percent(g.abs()),
            if g >= 0.0 { "more" } else { "less" },
            before.label()
        ));
        match ds.get("gdp.real.us").and_then(growth) {
            Some(us) => text.push_str(&format!(
                "; the national economy {} {} over the same year.",
                if us >= 0.0 { "grew" } else { "shrank" },
                percent(us.abs())
            )),
            None => text.push('.'),
        }
    }
    let mut intro = vec![text];

    // Shares of the current-dollar total, largest first.
    let mut shares: Vec<(&County, f64)> = current_by
        .iter()
        .filter_map(|(c, s)| Some((*c, s.value_at(at)? / level * 100.0)))
        .collect();
    shares.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut second = String::new();
    if let Some(first_obs) = real.obs.iter().find(|o| o.v.is_some())
        && let (Some(then), Some(now)) = (first_obs.v, real.value_at(at))
        && let Some(rate) = derive::annual_growth(then, now, at.year() - first_obs.p.year())
    {
        second.push_str(&format!(
            "Since {} the area's inflation-adjusted output has grown by an average of {} a year. ",
            first_obs.p.label(),
            percent(rate)
        ));
    }
    if shares.len() >= 2 {
        second.push_str(&format!(
            "{} County produces the largest share, {}, followed by {} County with {}.",
            shares[0].0.name,
            percent(shares[0].1),
            shares[1].0.name,
            percent(shares[1].1)
        ));
    }
    if !second.is_empty() {
        intro.push(second.trim_end().to_string());
    }

    let additive_note = "The metro figure is the sum of its eleven counties, because the Bureau of Economic Analysis \
                         no longer publishes one for metropolitan areas. Inflation-adjusted county figures are not \
                         strictly additive, so the inflation-adjusted total is a close approximation rather than an \
                         official figure.";

    let mut figures = Figures::default();
    let real_billions = derive::map(&real, "gdp.real.billions", "Real GDP", "billions of dollars", |v| {
        v / 1e6
    });
    figures.add(
        LineChart {
            id: "real-gdp",
            title: "Real gross domestic product, metro area".into(),
            subtitle: format!("Billions of chained {dollars_of} dollars, annual"),
            lines: vec![Line {
                label: "Real GDP",
                slot: 1,
                series: &real_billions,
            }],
            from: None,
            decimals: 1,
            prefix: "$",
            suffix: "B",
            zero_line: false,
            recessions: false,
            markers: Vec::new(),
            note: Some(additive_note.to_string()),
            sources: sources(ds, &[real_by[0].1]),
            wide: true,
        }
        .render()?,
    );

    // By county: size, share, and growth over one year and since 2020.
    let since = Period::Year(2020);
    let growth_since =
        |s: &Series| derive::annual_growth(s.value_at(since)?, s.value_at(at)?, at.year() - since.year());
    let opt_pct = |v: Option<f64>| v.map_or_else(|| Cell::missing("n/a"), |v| Cell::percent(v, true));
    let gdp_cell = |thousands: f64| {
        Cell::number(
            format!("${}B", fmt::num(thousands / 1e6, 1)),
            (thousands / 1e5).round() / 10.0,
        )
    };
    let mut rows = Vec::new();
    for (county, share) in &shares {
        let cur = current_by.iter().find(|(c, _)| c.fips == county.fips).map(|(_, s)| *s);
        let rl = real_by.iter().find(|(c, _)| c.fips == county.fips).map(|(_, s)| *s);
        let (Some(cur), Some(rl)) = (cur, rl) else { continue };
        let Some(value) = cur.value_at(at) else { continue };
        rows.push(vec![
            Cell::text(county.label()),
            gdp_cell(value),
            Cell::Share(*share),
            opt_pct(growth(rl)),
            opt_pct(growth_since(rl)),
        ]);
    }
    if !rows.is_empty() {
        let one_year: &'static str =
            Box::leak(format!("Real growth, {} to {}", before.label(), at.label()).into_boxed_str());
        figures.add_table(&TableFigure {
            id: "gdp-by-county",
            title: format!("Gross domestic product by county, {}", at.label()),
            subtitle: "Current dollars; growth is adjusted for inflation".into(),
            columns: vec![
                "County",
                "GDP",
                "Share of the area",
                one_year,
                "Real growth per year since 2020",
            ],
            rows,
            total: Some(vec![
                Cell::text("All eleven counties"),
                gdp_cell(level),
                Cell::Share(100.0),
                opt_pct(growth(&real)),
                opt_pct(growth_since(&real)),
            ]),
            note: Some("Growth for all eleven counties is calculated from the summed county figures.".into()),
            sources: sources(ds, &[current_by[0].1]),
            wide: true,
        })?;
    }

    Ok(Some((
        SectionView {
            id: "output",
            title: "Output",
            intro,
            figures: figures.views,
        },
        figures.files,
    )))
}

// --- People ---------------------------------------------------------------

/// A county's total for one measure over every year on file.
fn total_of(series: &Series) -> f64 {
    series.obs.iter().filter_map(|o| o.v).sum()
}

fn people(ds: &Dataset) -> Result<Built> {
    let (Some(pop_by), Some(base_by), Some(natural_by), Some(intl_by), Some(domestic_by)) = (
        by_county(ds, "pop"),
        by_county(ds, "pop.base"),
        by_county(ds, "pop.natural"),
        by_county(ds, "pop.intl"),
        by_county(ds, "pop.domestic"),
    ) else {
        return Ok(None);
    };
    let Some(pop) = metro_sum(ds, "pop", "pop.msa37980", "Resident population") else {
        return Ok(None);
    };
    let Some((at, now)) = pop.latest().and_then(|o| o.v.map(|v| (o.p, v))) else {
        return Ok(None);
    };
    let base: f64 = base_by.iter().map(|(_, s)| total_of(s)).sum();
    let base_year = base_by[0].1.obs.first().map_or(2020, |o| o.p.year());
    let sum_over = |parts: &[(&County, &Series)]| -> f64 { parts.iter().map(|(_, s)| total_of(s)).sum() };
    let (natural, intl, domestic) = (sum_over(&natural_by), sum_over(&intl_by), sum_over(&domestic_by));
    let change = now - base;

    let mut text = format!(
        "About {} people lived in the eleven counties on July 1, {}",
        millions(now),
        at.label()
    );
    if let Some(pct) = derive::pct_change(base, now) {
        let size = hundreds(change.abs());
        if size == "0" {
            text.push_str(&format!(", about as many as on April 1, {base_year}."));
        } else {
            text.push_str(&format!(
                ", {size} {} than on April 1, {base_year} ({}).",
                if change > 0.0 { "more" } else { "fewer" },
                signed_percent(pct)
            ));
        }
    } else {
        text.push('.');
    }
    let mut intro = vec![text];

    intro.push(format!(
        "Over that time {} by {}. Migration from abroad {} a net {} residents, and moves to and from the rest of the country {} a net {}.",
        if natural >= 0.0 {
            "births outnumbered deaths"
        } else {
            "deaths outnumbered births"
        },
        hundreds(natural.abs()),
        if intl >= 0.0 { "added" } else { "took away" },
        hundreds(intl.abs()),
        if domestic >= 0.0 { "added" } else { "took away" },
        hundreds(domestic.abs()),
    ));

    // Each county's change since the base, as a percent.
    let mut changes: Vec<(&County, f64)> = pop_by
        .iter()
        .zip(&base_by)
        .filter_map(|((county, p), (_, b))| Some((*county, derive::pct_change(total_of(b), p.value_at(at)?)?)))
        .collect();
    changes.sort_by(|a, b| b.1.total_cmp(&a.1));
    if let (Some(top), Some(bottom)) = (changes.first(), changes.last()) {
        let grew = changes.iter().filter(|c| c.1 > 0.0).count();
        let who = if grew == COUNTIES.len() {
            "All eleven counties".to_string()
        } else {
            format!("{} of the eleven counties", count_word(grew))
        };
        let mut third = format!(
            "{who} have more residents than in {base_year}. {} County grew fastest ({})",
            top.0.name,
            signed_percent(top.1)
        );
        if bottom.1 < 0.0 {
            third.push_str(&format!(
                "; {} County lost the largest share ({}).",
                bottom.0.name,
                signed_percent(bottom.1)
            ));
        } else {
            third.push('.');
        }
        intro.push(third);
    }

    let mut figures = Figures::default();
    let pop_millions = derive::map(&pop, "pop.millions", "Population", "millions of persons", |v| v / 1e6);
    figures.add(
        LineChart {
            id: "population",
            title: "Population, metro area".into(),
            subtitle: "Millions of residents on July 1 of each year".into(),
            lines: vec![Line {
                label: "Population",
                slot: 1,
                series: &pop_millions,
            }],
            from: None,
            decimals: 2,
            prefix: "",
            suffix: "M",
            zero_line: false,
            recessions: false,
            markers: Vec::new(),
            note: Some(
                "Estimates are revised each year, so earlier years can differ from what was first published.".into(),
            ),
            sources: sources(ds, &[pop_by[0].1]),
            wide: false,
        }
        .render()?,
    );

    // Components by year. The base year's figures cover only April to June,
    // so the chart starts with the first full year.
    let years: Vec<Period> = pop
        .obs
        .iter()
        .map(|o| o.p)
        .filter(|p| p.year() > base_year && *p <= at)
        .collect();
    let yearly = |parts: &[(&County, &Series)]| -> Vec<Option<f64>> {
        years
            .iter()
            .map(|&y| parts.iter().map(|(_, s)| s.value_at(y)).sum::<Option<f64>>())
            .collect()
    };
    if !years.is_empty() {
        figures.add(
            ColumnChart {
                id: "population-change",
                title: "Why the population is changing, metro area".into(),
                subtitle: "People added or lost in the year to July 1".into(),
                periods: years.clone(),
                layers: vec![
                    Layer {
                        label: "Births minus deaths",
                        slot: 1,
                        values: yearly(&natural_by),
                    },
                    Layer {
                        label: "Net migration from abroad",
                        slot: 2,
                        values: yearly(&intl_by),
                    },
                    Layer {
                        label: "Net migration within the U.S.",
                        slot: 3,
                        values: yearly(&domestic_by),
                    },
                ],
                total_label: Some("All three together"),
                decimals: 0,
                prefix: "",
                suffix: "",
                show_sign: true,
                note: Some(
                    "A layer below zero is a loss. The three do not add up exactly to the change in population: \
                     the estimates include a small unexplained residual."
                        .into(),
                ),
                sources: sources(ds, &[natural_by[0].1]),
                wide: false,
            }
            .render()?,
        );
    }

    let mut rows: Vec<(f64, Vec<Cell>)> = Vec::new();
    for (i, (county, p)) in pop_by.iter().enumerate() {
        let Some(value) = p.value_at(at) else { continue };
        let county_base = total_of(base_by[i].1);
        rows.push((
            value,
            vec![
                Cell::text(county.label()),
                Cell::count(value),
                Cell::Share(value / now * 100.0),
                Cell::change(value - county_base),
                derive::pct_change(county_base, value).map_or_else(|| Cell::missing("n/a"), |v| Cell::percent(v, true)),
                Cell::change(total_of(natural_by[i].1)),
                Cell::change(total_of(intl_by[i].1)),
                Cell::change(total_of(domestic_by[i].1)),
            ],
        ));
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    if !rows.is_empty() {
        let pop_heading: &'static str = Box::leak(format!("Population, {}", at.label()).into_boxed_str());
        let change_heading: &'static str = Box::leak(format!("Change since {base_year}").into_boxed_str());
        figures.add_table(&TableFigure {
            id: "population-by-county",
            title: format!("Population and its change by county, April {base_year} to July {}", at.label()),
            subtitle: "Residents, and the parts of the change over the whole span".into(),
            columns: vec![
                "County",
                pop_heading,
                "Share of the area",
                change_heading,
                "Percent change",
                "Births minus deaths",
                "Net migration from abroad",
                "Net migration within the U.S.",
            ],
            rows: rows.into_iter().map(|r| r.1).collect(),
            total: Some(vec![
                Cell::text("All eleven counties"),
                Cell::count(now),
                Cell::Share(100.0),
                Cell::change(change),
                derive::pct_change(base, now).map_or_else(|| Cell::missing("n/a"), |v| Cell::percent(v, true)),
                Cell::change(natural),
                Cell::change(intl),
                Cell::change(domestic),
            ]),
            note: Some(
                "A move from one of these counties to another counts as migration for both counties and cancels out in the total."
                    .into(),
            ),
            sources: sources(ds, &[pop_by[0].1]),
            wide: true,
        })?;
    }

    Ok(Some((
        SectionView {
            id: "people",
            title: "People",
            intro,
            figures: figures.views,
        },
        figures.files,
    )))
}

// --- Housing --------------------------------------------------------------

fn housing(ds: &Dataset) -> Result<Built> {
    let mut intro = Vec::new();
    let mut figures = Figures::default();

    if let (Some(metro), Some(us)) = (ds.get("hpi.po.nsa.msa37980"), ds.get("hpi.po.nsa.us"))
        && let Some((at, index)) = metro.latest().and_then(|o| o.v.map(|v| (o.p, v)))
    {
        let over_year = |s: &Series| derive::pct_change(s.value_at(at.years_back(1))?, s.value_at(at)?);
        if let Some(change) = over_year(metro) {
            let mut text = format!(
                "House prices in the metro area were {} {} in the {} than a year earlier, by the Federal Housing Finance Agency's purchase-only index.",
                percent(change.abs()),
                if change >= 0.0 { "higher" } else { "lower" },
                quarter_words(at)
            );
            if let Some(national) = over_year(us) {
                text.push_str(&format!(" Nationally the change was {}.", signed_percent(national)));
            }
            intro.push(text);
        }
        if let (Some(first), Some(us_now)) = (metro.obs.first(), us.value_at(at))
            && let (Some(start), Some(us_start)) = (first.v, us.value_at(first.p))
            && start > 0.0
            && us_start > 0.0
        {
            intro.push(format!(
                "Prices here are {} times what they were in the {}; nationally they are {} times.",
                fmt::num(index / start, 1),
                quarter_words(first.p),
                fmt::num(us_now / us_start, 1)
            ));
        }

        figures.add(
            LineChart {
                id: "house-prices",
                title: "House prices, metro area and United States".into(),
                subtitle: "Purchase-only index, first quarter of 1991 = 100, not seasonally adjusted, quarterly".into(),
                lines: vec![
                    Line {
                        label: "Philadelphia metro area",
                        slot: 1,
                        series: metro,
                    },
                    Line {
                        label: "United States",
                        slot: 0,
                        series: us,
                    },
                ],
                from: None,
                decimals: 1,
                prefix: "",
                suffix: "",
                zero_line: false,
                recessions: true,
                markers: Vec::new(),
                note: Some(
                    "The index follows repeat sales of the same houses bought with mortgages that Fannie Mae or \
                     Freddie Mac acquired. Shaded bands are U.S. recessions."
                        .into(),
                ),
                sources: sources(ds, &[metro]),
                wide: true,
            }
            .render()?,
        );

        let metro_change = derive::change_over_year(metro, "hpi.yoy.msa37980", "House prices, change over the year");
        let us_change = derive::change_over_year(us, "hpi.yoy.us", "House prices, change over the year");
        if metro_change.latest().is_some() && us_change.latest().is_some() {
            figures.add(
                LineChart {
                    id: "house-price-change",
                    title: "Change in house prices over the year".into(),
                    subtitle: "Percent change from the same quarter a year earlier".into(),
                    lines: vec![
                        Line {
                            label: "Philadelphia metro area",
                            slot: 1,
                            series: &metro_change,
                        },
                        Line {
                            label: "United States",
                            slot: 0,
                            series: &us_change,
                        },
                    ],
                    from: None,
                    decimals: 1,
                    prefix: "",
                    suffix: "%",
                    zero_line: true,
                    recessions: true,
                    markers: Vec::new(),
                    note: Some("Calculated here from the index in the chart above.".into()),
                    sources: sources(ds, &[metro]),
                    wide: true,
                }
                .render()?,
            );
        }
    }

    if let (Some(single_by), Some(multi_by)) = (by_county(ds, "permits.single"), by_county(ds, "permits.multi"))
        && let (Some(single), Some(multi)) = (
            metro_sum(ds, "permits.single", "permits.single.msa37980", "Single-family"),
            metro_sum(ds, "permits.multi", "permits.multi.msa37980", "Multi-unit"),
        )
        && let Some(at) = single.data_through()
        && let (Some(houses), Some(flats)) = (single.value_at(at), multi.value_at(at))
    {
        let total = houses + flats;
        let mut text = format!(
            "Permits were issued for {} homes in the eleven counties in {}",
            fmt::num(total, 0),
            at.label()
        );
        let before = at.years_back(1);
        if let (Some(h), Some(f)) = (single.value_at(before), multi.value_at(before)) {
            let earlier = h + f;
            text.push_str(&format!(
                ", {} the {} of {}",
                if total > earlier {
                    "up from"
                } else if total < earlier {
                    "down from"
                } else {
                    "the same as"
                },
                fmt::num(earlier, 0),
                before.label()
            ));
        }
        text.push('.');
        if total > 0.0 {
            text.push_str(&format!(
                " {} of them were in buildings of two or more units.",
                percent(flats / total * 100.0)
            ));
        }
        intro.push(text);

        let periods: Vec<Period> = single.obs.iter().map(|o| o.p).filter(|p| *p <= at).collect();

        // A year far above the rest looks like a mistake unless the chart
        // says what it is, so name the county behind it.
        let yearly: Vec<(Period, f64)> = periods
            .iter()
            .filter_map(|&p| Some((p, single.value_at(p)? + multi.value_at(p)?)))
            .collect();
        let mut spike_note = String::new();
        if let Some(&(peak_year, peak)) = yearly.iter().max_by(|a, b| a.1.total_cmp(&b.1)) {
            let mut sorted: Vec<f64> = yearly.iter().map(|y| y.1).collect();
            sorted.sort_by(f64::total_cmp);
            let median = sorted[sorted.len() / 2];
            let leader = single_by
                .iter()
                .zip(&multi_by)
                .filter_map(|((county, s), (_, m))| Some((*county, s.value_at(peak_year)? + m.value_at(peak_year)?)))
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((county, units)) = leader
                && peak > median * 1.75
            {
                spike_note = format!(
                    " The {} peak is not an error: {} County alone accounts for {} of that year's {} homes.",
                    peak_year.label(),
                    county.name,
                    fmt::num(units, 0),
                    fmt::num(peak, 0)
                );
            }
        }

        figures.add(
            ColumnChart {
                id: "housing-permits",
                title: "Housing units authorized by building permits, metro area".into(),
                subtitle: "Homes per year, by the kind of building".into(),
                layers: vec![
                    Layer {
                        label: "Single-family houses",
                        slot: 1,
                        values: periods.iter().map(|&p| single.value_at(p)).collect(),
                    },
                    Layer {
                        label: "In buildings of two or more units",
                        slot: 2,
                        values: periods.iter().map(|&p| multi.value_at(p)).collect(),
                    },
                ],
                periods,
                total_label: None,
                decimals: 0,
                prefix: "",
                suffix: "",
                show_sign: false,
                note: Some(format!(
                    "A permit authorizes construction; not every permitted home is built, and those that are take \
                     a year or more to finish. Figures include the Census Bureau's estimates for permit offices \
                     that did not report.{spike_note}"
                )),
                sources: sources(ds, &[single_by[0].1]),
                wide: true,
            }
            .render()?,
        );

        let mut rows: Vec<(f64, Vec<Cell>)> = Vec::new();
        for ((county, s), (_, m)) in single_by.iter().zip(&multi_by) {
            let (Some(h), Some(f)) = (s.value_at(at), m.value_at(at)) else {
                continue;
            };
            rows.push((
                h + f,
                vec![
                    Cell::text(county.label()),
                    Cell::count(h + f),
                    Cell::count(h),
                    Cell::count(f),
                    Cell::Share(if total > 0.0 { (h + f) / total * 100.0 } else { 0.0 }),
                ],
            ));
        }
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        if !rows.is_empty() {
            figures.add_table(&TableFigure {
                id: "permits-by-county",
                title: format!("Housing units authorized by county, {}", at.label()),
                subtitle: "Homes for which building permits were issued".into(),
                columns: vec![
                    "County",
                    "All homes",
                    "Single-family houses",
                    "In buildings of two or more units",
                    "Share of the area",
                ],
                rows: rows.into_iter().map(|r| r.1).collect(),
                total: Some(vec![
                    Cell::text("All eleven counties"),
                    Cell::count(total),
                    Cell::count(houses),
                    Cell::count(flats),
                    Cell::Share(100.0),
                ]),
                note: None,
                sources: sources(ds, &[single_by[0].1]),
                wide: true,
            })?;
        }
    }

    if figures.views.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        SectionView {
            id: "housing",
            title: "Housing",
            intro,
            figures: figures.views,
        },
        figures.files,
    )))
}

// --- Jobs by county and the workforce (QWI) --------------------------------

const QWI_NOTE: &str = "These figures count jobs, not people: someone with two jobs is counted twice. They cover \
                        employers in the unemployment insurance system, with state and local government, and leave \
                        out federal jobs and the self-employed. A job is counted in the county where the work is.";

/// The year the workforce comparisons start from: the first with every
/// county on file is 1999, and 2000 is the round number after it.
const WORKFORCE_BASE: Period = Period::Year(2000);

fn jobs_by_county(ds: &Dataset) -> Option<TableFigure<'static>> {
    let counties = by_county(ds, "qwi.emp")?;
    let annual: Vec<(&County, Series)> = counties
        .iter()
        .map(|(county, s)| (*county, derive::annual_average(s, "qwi.emp.annual", "Jobs")))
        .collect();
    let total = qwi_annual(ds, "emp")?;
    let at = total.data_through()?;
    let all = total.value_at(at)?;
    let before = Period::Year(2019);
    let change = |s: &Series, from: Period| derive::pct_change(s.value_at(from)?, s.value_at(at)?);
    let cell = |v: Option<f64>| v.map_or_else(|| Cell::missing("n/a"), |v| Cell::percent(v, true));

    let mut rows: Vec<(f64, Vec<Cell>)> = annual
        .iter()
        .filter_map(|(county, s)| {
            let jobs = s.value_at(at)?;
            Some((
                jobs,
                vec![
                    Cell::text(county.label()),
                    Cell::count((jobs / 100.0).round() * 100.0),
                    Cell::Share(jobs / all * 100.0),
                    cell(change(s, WORKFORCE_BASE)),
                    cell(change(s, before)),
                ],
            ))
        })
        .collect();
    if rows.len() != COUNTIES.len() {
        return None;
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let jobs_heading: &'static str = Box::leak(format!("Jobs, {}", at.label()).into_boxed_str());
    let base_heading: &'static str = Box::leak(format!("Change since {}", WORKFORCE_BASE.label()).into_boxed_str());
    Some(TableFigure {
        id: "jobs-by-county",
        title: format!("Jobs by county of work, {}", at.label()),
        subtitle: "Average over the year of jobs held at the start of each quarter".into(),
        columns: vec![
            "County",
            jobs_heading,
            "Share of the area",
            base_heading,
            "Change since 2019",
        ],
        rows: rows.into_iter().map(|r| r.1).collect(),
        total: Some(vec![
            Cell::text("All eleven counties"),
            Cell::count((all / 100.0).round() * 100.0),
            Cell::Share(100.0),
            cell(change(&total, WORKFORCE_BASE)),
            cell(change(&total, before)),
        ]),
        note: Some(format!(
            "{QWI_NOTE} That makes the total here differ from the payroll survey's count above."
        )),
        sources: sources(ds, &[counties[0].1]),
        wide: true,
    })
}

fn workforce(ds: &Dataset) -> Result<Built> {
    let Some(total) = qwi_annual(ds, "emp") else {
        return Ok(None);
    };
    let Some(at) = total.data_through() else {
        return Ok(None);
    };
    let base = WORKFORCE_BASE;
    if total.value_at(base).is_none() || base >= at {
        return Ok(None);
    }
    let source_series = ds.get(&format!("qwi.emp.c{}", COUNTIES[0].fips));
    let links = source_series.map(|s| sources(ds, &[s])).unwrap_or_default();
    let (base_label, at_label) = (base.label(), at.label());

    // One annual series per category of a breakdown, in the given order.
    let breakdown = |prefix: &str, codes: &[(&'static str, &'static str)]| -> Option<Vec<(&'static str, Series)>> {
        codes
            .iter()
            .map(|(code, label)| qwi_annual(ds, &format!("{prefix}.{code}")).map(|s| (*label, s)))
            .collect()
    };
    let then_and_now = |parts: &[(&'static str, Series)]| -> (Vec<Option<f64>>, Vec<Option<f64>>) {
        let round = |v: Option<f64>| v.map(|v| (v / 100.0).round() * 100.0);
        (
            parts.iter().map(|(_, s)| round(s.value_at(base))).collect(),
            parts.iter().map(|(_, s)| round(s.value_at(at))).collect(),
        )
    };

    let mut intro = Vec::new();
    let mut figures = Figures::default();

    if let Some(share) = older_worker_share(ds)
        && let (Some(then), Some(now)) = (share.value_at(base), share.value_at(at))
    {
        intro.push(format!(
            "Workers 55 and older held {} of the area's jobs in {at_label}, compared with {} in {base_label}.",
            percent(now),
            percent(then)
        ));
    }

    if let Some(ages) = breakdown("age", &qwi::AGES) {
        let (then, now) = then_and_now(&ages);
        figures.add(
            BarChart {
                id: "jobs-by-age",
                title: format!("Jobs by the age of the worker, {base_label} and {at_label}"),
                subtitle: "Jobs, average over the year".into(),
                category_label: "Age",
                categories: ages.iter().map(|(label, _)| (*label).to_string()).collect(),
                groups: vec![
                    BarGroup {
                        label: &base_label,
                        tone: Tone::Earlier,
                        values: then,
                    },
                    BarGroup {
                        label: &at_label,
                        tone: Tone::Later,
                        values: now,
                    },
                ],
                decimals: 0,
                prefix: "",
                suffix: "",
                show_sign: false,
                note: Some(QWI_NOTE.to_string()),
                sources: links.clone(),
                wide: false,
            }
            .render()?,
        );
    }

    // Education is reported only for workers 25 and older; the last code is
    // everyone younger and is left out. Only the latest year's mix is shown:
    // the Bureau estimates most workers' education from their other
    // characteristics, and the estimates do not follow the rise in schooling
    // over time (they show the share with a degree falling since 2000), so a
    // comparison between years would mislead.
    let schooling = &qwi::EDUCATION[..qwi::EDUCATION.len() - 1];
    if let Some(levels) = breakdown("edu", schooling) {
        let jobs: Option<Vec<f64>> = levels.iter().map(|(_, s)| s.value_at(at)).collect();
        if let Some(jobs) = jobs
            && jobs.iter().sum::<f64>() > 0.0
        {
            let all: f64 = jobs.iter().sum();
            figures.add(
                BarChart {
                    id: "jobs-by-education",
                    title: format!("Jobs by the worker's education, {at_label}"),
                    subtitle: "Share of jobs held by workers 25 and older".into(),
                    category_label: "Education",
                    categories: levels.iter().map(|(label, _)| (*label).to_string()).collect(),
                    groups: vec![BarGroup {
                        label: "Share of jobs",
                        tone: Tone::Signed,
                        values: jobs.iter().map(|v| Some(round1(v / all * 100.0))).collect(),
                    }],
                    decimals: 1,
                    prefix: "",
                    suffix: "%",
                    show_sign: false,
                    note: Some(
                        "Education is not collected with the job records. For most workers the Census Bureau \
                         estimates it from their other characteristics, and those estimates do not keep up with \
                         the rise in schooling over time. Read this for the rough mix, and not against other \
                         years or other surveys."
                            .into(),
                    ),
                    sources: links.clone(),
                    wide: false,
                }
                .render()?,
            );
        }
    }

    if let Some(races) = breakdown("race", &qwi::RACES) {
        let mut changes: Vec<(&'static str, f64)> = races
            .iter()
            .filter_map(|(label, s)| Some((*label, s.value_at(at)? - s.value_at(base)?)))
            .collect();
        changes.sort_by(|a, b| b.1.total_cmp(&a.1));
        if !changes.is_empty() {
            figures.add(
                BarChart {
                    id: "jobs-by-race",
                    title: format!("Change in jobs by the worker's race, {base_label} to {at_label}"),
                    subtitle: "Jobs gained or lost".into(),
                    category_label: "Race",
                    categories: changes.iter().map(|c| c.0.to_string()).collect(),
                    groups: vec![BarGroup {
                        label: "Change in jobs",
                        tone: Tone::Signed,
                        values: changes.iter().map(|c| Some((c.1 / 100.0).round() * 100.0)).collect(),
                    }],
                    decimals: 0,
                    prefix: "",
                    suffix: "",
                    show_sign: true,
                    note: Some(
                        "Race is one answer per worker; workers of Hispanic or Latino origin may be of any race \
                         and are not shown separately here."
                            .into(),
                    ),
                    sources: links.clone(),
                    wide: false,
                }
                .render()?,
            );
        }
    }

    if let Some(sexes) = breakdown("sex", &qwi::SEXES) {
        let find = |name: &str| sexes.iter().find(|(label, _)| *label == name).map(|(_, s)| s);
        if let (Some(men), Some(women)) = (find("Men"), find("Women")) {
            if let (Some(w), Some(m)) = (women.value_at(at), men.value_at(at))
                && w + m > 0.0
            {
                intro.push(format!(
                    "Women held {} of jobs in {at_label}.",
                    percent(w / (w + m) * 100.0)
                ));
            }
            let to_thousands = |s: &Series, id: &str| derive::map(s, id, "Jobs", "thousands of jobs", |v| v / 1000.0);
            let (women_k, men_k) = (
                to_thousands(women, "qwi.women.thousands"),
                to_thousands(men, "qwi.men.thousands"),
            );
            figures.add(
                LineChart {
                    id: "jobs-by-sex",
                    title: "Jobs held by women and by men, metro area".into(),
                    subtitle: "Thousands of jobs, average over the year".into(),
                    lines: vec![
                        Line {
                            label: "Women",
                            slot: 1,
                            series: &women_k,
                        },
                        Line {
                            label: "Men",
                            slot: 2,
                            series: &men_k,
                        },
                    ],
                    from: None,
                    decimals: 0,
                    prefix: "",
                    suffix: "",
                    zero_line: false,
                    recessions: false,
                    markers: Vec::new(),
                    note: None,
                    sources: links.clone(),
                    wide: false,
                }
                .render()?,
            );
        }
    }

    if figures.views.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        SectionView {
            id: "workforce",
            title: "Workforce",
            intro,
            figures: figures.views,
        },
        figures.files,
    )))
}

// --- City and region ------------------------------------------------------

/// A line chart of one series' running twelve-month total.
#[allow(clippy::too_many_arguments)]
fn twelve_month_chart(
    ds: &Dataset,
    id: &'static str,
    title: &str,
    subtitle: &str,
    label: &'static str,
    series: &Series,
    scale: f64,
    decimals: usize,
    prefix: &'static str,
    suffix: &'static str,
    note: Option<String>,
) -> Result<Option<crate::site::chart::Rendered>> {
    let rolled = derive::rolling_sum(series, 12, id, title);
    let scaled = derive::map(&rolled, id, title, &series.unit, |v| v / scale);
    if scaled.latest().is_none() {
        return Ok(None);
    }
    Ok(Some(
        LineChart {
            id,
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            lines: vec![Line {
                label,
                slot: 1,
                series: &scaled,
            }],
            from: None,
            decimals,
            prefix,
            suffix,
            zero_line: false,
            recessions: true,
            markers: Vec::new(),
            note,
            sources: sources(ds, &[series]),
            wide: false,
        }
        .render()?,
    ))
}

/// The latest twelve-month total of a series, the total a year before, and
/// the month it runs to.
fn twelve_months(series: &Series) -> Option<(Period, f64, Option<f64>)> {
    let rolled = derive::rolling_sum(series, 12, "rolled", "rolled");
    let latest = rolled.latest()?;
    Some((latest.p, latest.v?, rolled.value_at(latest.p.years_back(1))))
}

/// A series cut off before its trailing preliminary months.
fn without_preliminary_months(series: &Series) -> Series {
    let mut settled = series.clone();
    while settled.obs.last().is_some_and(|o| o.st == Status::Prelim) {
        settled.obs.pop();
    }
    settled
}

/// "June 2017", "June 2017 and July 2020", "A, B and C".
fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}

/// A sentence, with a leading space, naming the months of an airport series
/// that have no report of their own; empty when every month has one.
fn worked_out_note(series: &Series) -> String {
    let months: Vec<String> = series
        .obs
        .iter()
        .filter(|o| o.st == Status::Estimated)
        .map(|o| o.p.label())
        .collect();
    if months.is_empty() {
        return String::new();
    }
    format!(
        " The airport's report for {} could not be read, so {} worked out from the year-to-date totals in the \
         reports either side.",
        listed(&months),
        if months.len() == 1 {
            "that month is"
        } else {
            "those months are"
        }
    )
}

fn up_or_down(now: f64, before: f64) -> &'static str {
    if now > before {
        "up from"
    } else if now < before {
        "down from"
    } else {
        "the same as"
    }
}

fn city_and_region(ds: &Dataset) -> Result<Built> {
    let mut intro = Vec::new();
    let mut figures = Figures::default();

    // --- What businesses say: the Philadelphia Fed's two surveys ---
    if let (Some(current), Some(future)) = (ds.get("mbos.gac"), ds.get("mbos.gaf"))
        && let Some((latest, now)) = current.latest().and_then(|o| o.v.map(|v| (o.p, v)))
    {
        let mut text = format!(
            "In {}, the Philadelphia Fed's index of current manufacturing activity in the region was {}",
            latest.label(),
            fmt::num(now, 1),
        );
        if let Some((prev, before)) = current.latest_before(latest).and_then(|o| o.v.map(|v| (o.p, v))) {
            // Within one year the month alone reads better: "down from 20.9 in October".
            let when = match prev.month_name() {
                Some(month) if prev.year() == latest.year() => month.to_string(),
                _ => prev.label(),
            };
            text.push_str(&format!(
                ", {} {} in {when}",
                up_or_down(now, before),
                fmt::num(before, 1)
            ));
        }
        text.push_str(". A reading above zero means more manufacturers reported growth than reported decline.");
        if let Some(outlook) = future.value_at(latest) {
            text.push_str(&format!(
                " Asked about six months from now, the same firms produced a reading of {}.",
                fmt::num(outlook, 1)
            ));
        }
        if let (Some(firm), Some(region)) = (ds.get("nbos.gabndif"), ds.get("nbos.garbndif"))
            && let Some((p, own)) = firm.latest().and_then(|o| o.v.map(|v| (o.p, v)))
            && let Some(around) = region.value_at(p)
        {
            text.push_str(&format!(
                " Service-sector firms, asked the same way in {}, put activity at their own businesses at {} and in the region at {}.",
                p.label(),
                fmt::num(own, 1),
                fmt::num(around, 1)
            ));
        }
        intro.push(text);

        figures.add(
            LineChart {
                id: "mbos-activity",
                title: "Manufacturing activity, Third Federal Reserve District".into(),
                subtitle: "Diffusion index, seasonally adjusted, monthly".into(),
                lines: vec![
                    Line {
                        label: "Current activity",
                        slot: 1,
                        series: current,
                    },
                    Line {
                        label: "Expected in six months",
                        slot: 2,
                        series: future,
                    },
                ],
                from: Some(Period::Month { year: 2000, month: 1 }),
                decimals: 1,
                prefix: "",
                suffix: "",
                zero_line: true,
                recessions: true,
                markers: Vec::new(),
                note: Some(
                    "The index is the share of firms reporting an increase minus the share reporting a decrease. \
                     Shaded bands are U.S. recessions. The district covers eastern and central Pennsylvania, \
                     southern New Jersey and Delaware."
                        .into(),
                ),
                sources: sources(ds, &[current]),
                wide: true,
            }
            .render()?,
        );
    }

    if let (Some(firm), Some(region)) = (ds.get("nbos.gabndif"), ds.get("nbos.garbndif"))
        && firm.latest().is_some()
    {
        figures.add(
            LineChart {
                id: "nbos-activity",
                title: "Service-sector activity, Third Federal Reserve District".into(),
                subtitle: "Diffusion index, seasonally adjusted, monthly".into(),
                lines: vec![
                    Line {
                        label: "At the firm",
                        slot: 1,
                        series: firm,
                    },
                    Line {
                        label: "In the region, as firms see it",
                        slot: 2,
                        series: region,
                    },
                ],
                from: None,
                decimals: 1,
                prefix: "",
                suffix: "",
                zero_line: true,
                recessions: true,
                markers: Vec::new(),
                note: Some(
                    "From the Nonmanufacturing Business Outlook Survey, which began in 2011. Firms are asked about \
                     their own business and, separately, about business in the region."
                        .into(),
                ),
                sources: sources(ds, &[firm]),
                wide: false,
            }
            .render()?,
        );
    }

    // --- The three states' economies, on one scale ---
    let states: Vec<(&'static str, u8, Option<Series>)> = [
        ("Pennsylvania", 1, "coincident.pa"),
        ("New Jersey", 2, "coincident.nj"),
        ("Delaware", 3, "coincident.de"),
        ("United States", 0, "coincident.us"),
    ]
    .into_iter()
    .map(|(name, slot, id)| {
        let indexed = ds
            .get(id)
            .and_then(|s| derive::index_to(s, PRE_PANDEMIC, &format!("{id}.indexed"), name));
        (name, slot, indexed)
    })
    .collect();
    if states.iter().all(|(_, _, s)| s.is_some()) {
        let lines: Vec<Line<'_>> = states
            .iter()
            .filter_map(|(name, slot, s)| {
                s.as_ref().map(|series| Line {
                    label: name,
                    slot: *slot,
                    series,
                })
            })
            .collect();
        let first_source = ds.get("coincident.pa");
        figures.add(
            LineChart {
                id: "state-indexes",
                title: "Economic activity in the area's three states".into(),
                subtitle: "Philadelphia Fed coincident index, set here to February 2020 = 100, monthly".into(),
                lines,
                from: Some(Period::Month { year: 2005, month: 1 }),
                decimals: 1,
                prefix: "",
                suffix: "",
                zero_line: false,
                recessions: true,
                markers: Vec::new(),
                note: Some(
                    "Each state's index combines payroll jobs, hours worked in manufacturing, the unemployment \
                     rate and wages. They cover whole states, not just the counties in the metro area."
                        .into(),
                ),
                sources: first_source.map(|s| sources(ds, &[s])).unwrap_or_default(),
                wide: false,
            }
            .render()?,
        );
    }

    // --- Building and business in the city ---
    if let Some(permits) = ds.get("phl.permits.newcon")
        && let Some((p, now, before)) = twelve_months(permits)
    {
        let mut text = format!(
            "In the twelve months to {}, the city issued {} permits for new buildings",
            p.label(),
            fmt::num(now, 0)
        );
        if let Some(before) = before {
            text.push_str(&format!(
                ", {} {} in the twelve months before",
                up_or_down(now, before),
                fmt::num(before, 0)
            ));
        }
        text.push('.');
        if let Some(licences) = ds.get("phl.licences.commercial")
            && let Some((_, issued, _)) = twelve_months(licences)
        {
            text.push_str(&format!(
                " It issued {} new commercial activity licences, which a business needs before it can operate.",
                fmt::num(issued, 0)
            ));
        }
        intro.push(text);
        if let Some(chart) = twelve_month_chart(
            ds,
            "city-permits",
            "Permits for new buildings, City of Philadelphia",
            "Permits issued, running twelve-month total",
            "New-construction permits",
            permits,
            1.0,
            0,
            "",
            "",
            Some(
                "Each point is the total for the twelve months ending then, which takes the seasons out. The peak \
                 at the end of 2021 is builders securing permits before the city's ten-year tax abatement for new \
                 homes was scaled back on January 1, 2022; that one month stays in the total for a year. Shaded \
                 bands are U.S. recessions."
                    .into(),
            ),
        )? {
            figures.add(chart);
        }
    }
    if let Some(licences) = ds.get("phl.licences.commercial")
        && let Some(chart) = twelve_month_chart(
            ds,
            "city-licences",
            "New commercial activity licences, City of Philadelphia",
            "Licences issued, running twelve-month total",
            "New licences",
            licences,
            1.0,
            0,
            "",
            "",
            Some("A commercial activity licence is required of anyone doing business in the city, so new ones roughly track new businesses.".into()),
        )?
    {
        figures.add(chart);
    }

    // --- Property sales in the city ---
    // The newest months are still filling in as deeds reach the record. A
    // running total that included them would always seem to be falling, so
    // the total and the sentence stop at the last month that is settled.
    let settled_sales = ds.get("phl.sales").map(without_preliminary_months);
    if let (Some(sales), Some(price)) = (&settled_sales, ds.get("phl.sale_price"))
        && let Some((p, sold, before)) = twelve_months(sales)
    {
        let mut text = format!(
            "{} properties were sold in the city in the twelve months to {}",
            fmt::num(sold, 0),
            p.label()
        );
        if let Some(before) = before {
            text.push_str(&format!(
                ", {} {} a year earlier",
                up_or_down(sold, before),
                fmt::num(before, 0)
            ));
        }
        if let Some(median) = price.value_at(p) {
            text.push_str(&format!(
                ". The median price in {} was ${}.",
                p.label(),
                fmt::num((median / 100.0).round() * 100.0, 0)
            ));
        } else {
            text.push('.');
        }
        intro.push(text);
        let sales_note = "A sale here is a deed for one property at a price of $10,000 or more, counted in the month \
                          the deed is dated. Transfers for a nominal sum, sheriff's deeds and deeds covering several \
                          properties are left out. Deeds take weeks to reach the record, so the total stops before \
                          the newest months, which are still filling in.";
        if let Some(chart) = twelve_month_chart(
            ds,
            "city-sales",
            "Property sales, City of Philadelphia",
            "Sales by the date on the deed, running twelve-month total",
            "Sales",
            sales,
            1.0,
            0,
            "",
            "",
            Some(sales_note.into()),
        )? {
            figures.add(chart);
        }
        let price_k = derive::map(
            price,
            "phl.sale_price.thousands",
            "Median sale price",
            "thousands of dollars",
            |v| v / 1000.0,
        );
        figures.add(
            LineChart {
                id: "city-sale-price",
                title: "Median sale price, City of Philadelphia".into(),
                subtitle: "Thousands of dollars, by the month on the deed".into(),
                lines: vec![Line {
                    label: "Median price",
                    slot: 1,
                    series: &price_k,
                }],
                from: None,
                decimals: 0,
                prefix: "$",
                suffix: "K",
                zero_line: false,
                recessions: true,
                markers: Vec::new(),
                note: Some(
                    "The median of all sales dated in the month, of every kind of property. It moves with the mix \
                     of what sold as well as with prices, so it is rougher than the house price index above. The \
                     two newest months rest on the deeds recorded so far."
                        .into(),
                ),
                sources: sources(ds, &[price]),
                wide: false,
            }
            .render()?,
        );
    }

    // --- Getting around: transit and the airport ---
    let modes: Vec<(&'static str, u8, &Series)> = septa::MODES
        .iter()
        .take(4)
        .zip(1u8..)
        .filter_map(|((_, key, name), slot)| ds.get(&format!("septa.{key}")).map(|s| (*name, slot, s)))
        .collect();
    if modes.len() == 4
        && let Some(bus) = ds.get("septa.bus")
        && let Some((p, riders)) = bus.latest().and_then(|o| o.v.map(|v| (o.p, v)))
    {
        let mut text = format!(
            "SEPTA's buses carried an average of {} riders a day in {}",
            hundreds(riders),
            p.label()
        );
        if let Period::Month { month, .. } = p
            && let Some(then) = bus.value_at(Period::Month { year: 2019, month })
            && then > 0.0
        {
            text.push_str(&format!(
                ", {} of the figure for the same month of 2019",
                percent(riders / then * 100.0)
            ));
        }
        text.push('.');
        intro.push(text);
        let changes: Vec<String> = modes
            .iter()
            .flat_map(|(_, _, s)| s.notes.iter().map(|n| n.text.clone()))
            .collect();
        let mut note = "Counting methods differ between modes and have changed over time, which can move a line \
                        without any change in ridership."
            .to_string();
        if !changes.is_empty() {
            note.push(' ');
            note.push_str(&changes.join(" "));
        }
        figures.add(
            LineChart {
                id: "septa-ridership",
                title: "SEPTA ridership by mode".into(),
                subtitle: "Average riders a day, monthly".into(),
                lines: modes
                    .iter()
                    .map(|(name, slot, series)| Line {
                        label: name,
                        slot: *slot,
                        series,
                    })
                    .collect(),
                from: None,
                decimals: 0,
                prefix: "",
                suffix: "",
                zero_line: false,
                recessions: false,
                markers: Vec::new(),
                note: Some(note),
                sources: sources(ds, &[bus]),
                wide: true,
            }
            .render()?,
        );
    }

    if let Some(passengers) = ds.get("phl.air.passengers")
        && let Some((p, flown, before)) = twelve_months(passengers)
    {
        let mut text = format!(
            "{} passengers flew into or out of Philadelphia International Airport in the twelve months to {}",
            millions(flown),
            p.label()
        );
        if let Some(before) = before {
            text.push_str(&format!(
                ", {} {} a year earlier",
                up_or_down(flown, before),
                millions(before)
            ));
        }
        text.push('.');
        intro.push(text);
        if let Some(chart) = twelve_month_chart(
            ds,
            "airport-passengers",
            "Airport passengers, Philadelphia International",
            "Millions of passengers, arriving and departing, running twelve-month total",
            "Passengers",
            passengers,
            1e6,
            1,
            "",
            "M",
            Some(format!(
                "Read by this site from the airport's monthly PDF reports. Shaded bands are U.S. recessions.{}",
                worked_out_note(passengers)
            )),
        )? {
            figures.add(chart);
        }
        if let Some(cargo) = ds.get("phl.air.cargo")
            && let Some(chart) = twelve_month_chart(
                ds,
                "airport-cargo",
                "Air cargo, Philadelphia International",
                "Thousands of tons of freight and mail, running twelve-month total",
                "Cargo",
                cargo,
                1000.0,
                0,
                "",
                "K",
                Some(format!(
                    "Freight and mail together, loaded and unloaded.{}",
                    worked_out_note(cargo)
                )),
            )?
        {
            figures.add(chart);
        }
    }

    // --- The city's tax collections ---
    if let Some(wage) = ds.get("cityrev.wage")
        && let Some((p, collected, before)) = twelve_months(wage)
    {
        let mut text = format!(
            "The city collected ${} billion in wage, earnings and net profits taxes in the twelve months to {}",
            fmt::num(collected / 1e9, 2),
            p.label()
        );
        if let Some(before) = before
            && let Some(pct) = derive::pct_change(before, collected)
        {
            let size = percent(pct.abs());
            text.push_str(&if size == "0.0%" {
                ", about the same as in the twelve months before".to_string()
            } else {
                format!(
                    ", {size} {} than in the twelve months before",
                    if pct > 0.0 { "more" } else { "less" }
                )
            });
        }
        text.push('.');
        intro.push(text);
        let tax_note = "Read by this site from the Department of Revenue's monthly PDF statements. Collections are \
                        counted when the city receives them, before its year-end accounting adjustments. Where a \
                        month has no statement of its own, it is worked out from the statements either side of it.";
        let deferral_note = "Business tax payments due in April 2020 were put off to July, into the next fiscal year: \
                             that is the dip in 2020 and the peak in 2021.";
        if let Some(chart) = twelve_month_chart(
            ds,
            "city-wage-tax",
            "Wage, earnings and net profits taxes, City of Philadelphia",
            "Billions of dollars collected, running twelve-month total",
            "Collections",
            wage,
            1e9,
            2,
            "$",
            "B",
            Some(tax_note.into()),
        )? {
            figures.add(chart);
        }

        let others: Vec<(&'static str, u8, Series)> = [("birt", 1u8), ("sales", 2), ("transfer", 3)]
            .into_iter()
            .filter_map(|(key, slot)| {
                let tax = cityrev::TAXES.iter().find(|t| t.key == key)?;
                let rolled = derive::rolling_sum(ds.get(&format!("cityrev.{key}"))?, 12, key, tax.name);
                let scaled = derive::map(&rolled, key, tax.name, "millions of dollars", |v| v / 1e6);
                scaled.latest().is_some().then_some((tax.name, slot, scaled))
            })
            .collect();
        if others.len() == 3 {
            figures.add(
                LineChart {
                    id: "city-other-taxes",
                    title: "Three other city taxes".into(),
                    subtitle: "Millions of dollars collected, running twelve-month total".into(),
                    lines: others
                        .iter()
                        .map(|(name, slot, series)| Line {
                            label: name,
                            slot: *slot,
                            series,
                        })
                        .collect(),
                    from: None,
                    decimals: 0,
                    prefix: "$",
                    suffix: "M",
                    zero_line: false,
                    recessions: true,
                    markers: Vec::new(),
                    note: Some(format!("{tax_note} {deferral_note}")),
                    sources: sources(ds, &[wage]),
                    wide: false,
                }
                .render()?,
            );
        }
    }
    if let Some(table) = tax_table(ds) {
        figures.add_table(&table)?;
    }

    if figures.views.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        SectionView {
            id: "city-and-region",
            title: "City and region",
            intro,
            figures: figures.views,
        },
        figures.files,
    )))
}

/// The latest revenue statement's own comparison of this year with last.
fn tax_table(ds: &Dataset) -> Option<TableFigure<'static>> {
    let at = ds.get("cityrev.wage.to_date")?.data_through()?;
    let money = |v: f64| Cell::number(format!("${}M", fmt::num(v / 1e6, 1)), (v / 1e5).round() / 10.0);
    let mut rows = Vec::new();
    for tax in &cityrev::TAXES {
        let value = |suffix: &str| ds.get(&format!("cityrev.{}{suffix}", tax.key))?.value_at(at);
        let (Some(month), Some(month_last), Some(to_date), Some(last)) = (
            value(""),
            value(".month_year_ago"),
            value(".to_date"),
            value(".to_date_year_ago"),
        ) else {
            continue;
        };
        rows.push(vec![
            Cell::text(tax.name),
            money(month),
            money(month_last),
            money(to_date),
            money(last),
            derive::pct_change(last, to_date).map_or_else(|| Cell::missing("n/a"), |v| Cell::percent(v, true)),
        ]);
    }
    if rows.is_empty() {
        return None;
    }
    let Period::Month { year, .. } = at else {
        return None;
    };
    let fy = cityrev::fiscal_year(at);
    let month = at.month_name()?;
    let month_heading: &'static str = Box::leak(format!("{month} {year}").into_boxed_str());
    let last_heading: &'static str = Box::leak(format!("{month} {}", year - 1).into_boxed_str());
    let ytd_heading: &'static str = Box::leak(format!("Fiscal {fy} to date").into_boxed_str());
    let ytd_last_heading: &'static str = Box::leak(format!("Fiscal {} to the same point", fy - 1).into_boxed_str());
    Some(TableFigure {
        id: "city-taxes",
        title: format!("City tax collections through {}", at.label()),
        subtitle: "Net collections, millions of dollars. The city's fiscal year runs from July to June".into(),
        columns: vec![
            "Tax",
            month_heading,
            last_heading,
            ytd_heading,
            ytd_last_heading,
            "Change, year to date",
        ],
        rows,
        total: None,
        note: Some(
            "All figures are as printed in the latest monthly statement, including its own figures for a year \
             earlier. Wage, earnings and net profits taxes include the share that goes to the Pennsylvania \
             Intergovernmental Cooperation Authority. A month's collections can be negative when refunds exceed receipts."
                .into(),
        ),
        sources: ds.get("cityrev.wage").map(|s| sources(ds, &[s])).unwrap_or_default(),
        wide: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, SourceRef, Status};

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    fn series(start: &str, values: &[Option<f64>]) -> Series {
        let mut p = m(start);
        let mut obs = Vec::new();
        for v in values {
            obs.push(match v {
                Some(v) => Observation::new(p, *v),
                None => Observation::missing(p, Status::NotCollected),
            });
            p = p.next();
        }
        Series {
            id: "t".into(),
            title: "t".into(),
            geo: Geo {
                kind: GeoKind::Us,
                code: "US".into(),
                name: "United States".into(),
            },
            freq: Freq::Monthly,
            unit: "percent".into(),
            adjust: Adjust::Sa,
            source: SourceRef {
                name: "t".into(),
                url: "u".into(),
                code: None,
            },
            notes: Vec::new(),
            obs,
        }
    }

    #[test]
    fn the_streak_counts_back_to_the_last_month_on_the_other_side() {
        let metro = series(
            "2026-05",
            &[Some(4.6), Some(4.0), Some(4.1), Some(3.9), Some(3.8), Some(3.8)],
        );
        let us = series(
            "2026-05",
            &[Some(4.4), Some(4.4), Some(4.3), Some(4.3), Some(4.4), Some(4.3)],
        );
        assert_eq!(streak(&metro, &us, m("2026-10")), Some((5, true)));
        assert_eq!(streak(&us, &metro, m("2026-10")), Some((5, false)));
    }

    #[test]
    fn a_month_without_data_neither_counts_nor_ends_the_streak() {
        let metro = series("2025-08", &[Some(4.0), Some(4.0), None, Some(4.0), Some(4.0)]);
        let us = series("2025-08", &[Some(4.3), Some(4.3), None, Some(4.3), Some(4.3)]);
        assert_eq!(streak(&metro, &us, m("2025-12")), Some((4, true)));
    }

    #[test]
    fn equal_rates_end_a_streak_and_no_data_means_no_streak() {
        let metro = series("2026-08", &[Some(4.0), Some(4.3), Some(4.0)]);
        let us = series("2026-08", &[Some(4.3), Some(4.3), Some(4.3)]);
        assert_eq!(streak(&metro, &us, m("2026-10")), Some((1, true)));
        let none = series("2026-08", &[None, None, None]);
        assert_eq!(streak(&none, &us, m("2026-10")), None);
    }

    #[test]
    fn extremes_prefer_the_most_recent_of_equal_values() {
        let s = series("2026-01", &[Some(3.5), Some(9.0), Some(3.5), None, Some(9.0)]);
        assert_eq!(extreme(&s, false), Some((m("2026-03"), 3.5)));
        assert_eq!(extreme(&s, true), Some((m("2026-05"), 9.0)));
    }

    #[test]
    fn counts_and_names_read_naturally_in_sentences() {
        assert_eq!(millions(3_145_300.0), "3.15 million");
        assert_eq!(hundreds(16_449.0), "16,400");
        assert_eq!(signed_count(12_349.0), "+12,300");
        assert_eq!(signed_count(-1_200.0), "\u{2212}1,200");
        assert_eq!(signed_count(20.0), "0");
        assert_eq!(
            lower_first("Private education and health"),
            "private education and health"
        );
        assert_eq!(side(-0.1), "below");
    }
}
