//! City of Philadelphia, real estate transfers: how many homes and other
//! properties change hands each month, and for how much.
//!
//! The city's query API has a copy of this table, but it stopped updating in
//! August 2026, while the bulk download is still refreshed. The bulk file is
//! one CSV of every recorded document since the 1970s, close to 2 GB. It is
//! read as it downloads and reduced to a few figures per month; nothing else
//! is kept. Its entity tag says whether it has changed since the last time,
//! and it is not downloaded when it has not.
//!
//! What counts as a sale here: a document of type DEED, for a single
//! property, with a stated price of at least $10,000. That leaves out
//! mortgages, sheriff's deeds, transfers within a family for a nominal sum,
//! and deeds that convey many properties at once (which repeat one price on
//! every row and would be counted many times over).
//!
//! A sale is counted in the month the deed is dated, not the month it was
//! recorded. The two can be far apart: the Department of Records fell
//! months behind in 2021 and caught up over the first half of 2022, so
//! counting by recording date shows a slump and then a boom that never
//! happened. In ordinary times nine deeds in ten are recorded within a
//! month of their date and about 96 in 100 within two.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;

use anyhow::{Context, Result, bail};

use crate::catalog::TIME_ZONE;
use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, Series, SourceRef, Status};
use crate::sources::{Cadence, Fetch, FetchCx, RawDoc, Source};

const DATA_URL: &str = "https://opendata-downloads.s3.amazonaws.com/rtt_summary.csv";
const HOME_URL: &str = "https://opendataphilly.org/datasets/real-estate-transfers/";
const SOURCE_NAME: &str = "City of Philadelphia, Department of Records, real estate transfers";
/// Recording was thin before this; the table has only hundreds of deeds a
/// year until the end of the 1990s.
const FIRST_YEAR: i32 = 2000;
const MIN_PRICE: f64 = 10_000.0;
/// Deeds are recorded days or weeks after they are dated, so the newest
/// months keep growing for a while and are marked preliminary.
const PRELIMINARY_MONTHS: usize = 2;
/// A deed dated longer than this before it was recorded is counted when it
/// was recorded: the date is more likely mistyped than the deed that old,
/// and this way a month older than this never changes again.
const OLDEST_BELIEVABLE_YEARS: i32 = 2;
const EXTRACT_HEADER: [&str; 4] = ["month", "deeds", "sales", "median_price"];

pub struct Rtt;

impl Source for Rtt {
    fn id(&self) -> &'static str {
        "rtt"
    }

    fn label(&self) -> &'static str {
        "Property sales and prices in the city"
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
        Cadence::Weekly
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let stamp = cx
            .fetcher
            .head(DATA_URL)?
            .key()
            .context("the server gave no entity tag or date for the file")?;
        if cx.previous.is_some() && cx.marker == Some(stamp.as_str()) {
            return Ok(Fetch::unchanged());
        }
        // The month in progress is not yet whole, so it is left out.
        let today = cx
            .now
            .in_tz(TIME_ZONE)
            .with_context(|| format!("loading time zone {TIME_ZONE}"))?
            .date();
        let this_month = Period::month(i32::from(today.year()), today.month() as u8)?;
        let body = cx.fetcher.open(DATA_URL)?;
        let extract = aggregate(body, this_month).with_context(|| format!("reading {DATA_URL}"))?;
        Ok(Fetch::full(vec![RawDoc {
            name: "rtt_monthly.csv".into(),
            url: DATA_URL.into(),
            bytes: extract,
        }])
        .with_marker(stamp))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        parse_extract(&docs.first().context("the extract is missing")?.bytes)
    }
}

#[derive(Default)]
struct Month {
    /// Distinct deed documents. One deed can fill many rows.
    deeds: HashSet<u64>,
    prices: Vec<f64>,
}

/// The month a timestamp such as `2024-06-26 18:22:03+00` falls in, in the
/// city's time. The timestamps are UTC; five hours earlier is Eastern
/// Standard Time, which is within the hour all year and exact for anything
/// stamped during office hours.
fn month_of(stamp: &str) -> Option<Period> {
    let b = stamp.as_bytes();
    if b.len() < 13 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let year: i16 = stamp.get(0..4)?.parse().ok()?;
    let month: i8 = stamp.get(5..7)?.parse().ok()?;
    let day: i8 = stamp.get(8..10)?.parse().ok()?;
    let hour: u8 = stamp.get(11..13)?.parse().ok()?;
    let mut date = jiff::civil::Date::new(year, month, day).ok()?;
    if hour < 5 {
        date = date.yesterday().ok()?;
    }
    Period::month(i32::from(date.year()), date.month() as u8).ok()
}

/// The month a deed is counted in: the month it is dated, unless that date
/// is missing or cannot be right (after the deed was recorded, or years
/// before), in which case the month it was recorded.
fn sale_month(dated: Option<Period>, recorded: Period) -> Period {
    match dated {
        Some(dated) if dated <= recorded && dated >= recorded.years_back(OLDEST_BELIEVABLE_YEARS) => dated,
        _ => recorded,
    }
}

/// Reduce the bulk file, read as a stream, to monthly figures. Returns a
/// small CSV: month, deeds, sales, median price.
///
/// The months run from [`FIRST_YEAR`] up to, but not including, the last
/// month in which the file has anything recorded (and never as far as
/// `before`, the month in progress). The file is a snapshot taken part way
/// through that last month, so deeds dated in it have mostly not arrived.
pub fn aggregate(input: impl Read, before: Period) -> Result<Vec<u8>> {
    let mut reader = csv::ReaderBuilder::new().flexible(true).from_reader(input);
    let headers = reader.byte_headers().context("reading the header row")?.clone();
    let col = |name: &str| -> Result<usize> {
        headers
            .iter()
            .position(|h| h == name.as_bytes())
            .with_context(|| format!("the file has no {name} column"))
    };
    let (id, kind, price, count, dated, recorded) = (
        col("document_id")?,
        col("document_type")?,
        col("total_consideration")?,
        col("property_count")?,
        col("document_date")?,
        col("recording_date")?,
    );
    let needed = [id, kind, price, count, dated, recorded].into_iter().max().unwrap_or(0);
    let first = Period::Month {
        year: FIRST_YEAR,
        month: 1,
    };

    let mut months: BTreeMap<Period, Month> = BTreeMap::new();
    let mut last_recorded: Option<Period> = None;
    let mut record = csv::ByteRecord::new();
    let (mut rows, mut deeds, mut undated) = (0u64, 0u64, 0u64);
    while reader.read_byte_record(&mut record).context("reading a row")? {
        rows += 1;
        if record.len() <= needed || &record[kind] != b"DEED" {
            continue;
        }
        deeds += 1;
        let text = |i: usize| std::str::from_utf8(&record[i]).unwrap_or("");
        let Some(recorded_in) = month_of(text(recorded)) else {
            undated += 1;
            continue;
        };
        // The table has a few impossible dates, centuries out; they fall
        // outside the window like anything else too old or too new.
        if recorded_in < first || recorded_in >= before {
            continue;
        }
        last_recorded = last_recorded.max(Some(recorded_in));
        let period = sale_month(month_of(text(dated)), recorded_in);
        if period < first {
            continue;
        }
        let month = months.entry(period).or_default();
        if let Ok(document) = text(id).trim().parse::<u64>() {
            month.deeds.insert(document);
        }
        let single = text(count).trim().parse::<f64>().is_ok_and(|n| n == 1.0);
        if single
            && let Ok(amount) = text(price).trim().parse::<f64>()
            && amount >= MIN_PRICE
        {
            month.prices.push(amount);
        }
    }
    if rows == 0 {
        bail!("the file has a header but no rows");
    }
    if deeds == 0 {
        bail!("the file has no rows of type DEED");
    }
    if undated * 100 > deeds {
        bail!("{undated} of {deeds} deeds have no readable recording date");
    }
    let Some(last_recorded) = last_recorded else {
        bail!("no deeds were recorded between {first} and {before}");
    };
    months.retain(|period, _| *period < last_recorded);
    if months.is_empty() {
        bail!("the file's deeds were all recorded in {last_recorded}, which is not a whole month");
    }

    let mut out = csv::Writer::from_writer(Vec::new());
    out.write_record(EXTRACT_HEADER)?;
    for (period, mut month) in months {
        month.prices.sort_by(f64::total_cmp);
        let n = month.prices.len();
        let median = match n {
            0 => String::new(),
            n if n % 2 == 1 => month.prices[n / 2].to_string(),
            n => ((month.prices[n / 2 - 1] + month.prices[n / 2]) / 2.0).to_string(),
        };
        out.write_record([period.to_string(), month.deeds.len().to_string(), n.to_string(), median])?;
    }
    Ok(out.into_inner()?)
}

pub fn parse_extract(bytes: &[u8]) -> Result<Vec<Series>> {
    let mut reader = csv::ReaderBuilder::new().from_reader(bytes);
    let headers = reader.headers().context("reading the header row")?.clone();
    if headers.iter().collect::<Vec<_>>() != EXTRACT_HEADER {
        bail!("this is not an extract written by this source");
    }
    let mut rows: Vec<(Period, [Option<f64>; 3])> = Vec::new();
    for (i, record) in reader.records().enumerate() {
        let record = record.with_context(|| format!("line {}", i + 2))?;
        let period: Period = record[0].parse().with_context(|| format!("line {}", i + 2))?;
        let cell = |c: usize| record.get(c).and_then(|t| t.trim().parse::<f64>().ok());
        rows.push((period, [cell(1), cell(2), cell(3)]));
    }
    if rows.is_empty() {
        bail!("the extract has no rows");
    }
    let settled = rows.len().saturating_sub(PRELIMINARY_MONTHS);

    let specs = [
        ("phl.deeds", "Deeds", "documents"),
        ("phl.sales", "Property sales", "sales"),
        ("phl.sale_price", "Median sale price", "dollars"),
    ];
    Ok(specs
        .iter()
        .enumerate()
        .map(|(c, (id, title, unit))| Series {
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
                url: HOME_URL.into(),
                code: None,
            },
            notes: Vec::new(),
            obs: rows
                .iter()
                .enumerate()
                .map(|(i, (period, values))| match values[c] {
                    Some(v) => Observation {
                        p: *period,
                        v: Some(v),
                        st: if i >= settled { Status::Prelim } else { Status::Final },
                        footnotes: Vec::new(),
                    },
                    None => Observation::missing(*period, Status::NotAvailable),
                })
                .collect(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real file's header, and its first rows.
    const HEAD: &str = include_str!("../../tests/fixtures/rtt/rtt_summary_head.csv");

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    /// A row in the real file's layout with only the columns that matter
    /// set. `dated` is the date on the deed, as a day; empty for none.
    fn deed(id: u64, kind: &str, dated: &str, recorded: &str, price: &str, properties: &str) -> String {
        let header: Vec<&str> = HEAD.lines().next().unwrap().split(',').collect();
        let cells: Vec<String> = header
            .iter()
            .map(|name| match *name {
                "document_id" => id.to_string(),
                "document_type" => kind.to_string(),
                "document_date" if !dated.is_empty() => format!("{dated} 08:00:00+00"),
                "recording_date" => recorded.to_string(),
                "total_consideration" => price.to_string(),
                "property_count" => properties.to_string(),
                "grantors" => "\"SMITH, JANE\"".to_string(),
                _ => String::new(),
            })
            .collect();
        cells.join(",")
    }

    /// A row with no date on the deed, which is counted when it was recorded.
    fn row(id: u64, kind: &str, recorded: &str, price: &str, properties: &str) -> String {
        deed(id, kind, "", recorded, price, properties)
    }

    /// A deed recorded in November 2026, so that the file's last month is
    /// November and October is the newest month reported.
    fn later() -> String {
        row(999, "DEED", "2026-11-20 14:00:00+00", "1.00000000", "1.00000000")
    }

    fn file(rows: &[String]) -> Vec<u8> {
        format!("{}\n{}\n", HEAD.lines().next().unwrap(), rows.join("\n")).into_bytes()
    }

    fn extract_text(rows: &[String]) -> String {
        String::from_utf8(aggregate(&file(rows)[..], m("2026-12")).unwrap()).unwrap()
    }

    #[test]
    fn counts_deeds_and_takes_the_median_of_single_property_sales() {
        let text = extract_text(&[
            row(1, "DEED", "2026-09-05 14:00:00+00", "200000.00000000", "1.00000000"),
            row(2, "DEED", "2026-09-06 14:00:00+00", "300000.00000000", "1.00000000"),
            row(3, "DEED", "2026-09-07 14:00:00+00", "500000.00000000", "1.00000000"),
            // A nominal transfer: a deed, but not a sale.
            row(4, "DEED", "2026-09-08 14:00:00+00", "1.00000000", "1.00000000"),
            // One deed for three properties: one deed, no sale.
            row(5, "DEED", "2026-09-09 14:00:00+00", "900000.00000000", "3.00000000"),
            row(5, "DEED", "2026-09-09 14:00:00+00", "900000.00000000", "3.00000000"),
            row(5, "DEED", "2026-09-09 14:00:00+00", "900000.00000000", "3.00000000"),
            // Not deeds at all.
            row(6, "MORTGAGE", "2026-09-09 14:00:00+00", "250000.00000000", "1.00000000"),
            row(
                7,
                "SHERIFF'S DEED",
                "2026-09-09 14:00:00+00",
                "80000.00000000",
                "1.00000000",
            ),
            row(8, "DEED", "2026-10-02 14:00:00+00", "100000.00000000", "1.00000000"),
            row(9, "DEED", "2026-10-03 14:00:00+00", "400000.00000000", "1.00000000"),
            later(),
        ]);
        assert_eq!(
            text,
            "month,deeds,sales,median_price\n2026-09,5,3,300000\n2026-10,2,2,250000\n"
        );
    }

    #[test]
    fn a_sale_is_counted_in_the_month_on_the_deed_not_the_month_it_was_recorded() {
        let text = extract_text(&[
            // Signed in June, recorded in a backlog-clearing rush in October.
            deed(
                1,
                "DEED",
                "2026-06-12",
                "2026-10-06 14:00:00+00",
                "150000.00000000",
                "1.00000000",
            ),
            deed(
                2,
                "DEED",
                "2026-06-30",
                "2026-07-14 14:00:00+00",
                "250000.00000000",
                "1.00000000",
            ),
            // Dated after it was recorded: impossible, so the recording date stands.
            deed(
                3,
                "DEED",
                "2026-09-02",
                "2026-08-20 14:00:00+00",
                "300000.00000000",
                "1.00000000",
            ),
            // Dated 2006, recorded 2026: far likelier a slip of the key than a
            // twenty-year-old deed, and counted when it was recorded.
            deed(
                4,
                "DEED",
                "2006-08-11",
                "2026-08-21 14:00:00+00",
                "500000.00000000",
                "1.00000000",
            ),
            // No date on the deed at all.
            row(5, "DEED", "2026-08-22 14:00:00+00", "400000.00000000", "1.00000000"),
            // Just under two years late is believed.
            deed(
                6,
                "DEED",
                "2024-09-15",
                "2026-08-25 14:00:00+00",
                "90000.00000000",
                "1.00000000",
            ),
            later(),
        ]);
        assert_eq!(
            text,
            "month,deeds,sales,median_price\n2024-09,1,1,90000\n2026-06,2,2,200000\n2026-08,3,3,400000\n"
        );
        assert_eq!(sale_month(Some(m("2026-06")), m("2026-10")), m("2026-06"));
        assert_eq!(sale_month(Some(m("2026-11")), m("2026-10")), m("2026-10"));
        assert_eq!(sale_month(Some(m("2024-10")), m("2026-10")), m("2024-10"));
        assert_eq!(sale_month(Some(m("2024-09")), m("2026-10")), m("2026-10"));
        assert_eq!(sale_month(None, m("2026-10")), m("2026-10"));
    }

    #[test]
    fn the_last_month_with_anything_recorded_is_left_out_as_unfinished() {
        // The file was cut in the middle of October: its latest recording is
        // there. Deeds dated in October have mostly not arrived, so the
        // month is not reported, however many of them there are so far.
        let text = extract_text(&[
            deed(
                1,
                "DEED",
                "2026-08-30",
                "2026-09-10 14:00:00+00",
                "150000.00000000",
                "1.00000000",
            ),
            deed(
                2,
                "DEED",
                "2026-09-20",
                "2026-10-02 14:00:00+00",
                "250000.00000000",
                "1.00000000",
            ),
            deed(
                3,
                "DEED",
                "2026-10-01",
                "2026-10-09 14:00:00+00",
                "350000.00000000",
                "1.00000000",
            ),
            deed(
                4,
                "DEED",
                "2026-10-03",
                "2026-10-12 14:00:00+00",
                "450000.00000000",
                "1.00000000",
            ),
        ]);
        assert_eq!(
            text,
            "month,deeds,sales,median_price\n2026-08,1,1,150000\n2026-09,1,1,250000\n"
        );
    }

    #[test]
    fn the_window_and_the_citys_clock_decide_which_month_a_deed_is_in() {
        let text = extract_text(&[
            // Recorded at 03:30 UTC on 1 November: still 31 October in Philadelphia.
            row(1, "DEED", "2026-11-01 03:30:00+00", "150000.00000000", "1.00000000"),
            // Too old, in the month still in progress, and an impossible date.
            row(2, "DEED", "1999-12-31 15:00:00+00", "150000.00000000", "1.00000000"),
            row(3, "DEED", "2026-12-02 15:00:00+00", "150000.00000000", "1.00000000"),
            row(4, "DEED", "9798-06-12 10:00:00+00", "150000.00000000", "1.00000000"),
            later(),
        ]);
        assert_eq!(text, "month,deeds,sales,median_price\n2026-10,1,1,150000\n");
        assert_eq!(month_of("2024-06-26 18:22:03+00"), Some(m("2024-06")));
        assert_eq!(month_of("2025-01-01 04:59:00+00"), Some(m("2024-12")));
        assert_eq!(month_of(""), None);
        assert_eq!(month_of("not a date at all"), None);
    }

    #[test]
    fn the_real_files_layout_is_understood() {
        // The saved rows are from the 1980s, so nothing falls in the window,
        // but the header and quoting must be read without complaint.
        let err = aggregate(HEAD.as_bytes(), m("2026-12")).unwrap_err();
        assert!(err.to_string().contains("no deeds were recorded between"), "{err}");
    }

    #[test]
    fn files_that_are_not_the_transfers_table_are_rejected() {
        assert!(aggregate(&b"<html>AccessDenied</html>"[..], m("2026-12")).is_err());
        assert!(aggregate(&b"a,b,c\n1,2,3\n"[..], m("2026-12")).is_err());
        let only_mortgages = file(&[row(1, "MORTGAGE", "2026-10-09 14:00:00+00", "1", "1")]);
        assert!(aggregate(&only_mortgages[..], m("2026-12")).is_err());
    }

    #[test]
    fn the_extract_becomes_three_series_with_the_newest_months_preliminary() {
        let extract = "month,deeds,sales,median_price\n2026-08,10,6,200000\n2026-09,12,7,210000\n2026-10,9,0,\n2026-11,4,2,250000\n";
        let series = parse_extract(extract.as_bytes()).unwrap();
        assert_eq!(series[0].obs.last().unwrap().p, m("2026-11"));
        let ids: Vec<&str> = series.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["phl.deeds", "phl.sales", "phl.sale_price"]);
        let statuses: Vec<Status> = series[1].obs.iter().map(|o| o.st).collect();
        assert_eq!(
            statuses,
            vec![Status::Final, Status::Final, Status::Prelim, Status::Prelim]
        );
        // A month with no sales has no median: a gap, not a zero.
        let october = &series[2].obs[2];
        assert_eq!((october.v, october.st), (None, Status::NotAvailable));
        assert_eq!(series[2].value_at(m("2026-11")), Some(250_000.0));
        assert!(parse_extract(b"month,deeds\n2026-01,5\n").is_err());
    }
}
