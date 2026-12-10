//! Turns a chart definition into the three things the page needs: the JSON
//! the browser draws from, the CSV a reader can download, and the static
//! markup (legend, values table, accessible description).

use anyhow::{Result, bail};
use serde::Serialize;

use crate::catalog;
use crate::model::{Period, Series};
use crate::site::fmt;

/// A file to be written into the output tree, path relative to its root.
#[derive(Clone, Debug)]
pub struct OutFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Link {
    pub text: String,
    pub url: String,
    /// Which of this project's sources the linked data came through, so a
    /// figure can say when that source is behind.
    pub origin: Option<&'static str>,
}

impl Link {
    /// A link to where a series comes from.
    pub fn to_source(series: &Series, origin: Option<&'static str>) -> Self {
        Link {
            text: series.source.name.clone(),
            url: series.source.url.clone(),
            origin,
        }
    }
}

/// One line on a chart. `slot` is the series' fixed color slot (1 to 8): it
/// follows the entity, so a series keeps its color wherever it appears.
/// Slot 0 is the neutral gray for a line that is there only as context,
/// such as the national figure behind the region's.
pub struct Line<'a> {
    pub label: &'a str,
    pub slot: u8,
    pub series: &'a Series,
}

/// A labelled vertical reference line, such as an index's base month.
pub struct Marker {
    pub period: Period,
    pub label: String,
}

pub struct LineChart<'a> {
    pub id: &'a str,
    pub title: String,
    pub subtitle: String,
    pub lines: Vec<Line<'a>>,
    /// First period drawn. The CSV download always carries the full history.
    pub from: Option<Period>,
    pub decimals: usize,
    pub prefix: &'a str,
    pub suffix: &'a str,
    /// Draw a baseline at zero, for measures where the sign is the point.
    pub zero_line: bool,
    pub recessions: bool,
    pub markers: Vec<Marker>,
    pub note: Option<String>,
    pub sources: Vec<Link>,
    pub wide: bool,
}

/// What a bar's color says about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    /// One series of changes: gains one color, losses the other.
    Signed,
    /// The earlier of two points in time: the lighter shade of one hue.
    Earlier,
    /// The later of two points in time: the darker shade.
    Later,
}

impl Tone {
    fn legend_class(self) -> &'static str {
        match self {
            Tone::Signed => "swatch tone-gain",
            Tone::Earlier => "swatch tone-earlier",
            Tone::Later => "swatch tone-later",
        }
    }
}

/// One set of bars: a value per category.
pub struct BarGroup<'a> {
    pub label: &'a str,
    pub tone: Tone,
    pub values: Vec<Option<f64>>,
}

/// Horizontal bars, one row per category, drawn in the order given.
pub struct BarChart<'a> {
    pub id: &'a str,
    pub title: String,
    pub subtitle: String,
    /// Heading for the category column of the table and CSV.
    pub category_label: &'a str,
    pub categories: Vec<String>,
    pub groups: Vec<BarGroup<'a>>,
    pub decimals: usize,
    pub prefix: &'a str,
    pub suffix: &'a str,
    /// Write gains with a plus sign, for values that are changes.
    pub show_sign: bool,
    pub note: Option<String>,
    pub sources: Vec<Link>,
    pub wide: bool,
}

/// One layer of a stacked column: a value per period.
pub struct Layer<'a> {
    pub label: &'a str,
    /// Fixed color slot, 1 to 8.
    pub slot: u8,
    pub values: Vec<Option<f64>>,
}

/// Columns over time, each split into layers that stack. Layers below zero
/// stack downward, so a column can show gains and losses at once.
pub struct ColumnChart<'a> {
    pub id: &'a str,
    pub title: String,
    pub subtitle: String,
    pub periods: Vec<Period>,
    pub layers: Vec<Layer<'a>>,
    /// If set, each column's net total is marked with a dot and listed in
    /// the readout under this name.
    pub total_label: Option<&'a str>,
    pub decimals: usize,
    pub prefix: &'a str,
    pub suffix: &'a str,
    pub show_sign: bool,
    pub note: Option<String>,
    pub sources: Vec<Link>,
    pub wide: bool,
}

/// Rows of the static table under a time-series chart.
const TABLE_ROWS: usize = 12;

#[derive(Clone, Debug)]
pub struct LegendItem {
    pub label: String,
    /// CSS classes for the key: a short stroke for a line, a block for bars.
    pub class: String,
}

#[derive(Clone, Debug)]
pub struct TableView {
    pub columns: Vec<String>,
    /// First cell is the row label; the rest are formatted values.
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct ChartView {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub data_url: String,
    pub csv_url: String,
    /// Empty when the chart has one series: the title already names it.
    pub legend: Vec<LegendItem>,
    pub aria: String,
    pub note: Option<String>,
    pub sources: Vec<Link>,
    pub table: TableView,
    pub table_caption: String,
    pub wide: bool,
    /// Sizes the plot area before the script runs, so nothing jumps.
    pub plot_class: &'static str,
    /// Set by the site builder when one of the figure's sources is serving
    /// older data than it should.
    pub delayed: bool,
}

pub struct Rendered {
    pub view: ChartView,
    pub files: Vec<OutFile>,
}

#[derive(Serialize)]
struct LineJson<'a> {
    kind: &'static str,
    periods: Vec<String>,
    series: Vec<LineSeriesJson<'a>>,
    y: AxisJson<'a>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    bands: Vec<[String; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    marks: Vec<MarkJson<'a>>,
}

#[derive(Serialize)]
struct LineSeriesJson<'a> {
    label: &'a str,
    slot: u8,
    values: Vec<Option<f64>>,
}

#[derive(Serialize)]
struct MarkJson<'a> {
    period: String,
    label: &'a str,
}

#[derive(Serialize)]
struct ColumnJson<'a> {
    kind: &'static str,
    periods: Vec<String>,
    series: Vec<ColumnSeriesJson<'a>>,
    y: AxisJson<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<&'a str>,
}

#[derive(Serialize)]
struct ColumnSeriesJson<'a> {
    label: &'a str,
    slot: u8,
    values: &'a [Option<f64>],
}

#[derive(Serialize)]
struct BarJson<'a> {
    kind: &'static str,
    categories: &'a [String],
    series: Vec<BarSeriesJson<'a>>,
    y: AxisJson<'a>,
}

#[derive(Serialize)]
struct BarSeriesJson<'a> {
    label: &'a str,
    tone: Tone,
    values: &'a [Option<f64>],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AxisJson<'a> {
    decimals: usize,
    prefix: &'a str,
    suffix: &'a str,
    zero_line: bool,
    show_sign: bool,
}

/// Recessions overlapping a chart's span, in the chart's own periods.
/// Recessions are dated by month, so a quarterly chart shades every quarter
/// a recession touches. Annual charts are too coarse to shade.
fn recession_bands(first: Period, last: Period) -> Vec<[String; 2]> {
    let quarter_of = |p: Period| match p {
        Period::Month { year, month } => Period::Quarter {
            year,
            quarter: (month - 1) / 3 + 1,
        },
        other => other,
    };
    match (first, last) {
        (Period::Month { .. }, Period::Month { .. }) => catalog::recessions_between(first, last)
            .into_iter()
            .map(|(a, b)| [a.to_string(), b.to_string()])
            .collect(),
        (Period::Quarter { year: y0, quarter: q0 }, Period::Quarter { year: y1, quarter: q1 }) => {
            let from = Period::Month {
                year: y0,
                month: (q0 - 1) * 3 + 1,
            };
            let to = Period::Month {
                year: y1,
                month: q1 * 3,
            };
            catalog::recessions_between(from, to)
                .into_iter()
                .map(|(a, b)| [quarter_of(a).to_string(), quarter_of(b).to_string()])
                .collect()
        }
        _ => Vec::new(),
    }
}

/// A value as readers see it: separators, unit, and a plus sign if asked.
fn display(v: Option<f64>, decimals: usize, prefix: &str, suffix: &str, show_sign: bool) -> String {
    let Some(v) = v else {
        return "n/a".to_string();
    };
    let text = fmt::num(v, decimals);
    // A value that rounds to zero gets no sign either way.
    let rounds_to_zero = !text.chars().any(|c| ('1'..='9').contains(&c));
    let plus = if show_sign && v > 0.0 && !rounds_to_zero {
        "+"
    } else {
        ""
    };
    format!("{plus}{prefix}{text}{suffix}")
}

impl LineChart<'_> {
    pub fn render(&self) -> Result<Rendered> {
        if self.lines.is_empty() {
            bail!("chart {} has no lines", self.id);
        }
        if let Some(bad) = self.lines.iter().find(|l| l.slot > 8) {
            bail!(
                "chart {}: color slot {} is outside the palette's 0 to 8",
                self.id,
                bad.slot
            );
        }
        let Some(full) = self.span(None) else {
            bail!("chart {} has no data in any line", self.id);
        };
        let Some(shown) = self.span(self.from) else {
            bail!(
                "chart {} has no data from {:?} onward",
                self.id,
                self.from.map(|p| p.to_string())
            );
        };

        let values_for = |periods: &[Period]| -> Vec<Vec<Option<f64>>> {
            self.lines
                .iter()
                .map(|l| periods.iter().map(|&p| l.series.value_at(p)).collect())
                .collect()
        };
        let shown_values = values_for(&shown);

        let bands = if self.recessions {
            recession_bands(shown[0], shown[shown.len() - 1])
        } else {
            Vec::new()
        };

        let json = LineJson {
            kind: "line",
            periods: shown.iter().map(Period::to_string).collect(),
            series: self
                .lines
                .iter()
                .zip(&shown_values)
                .map(|(l, values)| LineSeriesJson {
                    label: l.label,
                    slot: l.slot,
                    values: values.clone(),
                })
                .collect(),
            y: AxisJson {
                decimals: self.decimals,
                prefix: self.prefix,
                suffix: self.suffix,
                zero_line: self.zero_line,
                show_sign: false,
            },
            bands,
            marks: self
                .markers
                .iter()
                .filter(|mk| shown.contains(&mk.period))
                .map(|mk| MarkJson {
                    period: mk.period.to_string(),
                    label: &mk.label,
                })
                .collect(),
        };

        let data_url = format!("data/{}.json", self.id);
        let csv_url = format!("downloads/{}.csv", self.id);
        let files = vec![
            OutFile {
                path: data_url.clone(),
                bytes: serde_json::to_vec(&json)?,
            },
            OutFile {
                path: csv_url.clone(),
                bytes: self.csv(&full, &values_for(&full))?,
            },
        ];

        let rows = shown.len().min(TABLE_ROWS);
        let table = TableView {
            columns: std::iter::once("Period".to_string())
                .chain(self.lines.iter().map(|l| l.label.to_string()))
                .collect(),
            rows: (0..rows)
                .map(|back| {
                    let i = shown.len() - 1 - back;
                    std::iter::once(shown[i].label())
                        .chain(shown_values.iter().map(|col| self.display(col[i])))
                        .collect()
                })
                .collect(),
        };
        let table_caption = if rows < full.len() {
            format!(
                "Latest {rows} periods, newest first. The CSV file has all {}.",
                full.len()
            )
        } else {
            "All periods, newest first.".to_string()
        };

        let view = ChartView {
            id: self.id.to_string(),
            title: self.title.clone(),
            subtitle: self.subtitle.clone(),
            data_url,
            csv_url,
            legend: if self.lines.len() > 1 {
                self.lines
                    .iter()
                    .map(|l| LegendItem {
                        label: l.label.to_string(),
                        class: format!("key s{}", l.slot),
                    })
                    .collect()
            } else {
                Vec::new()
            },
            aria: self.describe(&shown),
            note: self.note.clone(),
            sources: self.sources.clone(),
            table,
            table_caption,
            wide: self.wide,
            plot_class: "plot",
            delayed: false,
        };
        Ok(Rendered { view, files })
    }

    /// Every period from the earliest start to the latest end across the
    /// lines, optionally not before `from`. `None` if nothing falls in range.
    fn span(&self, from: Option<Period>) -> Option<Vec<Period>> {
        let first = self
            .lines
            .iter()
            .filter_map(|l| l.series.obs.first().map(|o| o.p))
            .min()?;
        let last = self.lines.iter().filter_map(|l| l.series.data_through()).max()?;
        let start = from.map_or(first, |f| f.max(first));
        if start > last {
            return None;
        }
        let mut periods = Vec::new();
        let mut p = start;
        while p <= last {
            periods.push(p);
            p = p.next();
        }
        Some(periods)
    }

    fn display(&self, v: Option<f64>) -> String {
        display(v, self.decimals, self.prefix, self.suffix, false)
    }

    fn csv(&self, periods: &[Period], values: &[Vec<Option<f64>>]) -> Result<Vec<u8>> {
        let mut w = csv::Writer::from_writer(Vec::new());
        w.write_record(std::iter::once("period").chain(self.lines.iter().map(|l| l.label)))?;
        for (i, p) in periods.iter().enumerate() {
            w.write_record(std::iter::once(p.to_string()).chain(values.iter().map(|col| fmt::csv_num(col[i]))))?;
        }
        Ok(w.into_inner()?)
    }

    /// The text alternative for the drawn chart: what it is, what span it
    /// covers, and where each line stands now.
    fn describe(&self, shown: &[Period]) -> String {
        let latest: Vec<String> = self
            .lines
            .iter()
            .filter_map(|l| {
                let o = l.series.latest()?;
                Some(format!("{} {} in {}", l.label, self.display(o.v), o.p.label()))
            })
            .collect();
        format!(
            "{}. Line chart from {} to {}. Latest: {}.",
            self.title,
            shown[0].label(),
            shown[shown.len() - 1].label(),
            latest.join("; ")
        )
    }
}

impl ColumnChart<'_> {
    pub fn render(&self) -> Result<Rendered> {
        if self.periods.is_empty() || self.layers.is_empty() {
            bail!("chart {} has nothing to draw", self.id);
        }
        if let Some(bad) = self.layers.iter().find(|l| l.values.len() != self.periods.len()) {
            bail!(
                "chart {}: layer {:?} has {} values for {} periods",
                self.id,
                bad.label,
                bad.values.len(),
                self.periods.len()
            );
        }
        if let Some(bad) = self.layers.iter().find(|l| !(1..=8).contains(&l.slot)) {
            bail!(
                "chart {}: color slot {} is outside the palette's 1 to 8",
                self.id,
                bad.slot
            );
        }
        if self.layers.iter().all(|l| l.values.iter().all(Option::is_none)) {
            bail!("chart {} has no values", self.id);
        }

        let json = ColumnJson {
            kind: "columns",
            periods: self.periods.iter().map(Period::to_string).collect(),
            series: self
                .layers
                .iter()
                .map(|l| ColumnSeriesJson {
                    label: l.label,
                    slot: l.slot,
                    values: &l.values,
                })
                .collect(),
            y: AxisJson {
                decimals: self.decimals,
                prefix: self.prefix,
                suffix: self.suffix,
                zero_line: true,
                show_sign: self.show_sign,
            },
            total: self.total_label,
        };

        // A column's net total: the sum of its layers, if all are present.
        let total_at = |i: usize| -> Option<f64> { self.layers.iter().map(|l| l.values[i]).sum() };
        let headings = || {
            self.layers
                .iter()
                .map(|l| l.label.to_string())
                .chain(self.total_label.map(str::to_string))
        };

        let mut w = csv::Writer::from_writer(Vec::new());
        w.write_record(std::iter::once("period".to_string()).chain(headings()))?;
        for (i, p) in self.periods.iter().enumerate() {
            w.write_record(
                std::iter::once(p.to_string())
                    .chain(self.layers.iter().map(|l| fmt::csv_num(l.values[i])))
                    .chain(self.total_label.map(|_| fmt::csv_num(total_at(i)))),
            )?;
        }

        let data_url = format!("data/{}.json", self.id);
        let csv_url = format!("downloads/{}.csv", self.id);
        let files = vec![
            OutFile {
                path: data_url.clone(),
                bytes: serde_json::to_vec(&json)?,
            },
            OutFile {
                path: csv_url.clone(),
                bytes: w.into_inner()?,
            },
        ];

        let rows = self.periods.len().min(TABLE_ROWS);
        let table = TableView {
            columns: std::iter::once("Period".to_string()).chain(headings()).collect(),
            rows: (0..rows)
                .map(|back| {
                    let i = self.periods.len() - 1 - back;
                    std::iter::once(self.periods[i].label())
                        .chain(self.layers.iter().map(|l| self.display(l.values[i])))
                        .chain(self.total_label.map(|_| self.display(total_at(i))))
                        .collect()
                })
                .collect(),
        };
        let table_caption = if rows < self.periods.len() {
            format!(
                "Latest {rows} periods, newest first. The CSV file has all {}.",
                self.periods.len()
            )
        } else {
            "All periods, newest first.".to_string()
        };

        let mut legend: Vec<LegendItem> = self
            .layers
            .iter()
            .map(|l| LegendItem {
                label: l.label.to_string(),
                class: format!("swatch s{}", l.slot),
            })
            .collect();
        if let Some(label) = self.total_label {
            legend.push(LegendItem {
                label: label.to_string(),
                class: "dotkey".to_string(),
            });
        }
        // One layer and no total needs no legend: the title names it.
        if legend.len() == 1 {
            legend.clear();
        }

        let last = self.periods.len() - 1;
        let latest: Vec<String> = self
            .layers
            .iter()
            .map(|l| format!("{} {}", l.label, self.display(l.values[last])))
            .collect();
        let aria = format!(
            "{}. Stacked column chart from {} to {}. In {}: {}.",
            self.title,
            self.periods[0].label(),
            self.periods[last].label(),
            self.periods[last].label(),
            latest.join("; ")
        );

        let view = ChartView {
            id: self.id.to_string(),
            title: self.title.clone(),
            subtitle: self.subtitle.clone(),
            data_url,
            csv_url,
            legend,
            aria,
            note: self.note.clone(),
            sources: self.sources.clone(),
            table,
            table_caption,
            wide: self.wide,
            plot_class: "plot",
            delayed: false,
        };
        Ok(Rendered { view, files })
    }

    fn display(&self, v: Option<f64>) -> String {
        display(v, self.decimals, self.prefix, self.suffix, self.show_sign)
    }
}

impl BarChart<'_> {
    pub fn render(&self) -> Result<Rendered> {
        if self.categories.is_empty() || self.groups.is_empty() {
            bail!("chart {} has nothing to draw", self.id);
        }
        if let Some(bad) = self.groups.iter().find(|g| g.values.len() != self.categories.len()) {
            bail!(
                "chart {}: group {:?} has {} values for {} categories",
                self.id,
                bad.label,
                bad.values.len(),
                self.categories.len()
            );
        }
        if self.groups.iter().all(|g| g.values.iter().all(Option::is_none)) {
            bail!("chart {} has no values", self.id);
        }

        let json = BarJson {
            kind: "bar",
            categories: &self.categories,
            series: self
                .groups
                .iter()
                .map(|g| BarSeriesJson {
                    label: g.label,
                    tone: g.tone,
                    values: &g.values,
                })
                .collect(),
            y: AxisJson {
                decimals: self.decimals,
                prefix: self.prefix,
                suffix: self.suffix,
                zero_line: true,
                show_sign: self.show_sign,
            },
        };

        let mut w = csv::Writer::from_writer(Vec::new());
        w.write_record(std::iter::once(self.category_label).chain(self.groups.iter().map(|g| g.label)))?;
        for (i, category) in self.categories.iter().enumerate() {
            w.write_record(
                std::iter::once(category.clone()).chain(self.groups.iter().map(|g| fmt::csv_num(g.values[i]))),
            )?;
        }

        let data_url = format!("data/{}.json", self.id);
        let csv_url = format!("downloads/{}.csv", self.id);
        let files = vec![
            OutFile {
                path: data_url.clone(),
                bytes: serde_json::to_vec(&json)?,
            },
            OutFile {
                path: csv_url.clone(),
                bytes: w.into_inner()?,
            },
        ];

        let table = TableView {
            columns: std::iter::once(self.category_label.to_string())
                .chain(self.groups.iter().map(|g| g.label.to_string()))
                .collect(),
            rows: self
                .categories
                .iter()
                .enumerate()
                .map(|(i, category)| {
                    std::iter::once(category.clone())
                        .chain(self.groups.iter().map(|g| self.display(g.values[i])))
                        .collect()
                })
                .collect(),
        };

        let view = ChartView {
            id: self.id.to_string(),
            title: self.title.clone(),
            subtitle: self.subtitle.clone(),
            data_url,
            csv_url,
            legend: if self.groups.len() > 1 {
                self.groups
                    .iter()
                    .map(|g| LegendItem {
                        label: g.label.to_string(),
                        class: g.tone.legend_class().to_string(),
                    })
                    .collect()
            } else {
                Vec::new()
            },
            aria: self.describe(),
            note: self.note.clone(),
            sources: self.sources.clone(),
            table,
            table_caption: "Every value in the chart.".to_string(),
            wide: self.wide,
            plot_class: if self.groups.len() > 1 {
                "plot bars-grouped"
            } else {
                "plot bars-single"
            },
            delayed: false,
        };
        Ok(Rendered { view, files })
    }

    fn display(&self, v: Option<f64>) -> String {
        display(v, self.decimals, self.prefix, self.suffix, self.show_sign)
    }

    /// The text alternative: what is compared, and the extremes of each set.
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        for g in &self.groups {
            let valued = || g.values.iter().enumerate().filter_map(|(i, v)| v.map(|v| (i, v)));
            let (Some(hi), Some(lo)) = (
                valued().max_by(|a, b| a.1.total_cmp(&b.1)),
                valued().min_by(|a, b| a.1.total_cmp(&b.1)),
            ) else {
                continue;
            };
            parts.push(format!(
                "{}: highest is {} at {}, lowest is {} at {}",
                g.label,
                self.categories[hi.0],
                self.display(Some(hi.1)),
                self.categories[lo.0],
                self.display(Some(lo.1)),
            ));
        }
        format!(
            "{}. Bar chart of {} categories. {}.",
            self.title,
            self.categories.len(),
            parts.join("; ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, SourceRef, Status};

    fn series(start: &str, values: &[Option<f64>]) -> Series {
        let mut p: Period = start.parse().unwrap();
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

    fn chart<'a>(a: &'a Series, b: &'a Series, from: Option<Period>) -> LineChart<'a> {
        LineChart {
            id: "demo",
            title: "Demo".into(),
            subtitle: "Percent".into(),
            lines: vec![
                Line {
                    label: "Metro",
                    slot: 1,
                    series: a,
                },
                Line {
                    label: "U.S.",
                    slot: 0,
                    series: b,
                },
            ],
            from,
            decimals: 1,
            prefix: "",
            suffix: "%",
            zero_line: false,
            recessions: true,
            markers: Vec::new(),
            note: None,
            sources: Vec::new(),
            wide: false,
        }
    }

    fn bars<'a>() -> BarChart<'a> {
        BarChart {
            id: "bars",
            title: "Change by industry".into(),
            subtitle: "Jobs".into(),
            category_label: "Industry",
            categories: vec!["Health".into(), "Government".into(), "Manufacturing".into()],
            groups: vec![BarGroup {
                label: "Change",
                tone: Tone::Signed,
                values: vec![Some(12300.0), Some(0.0), Some(-1200.0)],
            }],
            decimals: 0,
            prefix: "",
            suffix: "",
            show_sign: true,
            note: None,
            sources: Vec::new(),
            wide: false,
        }
    }

    fn json_of(r: &Rendered) -> serde_json::Value {
        let f = r.files.iter().find(|f| f.path.ends_with(".json")).unwrap();
        serde_json::from_slice(&f.bytes).unwrap()
    }

    fn csv_of(r: &Rendered) -> String {
        let f = r.files.iter().find(|f| f.path.ends_with(".csv")).unwrap();
        String::from_utf8(f.bytes.clone()).unwrap()
    }

    #[test]
    fn lines_are_aligned_on_shared_periods_and_gaps_stay_null() {
        let a = series("2025-09", &[Some(4.0), None, Some(4.2), Some(4.1)]);
        let b = series("2025-10", &[Some(4.4), Some(4.5)]);
        let r = chart(&a, &b, None).render().unwrap();
        let j = json_of(&r);
        assert_eq!(
            j["periods"],
            serde_json::json!(["2025-09", "2025-10", "2025-11", "2025-12"])
        );
        assert_eq!(j["series"][0]["values"], serde_json::json!([4.0, null, 4.2, 4.1]));
        assert_eq!(j["series"][1]["values"], serde_json::json!([null, 4.4, 4.5, null]));
        assert_eq!(j["series"][1]["slot"], 0);
        assert_eq!(j["y"]["suffix"], "%");
        assert_eq!(j["y"]["zeroLine"], false);
    }

    #[test]
    fn the_window_trims_the_chart_but_not_the_download() {
        let a = series("2019-11", &(0..14).map(|i| Some(f64::from(i))).collect::<Vec<_>>());
        let b = series(
            "2019-11",
            &(0..14).map(|i| Some(f64::from(i) + 0.5)).collect::<Vec<_>>(),
        );
        let r = chart(&a, &b, Some("2020-01".parse().unwrap())).render().unwrap();
        let j = json_of(&r);
        assert_eq!(j["periods"][0], "2020-01");
        assert_eq!(j["periods"].as_array().unwrap().len(), 12);
        // The 2020 recession falls inside the window and is passed to the page.
        assert_eq!(j["bands"], serde_json::json!([["2020-02", "2020-04"]]));
        let csv = csv_of(&r);
        assert!(csv.starts_with("period,Metro,U.S.\n2019-11,0,0.5\n"), "{csv}");
        assert_eq!(csv.lines().count(), 15);
    }

    #[test]
    fn the_table_shows_the_newest_periods_first() {
        let a = series("2025-01", &(0..20).map(|i| Some(f64::from(i))).collect::<Vec<_>>());
        let b = series("2025-01", &(0..20).map(|_| None).collect::<Vec<_>>());
        let r = chart(&a, &a, None).render().unwrap();
        assert_eq!(r.view.table.rows.len(), TABLE_ROWS);
        assert_eq!(r.view.table.rows[0], vec!["August 2026", "19.0%", "19.0%"]);
        assert!(r.view.table_caption.contains("all 20"));
        // A line with no values at all cannot anchor a chart on its own.
        assert!(chart(&b, &b, None).render().is_err());
    }

    #[test]
    fn the_description_names_each_line_and_its_latest_value() {
        let a = series("2026-09", &[Some(3.9), Some(3.8)]);
        let b = series("2026-09", &[Some(4.3), Some(4.4), None]);
        let r = chart(&a, &b, None).render().unwrap();
        assert_eq!(
            r.view.aria,
            "Demo. Line chart from September 2026 to October 2026. Latest: Metro 3.8% in October 2026; U.S. 4.4% in October 2026."
        );
    }

    #[test]
    fn a_color_slot_outside_the_palette_is_refused() {
        let a = series("2026-09", &[Some(1.0)]);
        let mut c = chart(&a, &a, None);
        c.lines[1].slot = 9;
        assert!(c.render().is_err());
    }

    #[test]
    fn one_line_has_no_legend_and_two_have_keys_that_match_their_colors() {
        let a = series("2026-09", &[Some(1.0)]);
        let mut c = chart(&a, &a, None);
        let two = c.render().unwrap();
        let classes: Vec<_> = two.view.legend.iter().map(|l| l.class.as_str()).collect();
        assert_eq!(classes, vec!["key s1", "key s0"]);
        c.lines.truncate(1);
        assert!(c.render().unwrap().view.legend.is_empty());
    }

    #[test]
    fn markers_inside_the_window_are_passed_to_the_page() {
        let a = series("2019-11", &(0..14).map(|i| Some(f64::from(i))).collect::<Vec<_>>());
        let mut c = chart(&a, &a, None);
        c.markers = vec![
            Marker {
                period: "2020-02".parse().unwrap(),
                label: "February 2020 = 100".into(),
            },
            Marker {
                period: "2030-01".parse().unwrap(),
                label: "out of range".into(),
            },
        ];
        let j = json_of(&c.render().unwrap());
        assert_eq!(
            j["marks"],
            serde_json::json!([{"period": "2020-02", "label": "February 2020 = 100"}])
        );
    }

    #[test]
    fn bars_carry_signs_in_text_and_plain_numbers_in_data() {
        let r = bars().render().unwrap();
        let j = json_of(&r);
        assert_eq!(j["kind"], "bar");
        assert_eq!(j["categories"][0], "Health");
        assert_eq!(j["series"][0]["tone"], "signed");
        assert_eq!(j["series"][0]["values"], serde_json::json!([12300.0, 0.0, -1200.0]));
        assert_eq!(j["y"]["showSign"], true);
        assert_eq!(
            r.view.table.rows,
            vec![
                vec!["Health".to_string(), "+12,300".to_string()],
                vec!["Government".to_string(), "0".to_string()],
                vec!["Manufacturing".to_string(), "\u{2212}1,200".to_string()],
            ]
        );
        assert_eq!(
            csv_of(&r),
            "Industry,Change\nHealth,12300\nGovernment,0\nManufacturing,-1200\n"
        );
        assert!(r.view.legend.is_empty(), "one set of bars needs no legend");
        assert_eq!(r.view.plot_class, "plot bars-single");
    }

    #[test]
    fn the_bar_description_names_the_extremes() {
        assert_eq!(
            bars().render().unwrap().view.aria,
            "Change by industry. Bar chart of 3 categories. Change: highest is Health at +12,300, lowest is Manufacturing at \u{2212}1,200."
        );
    }

    #[test]
    fn two_sets_of_bars_get_a_legend_and_a_taller_plot() {
        let mut c = bars();
        c.show_sign = false;
        c.groups = vec![
            BarGroup {
                label: "1990",
                tone: Tone::Earlier,
                values: vec![Some(13.9), Some(13.4), Some(14.2)],
            },
            BarGroup {
                label: "2026",
                tone: Tone::Later,
                values: vec![Some(24.5), Some(11.3), None],
            },
        ];
        let r = c.render().unwrap();
        let classes: Vec<_> = r.view.legend.iter().map(|l| l.class.as_str()).collect();
        assert_eq!(classes, vec!["swatch tone-earlier", "swatch tone-later"]);
        assert_eq!(r.view.plot_class, "plot bars-grouped");
        assert_eq!(r.view.table.rows[2], vec!["Manufacturing", "14", "n/a"]);
    }

    fn columns<'a>() -> ColumnChart<'a> {
        ColumnChart {
            id: "cols",
            title: "Why the population is changing".into(),
            subtitle: "People".into(),
            periods: vec![Period::Year(2024), Period::Year(2025)],
            layers: vec![
                Layer {
                    label: "Natural change",
                    slot: 1,
                    values: vec![Some(1000.0), Some(800.0)],
                },
                Layer {
                    label: "Net domestic migration",
                    slot: 2,
                    values: vec![Some(-5000.0), Some(-3000.0)],
                },
            ],
            total_label: Some("Net change"),
            decimals: 0,
            prefix: "",
            suffix: "",
            show_sign: true,
            note: None,
            sources: Vec::new(),
            wide: false,
        }
    }

    #[test]
    fn stacked_columns_carry_their_layers_and_a_net_total() {
        let r = columns().render().unwrap();
        let j = json_of(&r);
        assert_eq!(j["kind"], "columns");
        assert_eq!(j["periods"], serde_json::json!(["2024", "2025"]));
        assert_eq!(j["series"][1]["values"], serde_json::json!([-5000.0, -3000.0]));
        assert_eq!(j["total"], "Net change");
        assert_eq!(
            csv_of(&r),
            "period,Natural change,Net domestic migration,Net change\n2024,1000,-5000,-4000\n2025,800,-3000,-2200\n"
        );
        assert_eq!(
            r.view.table.rows[0],
            vec!["2025", "+800", "\u{2212}3,000", "\u{2212}2,200"]
        );
        let classes: Vec<_> = r.view.legend.iter().map(|l| l.class.as_str()).collect();
        assert_eq!(classes, vec!["swatch s1", "swatch s2", "dotkey"]);
        assert!(
            r.view
                .aria
                .contains("In 2025: Natural change +800; Net domestic migration \u{2212}3,000.")
        );
    }

    #[test]
    fn a_total_is_blank_where_a_layer_is_missing() {
        let mut c = columns();
        c.layers[0].values[0] = None;
        let r = c.render().unwrap();
        assert!(csv_of(&r).contains("2024,,-5000,\n"), "{}", csv_of(&r));
        assert_eq!(r.view.table.rows[1], vec!["2024", "n/a", "\u{2212}5,000", "n/a"]);
    }

    #[test]
    fn one_layer_without_a_total_has_no_legend() {
        let mut c = columns();
        c.layers.truncate(1);
        c.total_label = None;
        assert!(c.render().unwrap().view.legend.is_empty());
    }

    #[test]
    fn quarterly_charts_shade_every_quarter_a_recession_touches() {
        let q = |t: &str| t.parse::<Period>().unwrap();
        // December 2007 to June 2009 touches 2007 Q4 through 2009 Q2.
        assert_eq!(
            recession_bands(q("2006-Q1"), q("2021-Q4")),
            vec![
                ["2007-Q4".to_string(), "2009-Q2".to_string()],
                ["2020-Q1".to_string(), "2020-Q2".to_string()],
            ]
        );
        assert!(recession_bands(Period::Year(1990), Period::Year(2025)).is_empty());
        assert_eq!(
            recession_bands(q("2020-01"), q("2020-12")),
            vec![["2020-02".to_string(), "2020-04".to_string()]]
        );
    }

    #[test]
    fn mismatched_or_empty_bars_are_refused() {
        let mut c = bars();
        c.groups[0].values.pop();
        assert!(c.render().is_err());
        let mut c = bars();
        c.groups[0].values = vec![None, None, None];
        assert!(c.render().is_err());
        let mut c = bars();
        c.categories.clear();
        c.groups[0].values.clear();
        assert!(c.render().is_err());
    }
}
