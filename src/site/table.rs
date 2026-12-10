//! Tables that are figures in their own right, such as a breakdown by
//! county. They are plain HTML, with a CSV of the same rows to download.

use anyhow::{Result, bail};

use crate::site::chart::{Link, OutFile};
use crate::site::fmt;

pub enum Cell {
    Text(String),
    /// A number: how it reads on the page, and its plain value for the CSV.
    Number {
        text: String,
        value: Option<f64>,
    },
    /// A percentage share of a whole, drawn as a bar beside the figure so a
    /// column of them can be compared at a glance.
    Share(f64),
}

impl Cell {
    pub fn text(text: impl Into<String>) -> Self {
        Cell::Text(text.into())
    }

    /// A whole number with thousands separators.
    pub fn count(value: f64) -> Self {
        Cell::Number {
            text: fmt::num(value, 0),
            value: Some(value),
        }
    }

    /// A change in a count, with its sign.
    pub fn change(value: f64) -> Self {
        Cell::Number {
            text: signed(value, 0, ""),
            value: Some(value),
        }
    }

    /// A percentage to one decimal place, with or without a sign.
    pub fn percent(value: f64, with_sign: bool) -> Self {
        Cell::Number {
            text: if with_sign {
                signed(value, 1, "%")
            } else {
                format!("{}%", fmt::num(value, 1))
            },
            value: Some((value * 10.0).round() / 10.0),
        }
    }

    /// A number written some other way, such as dollars.
    pub fn number(text: impl Into<String>, value: f64) -> Self {
        Cell::Number {
            text: text.into(),
            value: Some(value),
        }
    }

    /// A figure that is not available, and why in a word or two.
    pub fn missing(text: impl Into<String>) -> Self {
        Cell::Number {
            text: text.into(),
            value: None,
        }
    }

    fn is_numeric(&self) -> bool {
        !matches!(self, Cell::Text(_))
    }
}

/// A number with a plus or true minus sign; no sign if it rounds to zero.
fn signed(value: f64, decimals: usize, suffix: &str) -> String {
    let text = fmt::num(value, decimals);
    let rounds_to_zero = !text.chars().any(|c| ('1'..='9').contains(&c));
    let plus = if value > 0.0 && !rounds_to_zero { "+" } else { "" };
    format!("{plus}{text}{suffix}")
}

pub struct TableFigure<'a> {
    pub id: &'a str,
    pub title: String,
    pub subtitle: String,
    pub columns: Vec<&'a str>,
    pub rows: Vec<Vec<Cell>>,
    /// A closing row for the whole, set apart from the rows above it.
    pub total: Option<Vec<Cell>>,
    pub note: Option<String>,
    pub sources: Vec<Link>,
    pub wide: bool,
}

pub struct ColumnView {
    pub label: String,
    pub numeric: bool,
}

pub struct CellView {
    pub text: String,
    pub numeric: bool,
    /// Inline SVG for a share's bar, built here from a number only.
    pub bar: Option<String>,
}

pub struct RowView {
    pub cells: Vec<CellView>,
    pub total: bool,
}

pub struct TableFigureView {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub columns: Vec<ColumnView>,
    pub rows: Vec<RowView>,
    pub csv_url: String,
    pub note: Option<String>,
    pub sources: Vec<Link>,
    pub wide: bool,
    /// Set by the site builder when one of the table's sources is behind.
    pub delayed: bool,
}

pub struct RenderedTable {
    pub view: TableFigureView,
    pub files: Vec<OutFile>,
}

impl TableFigure<'_> {
    pub fn render(&self) -> Result<RenderedTable> {
        if self.columns.is_empty() || self.rows.is_empty() {
            bail!("table {} is empty", self.id);
        }
        let all_rows = || self.rows.iter().chain(self.total.as_ref());
        if let Some(bad) = all_rows().find(|r| r.len() != self.columns.len()) {
            bail!(
                "table {}: a row has {} cells for {} columns",
                self.id,
                bad.len(),
                self.columns.len()
            );
        }

        // Bars in a column share one scale: the largest share in the body.
        // The total row is the whole, so it is left out of the scale.
        let largest: Vec<f64> = (0..self.columns.len())
            .map(|c| {
                self.rows
                    .iter()
                    .filter_map(|r| match r[c] {
                        Cell::Share(v) => Some(v),
                        _ => None,
                    })
                    .fold(0.0, f64::max)
            })
            .collect();

        let view_row = |row: &Vec<Cell>, total: bool| RowView {
            total,
            cells: row
                .iter()
                .enumerate()
                .map(|(c, cell)| match cell {
                    Cell::Text(text) => CellView {
                        text: text.clone(),
                        numeric: false,
                        bar: None,
                    },
                    Cell::Number { text, .. } => CellView {
                        text: text.clone(),
                        numeric: true,
                        bar: None,
                    },
                    Cell::Share(v) => CellView {
                        text: format!("{}%", fmt::num(*v, 1)),
                        numeric: true,
                        bar: (!total && largest[c] > 0.0).then(|| share_bar(*v / largest[c])),
                    },
                })
                .collect(),
        };

        let mut w = csv::Writer::from_writer(Vec::new());
        w.write_record(&self.columns)?;
        for row in all_rows() {
            w.write_record(row.iter().map(|cell| match cell {
                Cell::Text(text) => text.clone(),
                Cell::Number { value, .. } => fmt::csv_num(*value),
                Cell::Share(v) => fmt::csv_num(Some((v * 10.0).round() / 10.0)),
            }))?;
        }
        let csv_url = format!("downloads/{}.csv", self.id);

        let view = TableFigureView {
            id: self.id.to_string(),
            title: self.title.clone(),
            subtitle: self.subtitle.clone(),
            columns: self
                .columns
                .iter()
                .enumerate()
                .map(|(c, label)| ColumnView {
                    label: (*label).to_string(),
                    numeric: self.rows[0][c].is_numeric(),
                })
                .collect(),
            rows: self
                .rows
                .iter()
                .map(|r| view_row(r, false))
                .chain(self.total.as_ref().map(|r| view_row(r, true)))
                .collect(),
            csv_url: csv_url.clone(),
            note: self.note.clone(),
            sources: self.sources.clone(),
            wide: self.wide,
            delayed: false,
        };
        Ok(RenderedTable {
            view,
            files: vec![OutFile {
                path: csv_url,
                bytes: w.into_inner()?,
            }],
        })
    }
}

/// A bar filled to `share` (0 to 1) of its track.
fn share_bar(share: f64) -> String {
    let width = (share.clamp(0.0, 1.0) * 100.0 * 10.0).round() / 10.0;
    format!(
        r#"<svg class="sharebar" viewBox="0 0 100 8" preserveAspectRatio="none" aria-hidden="true" focusable="false"><rect class="sharebar-track" width="100" height="8"/><rect class="sharebar-fill" width="{width}" height="8"/></svg>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table<'a>() -> TableFigure<'a> {
        TableFigure {
            id: "by-county",
            title: "Population by county".into(),
            subtitle: "2025".into(),
            columns: vec!["County", "Population", "Share", "Change"],
            rows: vec![
                vec![
                    Cell::text("Philadelphia, PA"),
                    Cell::count(1_574_281.0),
                    Cell::Share(50.0),
                    Cell::change(-29_519.0),
                ],
                vec![
                    Cell::text("Chester, PA"),
                    Cell::count(560_000.0),
                    Cell::Share(25.0),
                    Cell::change(22_000.0),
                ],
            ],
            total: Some(vec![
                Cell::text("All counties"),
                Cell::count(2_134_281.0),
                Cell::Share(100.0),
                Cell::change(-7_519.0),
            ]),
            note: None,
            sources: Vec::new(),
            wide: true,
        }
    }

    #[test]
    fn renders_rows_a_total_and_a_matching_csv() {
        let r = table().render().unwrap();
        assert_eq!(r.view.rows.len(), 3);
        assert!(r.view.rows[2].total && !r.view.rows[0].total);
        let first: Vec<_> = r.view.rows[0].cells.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(first, vec!["Philadelphia, PA", "1,574,281", "50.0%", "\u{2212}29,519"]);
        assert_eq!(r.view.rows[1].cells[3].text, "+22,000");
        let numeric: Vec<_> = r.view.columns.iter().map(|c| c.numeric).collect();
        assert_eq!(numeric, vec![false, true, true, true]);
        let csv = String::from_utf8(r.files[0].bytes.clone()).unwrap();
        assert_eq!(
            csv,
            "County,Population,Share,Change\n\"Philadelphia, PA\",1574281,50,-29519\n\"Chester, PA\",560000,25,22000\nAll counties,2134281,100,-7519\n"
        );
        assert_eq!(r.files[0].path, "downloads/by-county.csv");
    }

    #[test]
    fn share_bars_are_scaled_to_the_largest_share_and_the_total_has_none() {
        let r = table().render().unwrap();
        let bar = |row: usize| r.view.rows[row].cells[2].bar.clone();
        assert!(bar(0).unwrap().contains(r#"class="sharebar-fill" width="100""#));
        assert!(bar(1).unwrap().contains(r#"class="sharebar-fill" width="50""#));
        assert!(bar(2).is_none());
        assert!(r.view.rows[0].cells[1].bar.is_none());
    }

    #[test]
    fn signs_and_missing_figures_read_plainly() {
        assert!(
            matches!(Cell::percent(2.345, true), Cell::Number { ref text, value: Some(v) } if text == "+2.3%" && v == 2.3)
        );
        assert!(matches!(Cell::percent(-0.04, true), Cell::Number { ref text, .. } if text == "0.0%"));
        assert!(matches!(Cell::percent(24.46, false), Cell::Number { ref text, .. } if text == "24.5%"));
        let mut t = table();
        t.rows[0][3] = Cell::missing("withheld");
        let r = t.render().unwrap();
        assert_eq!(r.view.rows[0].cells[3].text, "withheld");
        let csv = String::from_utf8(r.files[0].bytes.clone()).unwrap();
        assert!(csv.contains("\"Philadelphia, PA\",1574281,50,\n"), "{csv}");
    }

    #[test]
    fn ragged_or_empty_tables_are_refused() {
        let mut t = table();
        t.rows[1].pop();
        assert!(t.render().is_err());
        let mut t = table();
        t.rows.clear();
        assert!(t.render().is_err());
    }
}
