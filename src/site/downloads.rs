//! The two downloads that carry everything at once: an Excel workbook with a
//! sheet per figure, and one long CSV of every stored series.

use anyhow::{Context, Result};
use rust_xlsxwriter::{DocProperties, ExcelDateTime, Format, Workbook};

use crate::catalog;
use crate::model::{Adjust, Series, Status};
use crate::site::fmt;

/// One source's line on the workbook's first sheet.
pub struct SourceLine {
    pub label: String,
    pub publisher: String,
    pub data_through: String,
    pub retrieved: String,
    pub terms: String,
}

/// A figure's CSV, to become a sheet.
pub struct Sheet<'a> {
    pub name: &'a str,
    pub csv: &'a [u8],
}

/// A sheet name Excel accepts: at most 31 characters and none of `[]:*?/\`.
fn sheet_name(id: &str) -> String {
    id.chars()
        .map(|c| if "[]:*?/\\".contains(c) { '-' } else { c })
        .take(31)
        .collect()
}

/// Build the workbook. `created` (seconds since 1970) is stamped into the
/// file in place of the time of writing, so the same data always gives the
/// same bytes and an unchanged site is recognized as unchanged.
pub fn workbook(
    title: &str,
    updated: Option<&str>,
    sources: &[SourceLine],
    sheets: &[Sheet<'_>],
    created: i64,
) -> Result<Vec<u8>> {
    let mut book = Workbook::new();
    let stamp = ExcelDateTime::from_timestamp(created).context("the workbook's date")?;
    book.set_properties(&DocProperties::new().set_title(title).set_creation_datetime(&stamp));
    let bold = Format::new().set_bold();

    let about = book.add_worksheet();
    about.set_name("About")?;
    about.set_column_width(0, 46)?;
    about.set_column_width(1, 34)?;
    about.set_column_width(4, 60)?;
    let mut row = 0;
    about.write_string_with_format(row, 0, title, &bold)?;
    row += 1;
    about.write_string(row, 0, format!("Economic data for the {}.", catalog::REGION_NAME))?;
    row += 1;
    if let Some(date) = updated {
        about.write_string(row, 0, format!("Data last updated {date}."))?;
        row += 1;
    }
    row += 1;
    about.write_string(
        row,
        0,
        format!(
            "Inspired by {} by {}:",
            catalog::REFERENCE_TITLE,
            catalog::REFERENCE_AUTHOR
        ),
    )?;
    about.write_string(row, 1, catalog::REFERENCE_URL)?;
    row += 2;
    about.write_string(
        row,
        0,
        "Each following sheet holds the figures behind one chart or table on the page.",
    )?;
    row += 1;
    about.write_string(
        row,
        0,
        "Sums, differences, shares, indexes and averages are calculated by this site from the published figures and are not the publishers' own.",
    )?;
    row += 2;
    for (col, heading) in ["Source", "Publisher", "Data through", "Retrieved", "Terms of use"]
        .iter()
        .enumerate()
    {
        about.write_string_with_format(row, col as u16, *heading, &bold)?;
    }
    for source in sources {
        row += 1;
        about.write_string(row, 0, &source.label)?;
        about.write_string(row, 1, &source.publisher)?;
        about.write_string(row, 2, &source.data_through)?;
        about.write_string(row, 3, &source.retrieved)?;
        about.write_string(row, 4, &source.terms)?;
    }

    for sheet in sheets {
        let page = book.add_worksheet();
        page.set_name(sheet_name(sheet.name))?;
        page.set_column_width(0, 30)?;
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .from_reader(sheet.csv);
        for (r, record) in reader.records().enumerate() {
            let record = record.with_context(|| format!("sheet {}", sheet.name))?;
            for (c, cell) in record.iter().enumerate() {
                let (r, c) = (r as u32, c as u16);
                if r == 0 {
                    page.write_string_with_format(r, c, cell, &bold)?;
                } else if c > 0
                    && let Ok(number) = cell.parse::<f64>()
                {
                    // The first column is a label even when it looks like a
                    // number, as a year does.
                    page.write_number(r, c, number)?;
                } else {
                    page.write_string(r, c, cell)?;
                }
            }
        }
    }
    book.save_to_buffer().context("writing the workbook")
}

fn adjust_word(adjust: Adjust) -> &'static str {
    match adjust {
        Adjust::Sa => "seasonally adjusted",
        Adjust::Nsa => "not seasonally adjusted",
        Adjust::None => "",
    }
}

fn status_word(status: Status) -> &'static str {
    match status {
        Status::Final => "",
        Status::Prelim => "preliminary",
        Status::Revised => "revised",
        Status::Estimated => "estimated",
        Status::Partial => "partial",
        Status::Suppressed => "withheld by the publisher",
        Status::NotCollected => "not collected",
        Status::NotAvailable => "not available",
    }
}

/// Every stored series as one long table: a row per series and period.
pub fn all_series<'a>(series: impl Iterator<Item = &'a Series>) -> Result<Vec<u8>> {
    let mut w = csv::Writer::from_writer(Vec::new());
    w.write_record([
        "series",
        "title",
        "place",
        "unit",
        "adjustment",
        "source",
        "period",
        "value",
        "status",
    ])?;
    for s in series {
        for o in &s.obs {
            w.write_record([
                s.id.as_str(),
                s.title.as_str(),
                s.geo.name.as_str(),
                s.unit.as_str(),
                adjust_word(s.adjust),
                s.source.name.as_str(),
                &o.p.to_string(),
                &fmt::csv_num(o.v),
                status_word(o.st),
            ])?;
        }
    }
    Ok(w.into_inner()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Freq, Geo, GeoKind, Observation, Period, SourceRef};
    use std::io::{Cursor, Read};

    fn lines() -> Vec<SourceLine> {
        vec![SourceLine {
            label: "Payroll jobs".into(),
            publisher: "U.S. Bureau of Labor Statistics".into(),
            data_through: "October 2026".into(),
            retrieved: "December 9, 2026".into(),
            terms: "A notice.".into(),
        }]
    }

    fn build() -> Vec<u8> {
        let csv = b"period,Metro,U.S.\n2026-09,3.9,4.2\n2026-10,3.8,4.1\n";
        workbook(
            "Test Site",
            Some("December 9, 2026"),
            &lines(),
            &[
                Sheet {
                    name: "unemployment-rate",
                    csv,
                },
                Sheet {
                    name: "a-very-long-figure-name-that-excel-would-refuse",
                    csv: b"County,Jobs\n\"Philadelphia, PA\",700000\n",
                },
            ],
            1_796_774_400,
        )
        .unwrap()
    }

    /// The text of one part of the workbook, which is a zip of XML files.
    fn part(bytes: &[u8], name: &str) -> String {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut text = String::new();
        archive.by_name(name).unwrap().read_to_string(&mut text).unwrap();
        text
    }

    #[test]
    fn the_workbook_has_an_about_sheet_that_credits_the_reference() {
        let bytes = build();
        let names = part(&bytes, "xl/workbook.xml");
        assert!(names.contains("name=\"About\""));
        assert!(names.contains("name=\"unemployment-rate\""));
        // Sheet names are cut to the 31 characters Excel allows.
        assert!(names.contains("name=\"a-very-long-figure-name-that-ex\""), "{names}");
        let strings = part(&bytes, "xl/sharedStrings.xml");
        assert!(strings.contains(catalog::REFERENCE_URL));
        assert!(strings.contains(catalog::REFERENCE_AUTHOR));
        assert!(strings.contains("U.S. Bureau of Labor Statistics"));
    }

    #[test]
    fn numbers_are_stored_as_numbers_and_labels_as_text() {
        let bytes = build();
        let sheet = part(&bytes, "xl/worksheets/sheet2.xml");
        assert!(sheet.contains("<v>3.8</v>"), "{sheet}");
        // The period column is text even though a year would parse as a number.
        let strings = part(&bytes, "xl/sharedStrings.xml");
        assert!(strings.contains("2026-10"));
    }

    #[test]
    fn the_same_data_gives_the_same_bytes() {
        assert_eq!(build(), build());
    }

    #[test]
    fn the_long_table_has_a_row_per_period_with_gaps_explained() {
        let p: Period = "2025-09".parse().unwrap();
        let s = Series {
            id: "unemp_rate.sa.msa37980".into(),
            title: "Unemployment rate".into(),
            geo: Geo {
                kind: GeoKind::Msa,
                code: "37980".into(),
                name: "Philadelphia metro".into(),
            },
            freq: Freq::Monthly,
            unit: "percent".into(),
            adjust: Adjust::Sa,
            source: SourceRef {
                name: "A source".into(),
                url: "u".into(),
                code: None,
            },
            notes: Vec::new(),
            obs: vec![
                Observation::new(p, 4.7),
                Observation::missing(p.next(), Status::NotCollected),
            ],
        };
        let text = String::from_utf8(all_series([&s].into_iter()).unwrap()).unwrap();
        assert_eq!(
            text,
            "series,title,place,unit,adjustment,source,period,value,status\n\
             unemp_rate.sa.msa37980,Unemployment rate,Philadelphia metro,percent,seasonally adjusted,A source,2025-09,4.7,\n\
             unemp_rate.sa.msa37980,Unemployment rate,Philadelphia metro,percent,seasonally adjusted,A source,2025-10,,not collected\n"
        );
    }
}
