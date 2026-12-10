//! City of Philadelphia, Department of Revenue: monthly statements of net
//! tax collections.
//!
//! The city publishes these only as PDFs, one a month, listed on one index
//! page per fiscal year (July to June). Addresses are read off those pages
//! and never constructed; the file names have changed style several times.
//!
//! Each report is a wide table: for every tax, last fiscal year's total, the
//! budget, this month, the same month a year earlier, the fiscal year to
//! date, the year to date a year earlier, and their difference. The number
//! of columns has varied over the years, so a row's columns are found by its
//! own arithmetic rather than by counting from the left: the difference
//! column must equal the two year-to-date columns before it. A row where
//! that does not hold is not read at all.
//!
//! Reports do not arrive for every month on time. July is often skipped and
//! June's comes many months late. Where a month has no report of its own but
//! the reports either side pin it down, it is worked out from them and
//! marked as an estimate:
//!
//! - a month between two reports is the later year-to-date, less that
//!   month's collections, less the earlier year-to-date;
//! - June is last fiscal year's total, as the next year's reports give it,
//!   less the year-to-date through May.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use scraper::{Html, Selector};

use crate::catalog::TIME_ZONE;
use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, Series, SourceRef, Status};
use crate::pdftext;
use crate::sources::{Cadence, Fetch, FetchCx, RawDoc, Source};

const HOME_URL: &str = "https://www.phila.gov/departments/department-of-revenue/reports/";
const SOURCE_NAME: &str = "City of Philadelphia, Department of Revenue, monthly revenue collections";
/// The first fiscal year collected (July 2017 on). Earlier reports use
/// layouts that are not handled.
const FIRST_FISCAL_YEAR: i32 = 2018;

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

pub struct Tax {
    pub key: &'static str,
    pub name: &'static str,
    /// The row's label, as the reports have written it, normalized.
    labels: &'static [&'static str],
    /// Every report since the first has this row.
    required: bool,
}

/// The taxes followed. Each is a total row or a single-line tax that every
/// layout since fiscal 2018 prints in full.
pub const TAXES: [Tax; 6] = [
    Tax {
        key: "wage",
        name: "Wage, earnings and net profits taxes",
        labels: &["TOTAL WAGE,EARNINGS,AND NET PROFIT"],
        required: true,
    },
    Tax {
        key: "birt",
        name: "Business income and receipts tax",
        labels: &["TOTAL BUSINESS INCOME & RECEIPTS TAX"],
        required: true,
    },
    Tax {
        key: "real_estate",
        name: "Real estate tax",
        labels: &["TOTAL REAL ESTATE TAX"],
        required: true,
    },
    Tax {
        key: "transfer",
        name: "Real estate transfer tax",
        labels: &["REAL ESTATE TRANSFER TAX", "REAL PROPERTY TRANSFER TAX"],
        required: true,
    },
    Tax {
        key: "sales",
        name: "Sales tax",
        labels: &["SALES TAX"],
        required: true,
    },
    Tax {
        key: "beverage",
        name: "Beverage tax",
        labels: &["TOTAL PHILADELPHIA BEVERAGE TAX"],
        required: false,
    },
];

fn index_url(fiscal_year: i32) -> String {
    format!("https://www.phila.gov/documents/fy-{fiscal_year}-city-monthly-revenue-collections/")
}

/// The fiscal year a month belongs to: the year in which it ends, on June 30.
pub fn fiscal_year(period: Period) -> i32 {
    match period {
        Period::Month { year, month } if month >= 7 => year + 1,
        other => other.year(),
    }
}

fn is_july(period: Period) -> bool {
    matches!(period, Period::Month { month: 7, .. })
}

pub struct CityRev;

impl Source for CityRev {
    fn id(&self) -> &'static str {
        "cityrev"
    }

    fn label(&self) -> &'static str {
        "City tax collections"
    }

    fn publisher(&self) -> &'static str {
        "City of Philadelphia, Department of Revenue"
    }

    fn home_url(&self) -> &'static str {
        HOME_URL
    }

    fn terms(&self) -> &'static str {
        "Published reports of the City of Philadelphia. Figures are read from PDF tables by this site, not supplied as data."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Daily
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let today = cx
            .now
            .in_tz(TIME_ZONE)
            .with_context(|| format!("loading time zone {TIME_ZONE}"))?
            .date();
        let current = fiscal_year(Period::month(i32::from(today.year()), today.month() as u8)?);

        let mut links: BTreeMap<Period, String> = BTreeMap::new();
        for year in FIRST_FISCAL_YEAR..=current {
            // The page for a fiscal year appears with its first report.
            match cx.fetcher.get_if_exists(&index_url(year))? {
                Some(page) => links.extend(report_links(&String::from_utf8_lossy(&page.bytes))),
                None if year == current => {}
                None => bail!("the index page for fiscal {year} is missing"),
            }
        }
        if links.len() < 12 {
            bail!(
                "found only {} report links; the index pages may have changed",
                links.len()
            );
        }

        // A report is fetched when its month is new or its link has changed.
        // Working a missing month out takes its neighbors, so whenever one
        // report in a fiscal year is fetched, that whole year is, along with
        // the year before, whose June the new year's reports pin down.
        let seen: BTreeMap<String, String> = cx.marker.and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
        let full = cx.starting_over();
        let mut years: Vec<i32> = links
            .iter()
            .filter(|(period, url)| full || seen.get(&period.to_string()) != Some(*url))
            .flat_map(|(period, _)| [fiscal_year(*period) - 1, fiscal_year(*period)])
            .collect();
        years.sort_unstable();
        years.dedup();
        if years.is_empty() {
            return Ok(Fetch::unchanged());
        }

        let wanted: Vec<(&Period, &String)> = links
            .iter()
            .filter(|(p, _)| years.contains(&fiscal_year(**p)))
            .collect();
        let mut docs = Vec::new();
        let mut unreadable = Vec::new();
        for (period, url) in &wanted {
            let text = match cx.fetcher.get_if_exists(url)? {
                Some(got) => pdftext::layout(&got.bytes),
                None => Err(anyhow::anyhow!("the link is dead")),
            };
            match text {
                Ok(text) => docs.push(RawDoc {
                    name: format!("{period}.txt"),
                    url: (*url).clone(),
                    bytes: text.into_bytes(),
                }),
                Err(e) => unreadable.push(format!("{period}: {e:#}")),
            }
        }
        if docs.is_empty() || unreadable.len() * 4 > wanted.len() {
            bail!(
                "{} of {} reports could not be read; first: {}",
                unreadable.len(),
                wanted.len(),
                unreadable.first().map_or("", String::as_str)
            );
        }
        let marker: BTreeMap<String, &String> = links.iter().map(|(p, u)| (p.to_string(), u)).collect();
        Ok(Fetch::of(docs, full).with_marker(serde_json::to_string(&marker)?))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let mut reports: BTreeMap<Period, Report> = BTreeMap::new();
        let mut failures = Vec::new();
        for doc in docs {
            let claimed: Result<Period> = doc
                .name
                .strip_suffix(".txt")
                .context("not a file name this source wrote")
                .and_then(|p| p.parse());
            match claimed
                .and_then(|period| parse_report(&String::from_utf8_lossy(&doc.bytes), period).map(|r| (period, r)))
            {
                Ok((period, report)) => {
                    reports.insert(period, report);
                }
                Err(e) => failures.push(format!("{}: {e:#}", doc.name)),
            }
        }
        let tolerated = if docs.len() <= 3 { 0 } else { docs.len() / 10 };
        if failures.len() > tolerated || reports.is_empty() {
            bail!(
                "{} of {} reports could not be parsed; first: {}",
                failures.len(),
                docs.len(),
                failures.first().map_or("none", String::as_str)
            );
        }
        assemble(&reports)
    }
}

/// Every report link on one fiscal year's index page, by the month in its
/// title, such as "September 2026 City Monthly Revenue Collections".
pub fn report_links(html: &str) -> BTreeMap<Period, String> {
    let document = Html::parse_document(html);
    let (Ok(rows), Ok(titles)) = (Selector::parse("tr.clickable-row"), Selector::parse(".title")) else {
        return BTreeMap::new();
    };
    let mut links = BTreeMap::new();
    for row in document.select(&rows) {
        let Some(href) = row
            .value()
            .attr("data-href")
            .filter(|h| h.to_ascii_lowercase().contains(".pdf"))
        else {
            continue;
        };
        let title: String = row
            .select(&titles)
            .next()
            .map(|t| t.text().collect())
            .unwrap_or_default();
        let mut words = title.split_whitespace();
        let (Some(month), Some(year)) = (words.next(), words.next()) else {
            continue;
        };
        let Some(month) = MONTHS.iter().position(|m| month.eq_ignore_ascii_case(m)) else {
            continue;
        };
        let Ok(year) = year.parse::<i32>() else { continue };
        if let Ok(period) = Period::month(year, month as u8 + 1) {
            links.entry(period).or_insert_with(|| href.trim().to_string());
        }
    }
    links
}

/// One tax's figures from one report, in dollars.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Figures {
    /// The fiscal year before this one, in total.
    pub last_year_total: Option<f64>,
    pub month: f64,
    pub month_year_ago: f64,
    pub to_date: f64,
    pub to_date_year_ago: f64,
}

pub type Report = BTreeMap<&'static str, Figures>;

/// A label reduced to what stays the same between reports: upper case, one
/// space between words, none after a comma, and no footnote marker (the
/// reports hang `*`, `**1` and the like on the end of some labels).
fn normalize(label: &str) -> String {
    let upper = label.to_uppercase();
    let mut words: Vec<&str> = upper.split_whitespace().collect();
    while words.last().is_some_and(|w| w.starts_with('*')) {
        words.pop();
    }
    words.join(" ").replace(", ", ",").trim_end_matches('*').to_string()
}

/// A cell as the reports print it: `1,234`, `(1,234)` for a negative, `-`
/// for zero. Anything else (`N/A`, a percentage, an error) is not a number.
fn cell(token: &str) -> Option<f64> {
    if token == "-" {
        return Some(0.0);
    }
    let (negative, body) = match token.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        Some(inner) => (true, inner),
        None => (false, token),
    };
    let digits = body.replace(',', "");
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let v: f64 = digits.parse().ok()?;
    Some(if negative { -v } else { v })
}

/// The June statement closes the fiscal year and its table is wider. After
/// the month and the year to date come the year's net accruals and the year
/// to date with accruals, each for this year and last, and only then the
/// difference: nine cells in a run. It is known by its arithmetic too: both
/// years' collections plus accruals give the totals with accruals, and the
/// difference is between those.
///
/// What is kept is the month and the year to date as collected, before
/// accruals. Those are the figures every other month's statement gives, and
/// the ones the next year's statements repeat as last year's total.
fn year_end_figures(cells: &[Option<f64>]) -> Option<Figures> {
    (8..cells.len()).find_map(|i| {
        let at = |k: usize| cells[i - 8 + k];
        let (month, month_year_ago, to_date, to_date_year_ago) = (at(0)?, at(1)?, at(2)?, at(3)?);
        let (accrued, accrued_year_ago, with, with_year_ago, difference) = (at(4)?, at(5)?, at(6)?, at(7)?, at(8)?);
        let holds = (to_date + accrued - with).abs() <= 2.0
            && (to_date_year_ago + accrued_year_ago - with_year_ago).abs() <= 2.0
            && (with - with_year_ago - difference).abs() <= 2.0;
        holds.then_some(Figures {
            // The leading columns here are the budget and an estimate.
            last_year_total: None,
            month,
            month_year_ago,
            to_date,
            to_date_year_ago,
        })
    })
}

/// Find a row's columns by its own arithmetic. Somewhere along the row are
/// five cells in a run: this month, the same month a year ago, the year to
/// date, the year to date a year ago, and the difference of those last two.
fn figures(cells: &[Option<f64>]) -> Option<Figures> {
    // Tried first, because the last five cells of a year-end row also pass
    // the test below, and would be read as accruals for the month.
    if let Some(year_end) = year_end_figures(cells) {
        return Some(year_end);
    }
    (4..cells.len()).find_map(|i| {
        let (month, month_year_ago, to_date, to_date_year_ago, difference) =
            (cells[i - 4]?, cells[i - 3]?, cells[i - 2]?, cells[i - 1]?, cells[i]?);
        // Printed figures are rounded to the dollar, so allow for that.
        ((to_date - to_date_year_ago - difference).abs() <= 2.0).then_some(Figures {
            last_year_total: cells.first().copied().flatten().filter(|_| i >= 6),
            month,
            month_year_ago,
            to_date,
            to_date_year_ago,
        })
    })
}

/// The followed taxes' figures from one report's text.
pub fn parse_report(text: &str, claimed: Period) -> Result<Report> {
    // The column heading names the month: "MONTH OF SEPTEMBER".
    let upper = text.to_uppercase();
    let printed = upper
        .split("MONTH OF")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .context("the report has no MONTH OF heading")?;
    let Period::Month { month, .. } = claimed else {
        bail!("reports are monthly");
    };
    if !printed.eq_ignore_ascii_case(MONTHS[usize::from(month) - 1]) {
        bail!(
            "the link is for {} but the report inside is for the month of {}",
            claimed.label(),
            printed.to_lowercase()
        );
    }

    let mut report = Report::new();
    for line in text.lines() {
        let line = line.trim();
        // Columns are separated by runs of spaces; a label has single ones.
        let Some(split) = line.find("  ") else { continue };
        let label = normalize(&line[..split]);
        let Some(tax) = TAXES.iter().find(|t| t.labels.contains(&label.as_str())) else {
            continue;
        };
        if report.contains_key(tax.key) {
            continue; // the first such row is the General Fund's
        }
        let cells: Vec<Option<f64>> = line[split..].split_whitespace().map(cell).collect();
        let found = figures(&cells).with_context(|| {
            format!(
                "the row for {} does not add up as a row of this table should, so it was not read",
                tax.name.to_lowercase()
            )
        })?;
        report.insert(tax.key, found);
    }
    if let Some(missing) = TAXES.iter().find(|t| t.required && !report.contains_key(t.key)) {
        bail!("the report has no row for {}", missing.name.to_lowercase());
    }
    Ok(report)
}

/// Turn a set of reports into series, working out the months that have no
/// report of their own where the reports around them allow.
pub fn assemble(reports: &BTreeMap<Period, Report>) -> Result<Vec<Series>> {
    // The reports must agree with one another: each year-to-date is the one
    // before plus the month. If many pairs disagree, the columns are being
    // misread and nothing here should be trusted.
    let (mut checked, mut wrong) = (0, 0);
    for (period, report) in reports {
        if is_july(*period) {
            continue;
        }
        let Some(before) = reports.get(&period.prev()) else {
            continue;
        };
        for (key, now) in report {
            if let Some(then) = before.get(key) {
                checked += 1;
                if (now.to_date - then.to_date - now.month).abs() > 5.0 {
                    wrong += 1;
                }
            }
        }
    }
    if checked >= 4 && wrong * 4 > checked {
        bail!(
            "{wrong} of {checked} year-to-date figures do not follow from the month before; the columns are being misread"
        );
    }

    let mut out = Vec::new();
    for tax in &TAXES {
        let have: BTreeMap<Period, Figures> = reports
            .iter()
            .filter_map(|(p, r)| r.get(tax.key).map(|f| (*p, *f)))
            .collect();
        if have.is_empty() {
            continue;
        }
        let mut monthly: BTreeMap<Period, Observation> =
            have.iter().map(|(p, f)| (*p, Observation::new(*p, f.month))).collect();

        // A month with no report, pinned down by the report after it.
        for (period, after) in &have {
            let missing = period.prev();
            if is_july(*period) || have.contains_key(&missing) {
                continue;
            }
            let before = if is_july(missing) {
                Some(0.0)
            } else {
                have.get(&missing.prev()).map(|f| f.to_date)
            };
            if let Some(before) = before {
                monthly.insert(missing, estimate(missing, after.to_date - after.month - before));
            }
        }
        // June, from the next fiscal year's statement of last year's total.
        for (period, figures) in &have {
            let june = Period::Month {
                year: fiscal_year(*period) - 1,
                month: 6,
            };
            if monthly.contains_key(&june) {
                continue;
            }
            if let (Some(total), Some(may)) = (figures.last_year_total, have.get(&june.prev())) {
                monthly.insert(june, estimate(june, total - may.to_date));
            }
        }

        let reported = |title: &str, suffix: &str, pick: fn(&Figures) -> f64| {
            series(
                tax,
                suffix,
                title,
                have.iter().map(|(p, f)| Observation::new(*p, pick(f))).collect(),
            )
        };
        out.push(series(
            tax,
            "",
            "collections in the month",
            monthly.into_values().collect(),
        ));
        out.push(reported("collections, fiscal year to date", ".to_date", |f| f.to_date));
        out.push(reported(
            "collections in the same month a year earlier",
            ".month_year_ago",
            |f| f.month_year_ago,
        ));
        out.push(reported(
            "collections, fiscal year to date a year earlier",
            ".to_date_year_ago",
            |f| f.to_date_year_ago,
        ));
    }
    Ok(out)
}

fn estimate(period: Period, value: f64) -> Observation {
    Observation {
        p: period,
        v: Some(value),
        st: Status::Estimated,
        footnotes: Vec::new(),
    }
}

fn series(tax: &Tax, suffix: &str, what: &str, obs: Vec<Observation>) -> Series {
    Series {
        id: format!("cityrev.{}{suffix}", tax.key),
        title: format!("{}: {what}", tax.name),
        geo: Geo {
            kind: GeoKind::City,
            code: "4260000".into(),
            name: "City of Philadelphia".into(),
        },
        freq: Freq::Monthly,
        unit: "dollars".into(),
        adjust: Adjust::None,
        source: SourceRef {
            name: SOURCE_NAME.into(),
            url: HOME_URL.into(),
            code: None,
        },
        notes: Vec::new(),
        obs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JAN_2018: &str = include_str!("../../tests/fixtures/cityrev/2018-01.txt");
    const MAR_2020: &str = include_str!("../../tests/fixtures/cityrev/2020-03.txt");
    const AUG_2026: &str = include_str!("../../tests/fixtures/cityrev/2026-08.txt");
    const SEP_2026: &str = include_str!("../../tests/fixtures/cityrev/2026-09.txt");
    const JUN_2025: &str = include_str!("../../tests/fixtures/cityrev/2025-06.txt");
    const FY2027: &str = include_str!("../../tests/fixtures/cityrev/fy2027.html");
    const FY2018: &str = include_str!("../../tests/fixtures/cityrev/fy2018.html");

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    #[test]
    fn index_pages_give_a_link_for_each_month_in_their_titles() {
        let links = report_links(FY2027);
        assert_eq!(links.len(), 2);
        assert_eq!(
            links[&m("2026-09")],
            "https://www.phila.gov/media/20261102105548/City-revenue-collections-September-2026-report.pdf"
        );
        // An older page, with an older style of file name: July 2017 to June 2018.
        let old = report_links(FY2018);
        assert_eq!(old.len(), 12);
        assert_eq!(old.keys().next(), Some(&m("2017-07")));
        assert_eq!(old.keys().next_back(), Some(&m("2018-06")));
        assert!(old[&m("2018-03")].ends_with("General-Comparative-Stmts-201803-v2.pdf"));
        assert!(old.keys().all(|p| fiscal_year(*p) == 2018));
        assert!(report_links("<html><body>Request Rejected</body></html>").is_empty());
    }

    #[test]
    fn reads_the_current_layout() {
        let report = parse_report(SEP_2026, m("2026-09")).unwrap();
        let wage = report["wage"];
        assert_eq!(wage.month, 212_232_581.0);
        assert_eq!(wage.month_year_ago, 202_622_012.0);
        assert_eq!(wage.to_date, 681_930_616.0);
        assert_eq!(wage.to_date_year_ago, 652_027_983.0);
        assert_eq!(wage.last_year_total, Some(2_846_248_138.0));
        assert_eq!(report["birt"].month, 48_561_652.0);
        assert_eq!(report["sales"].month, 19_711_848.0);
        assert_eq!(report["transfer"].to_date, 87_505_612.0);
        assert_eq!(report["real_estate"].month, 12_168_405.0);
        assert_eq!(report["beverage"].month, 5_834_480.0);
    }

    #[test]
    fn reads_the_older_layouts() {
        let report = parse_report(MAR_2020, m("2020-03")).unwrap();
        assert_eq!(report["wage"].month, 195_076_628.0);
        assert_eq!(report["wage"].to_date, 1_674_569_909.0);
        assert_eq!(report["transfer"].month, 47_435_059.0);
        let report = parse_report(JAN_2018, m("2018-01")).unwrap();
        assert_eq!(report["birt"].month, 29_380_226.0);
        assert_eq!(report["sales"].to_date, 120_557_948.0);
        // The beverage tax was new: its year-ago columns are zero, not blank.
        assert_eq!(report["beverage"].month, 6_530_970.0);
        assert_eq!(report["beverage"].to_date_year_ago, 0.0);
    }

    #[test]
    fn consecutive_reports_agree_with_each_other() {
        // Each year-to-date is the one before plus the month, to the dollar
        // or two that rounding allows.
        let august = parse_report(AUG_2026, m("2026-08")).unwrap();
        let september = parse_report(SEP_2026, m("2026-09")).unwrap();
        for tax in &TAXES {
            let (a, s) = (august[tax.key], september[tax.key]);
            assert!(
                (s.to_date - a.to_date - s.month).abs() <= 2.0,
                "{}: {} - {} != {}",
                tax.key,
                s.to_date,
                a.to_date,
                s.month
            );
        }
    }

    #[test]
    fn a_report_for_another_month_or_with_a_row_that_does_not_add_up_is_refused() {
        let err = parse_report(SEP_2026, m("2026-08")).unwrap_err();
        assert_eq!(
            err.to_string(),
            "the link is for August 2026 but the report inside is for the month of september"
        );
        // Change the sales tax row's year-to-date: its difference column no
        // longer follows, so the row is refused rather than read wrongly.
        let broken = SEP_2026.replace("104,071,057", "104,071,999");
        let err = parse_report(&broken, m("2026-09")).unwrap_err();
        assert!(err.to_string().contains("sales tax does not add up"), "{err}");
        let missing = SEP_2026.replace("REAL ESTATE TRANSFER TAX", "DEED TRANSFER TAX");
        assert!(
            parse_report(&missing, m("2026-09"))
                .unwrap_err()
                .to_string()
                .contains("no row for real estate transfer tax")
        );
        assert!(parse_report("<html>Not Found</html>", m("2026-09")).is_err());
    }

    #[test]
    fn the_june_statement_with_its_accrual_columns_is_read_before_accruals() {
        let report = parse_report(JUN_2025, m("2025-06")).unwrap();
        let wage = report["wage"];
        // "MONTH OF JUNE", not the net accruals four columns to the right.
        assert_eq!(wage.month, 216_353_226.0);
        assert_eq!(wage.month_year_ago, 208_906_740.0);
        // The year to date as collected; with accruals it is 2,750,252,148.
        assert_eq!(wage.to_date, 2_748_125_185.0);
        assert_eq!(wage.to_date_year_ago, 2_609_351_450.0);
        assert_eq!(wage.last_year_total, None, "this layout leads with the budget instead");
        assert_eq!(report["birt"].month, 47_455_052.0);
        assert_eq!(report["birt"].to_date, 754_824_126.0);
        assert_eq!(report.len(), TAXES.len());
    }

    #[test]
    fn a_year_end_row_is_told_from_an_ordinary_one_by_its_sums() {
        let cells = |text: &str| -> Vec<Option<f64>> { text.split_whitespace().map(cell).collect() };
        // Business tax, June 2021: collections, less a large accrual back
        // to the year before, give the total with accruals.
        let june = cells(
            "464,321,000 516,747,000 14,077,790 4,472,286 811,720,073 265,034,665 (270,121,257) 269,204,799 \
             541,598,816 534,239,464 7,359,352 N/A",
        );
        let found = figures(&june).unwrap();
        assert_eq!((found.month, found.to_date), (14_077_790.0, 811_720_073.0));
        assert_eq!(
            (found.month_year_ago, found.to_date_year_ago),
            (4_472_286.0, 265_034_665.0)
        );
        // The same tax in October 2021, in the ordinary layout.
        let october = cells(
            "811,720,073 521,199,000 21,105,208 34,550,310 70,682,930 347,281,647 (276,598,716) 450,516,070 13.56%",
        );
        let found = figures(&october).unwrap();
        assert_eq!((found.month, found.to_date), (21_105_208.0, 70_682_930.0));
        assert_eq!(found.last_year_total, Some(811_720_073.0));
    }

    #[test]
    fn footnote_markers_on_a_label_do_not_hide_the_row() {
        assert_eq!(
            normalize("TOTAL BUSINESS INCOME & RECEIPTS TAX **1"),
            "TOTAL BUSINESS INCOME & RECEIPTS TAX"
        );
        assert_eq!(normalize("TOTAL TAX REVENUE *"), "TOTAL TAX REVENUE");
        assert_eq!(
            normalize("Total  Wage, Earnings, and Net Profit"),
            "TOTAL WAGE,EARNINGS,AND NET PROFIT"
        );
        // As the autumn 2020 statements print the business tax row.
        let marked = SEP_2026.replace(
            "TOTAL BUSINESS INCOME & RECEIPTS TAX   ",
            "TOTAL BUSINESS INCOME & RECEIPTS TAX **1",
        );
        assert_ne!(marked, SEP_2026, "the fixture has the row this test rewrites");
        assert_eq!(parse_report(&marked, m("2026-09")).unwrap()["birt"].month, 48_561_652.0);
    }

    #[test]
    fn cells_and_rows_are_read_as_printed() {
        assert_eq!(cell("1,234"), Some(1234.0));
        assert_eq!(cell("(1,013)"), Some(-1013.0));
        assert_eq!(cell("-"), Some(0.0));
        assert_eq!(cell("0"), Some(0.0));
        assert_eq!(cell("N/A"), None);
        assert_eq!(cell("3.19%"), None);
        assert_eq!(cell("#DIV/0!"), None);
        // Nine columns, then ten (an extra estimate column), then a row whose
        // budget cell is N/A: the figures are found in each.
        let nine = [100.0, 200.0, 5.0, 4.0, 30.0, 25.0, 5.0, 170.0, 15.0].map(Some);
        let got = figures(&nine).unwrap();
        assert_eq!((got.month, got.to_date, got.last_year_total), (5.0, 30.0, Some(100.0)));
        let ten = [100.0, 200.0, 210.0, 5.0, 4.0, 30.0, 25.0, 5.0, 170.0, 15.0].map(Some);
        assert_eq!(figures(&ten).unwrap().month, 5.0);
        let with_gap = [
            Some(100.0),
            None,
            Some(5.0),
            Some(4.0),
            Some(30.0),
            Some(25.0),
            Some(5.0),
        ];
        assert_eq!(figures(&with_gap).unwrap().to_date_year_ago, 25.0);
        assert!(figures(&[Some(1.0), Some(2.0), Some(3.0), Some(4.0), Some(99.0)]).is_none());
    }

    fn figures_of(month: f64, to_date: f64, last_year_total: Option<f64>) -> Report {
        TAXES
            .iter()
            .map(|t| {
                (
                    t.key,
                    Figures {
                        last_year_total,
                        month,
                        month_year_ago: 1.0,
                        to_date,
                        to_date_year_ago: 2.0,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn a_skipped_july_is_worked_out_from_augusts_report() {
        // No July report. August: 60 in the month, 100 for the year so far.
        let mut reports = BTreeMap::new();
        reports.insert(m("2026-08"), figures_of(60.0, 100.0, None));
        let series = assemble(&reports).unwrap();
        let wage = series.iter().find(|s| s.id == "cityrev.wage").unwrap();
        let got: Vec<_> = wage.obs.iter().map(|o| (o.p.to_string(), o.v, o.st)).collect();
        assert_eq!(
            got,
            vec![
                ("2026-07".to_string(), Some(40.0), Status::Estimated),
                ("2026-08".to_string(), Some(60.0), Status::Final),
            ]
        );
    }

    #[test]
    fn a_month_between_two_reports_and_a_late_june_are_worked_out() {
        let mut reports = BTreeMap::new();
        // Fiscal 2026: reports through March, none for April, then May.
        reports.insert(m("2026-03"), figures_of(10.0, 900.0, None));
        reports.insert(m("2026-05"), figures_of(30.0, 950.0, None));
        // Fiscal 2027's first report says fiscal 2026 came to 1,000 in all.
        reports.insert(m("2026-08"), figures_of(60.0, 100.0, Some(1000.0)));
        let series = assemble(&reports).unwrap();
        let wage = series.iter().find(|s| s.id == "cityrev.wage").unwrap();
        let value = |p: &str| wage.obs.iter().find(|o| o.p == m(p)).map(|o| (o.v, o.st));
        // April: May's year-to-date, less May, less March's year-to-date.
        assert_eq!(value("2026-04"), Some((Some(20.0), Status::Estimated)));
        // June: the year's total less the year-to-date through May.
        assert_eq!(value("2026-06"), Some((Some(50.0), Status::Estimated)));
        assert_eq!(value("2026-07"), Some((Some(40.0), Status::Estimated)));
        assert_eq!(value("2026-05"), Some((Some(30.0), Status::Final)));
        // The year-to-date series holds only what the reports themselves say.
        let to_date = series.iter().find(|s| s.id == "cityrev.wage.to_date").unwrap();
        assert_eq!(to_date.obs.len(), 3);
    }

    #[test]
    fn reports_that_contradict_each_other_throughout_are_refused() {
        let mut reports = BTreeMap::new();
        reports.insert(m("2026-08"), figures_of(60.0, 100.0, None));
        // September's year-to-date should be 100 plus its month.
        reports.insert(m("2026-09"), figures_of(10.0, 500.0, None));
        let err = assemble(&reports).unwrap_err();
        assert!(err.to_string().contains("columns are being misread"), "{err}");
    }

    #[test]
    fn real_reports_become_series() {
        let docs: Vec<RawDoc> = [("2026-08", AUG_2026), ("2026-09", SEP_2026)]
            .iter()
            .map(|(p, text)| RawDoc {
                name: format!("{p}.txt"),
                url: String::new(),
                bytes: text.as_bytes().to_vec(),
            })
            .collect();
        let series = CityRev.parse(&docs).unwrap();
        assert_eq!(series.len(), TAXES.len() * 4);
        let wage = series.iter().find(|s| s.id == "cityrev.wage").unwrap();
        // July 2026 had no report; it is August's year-to-date less August.
        let july = wage.obs.iter().find(|o| o.p == m("2026-07")).unwrap();
        assert_eq!(july.st, Status::Estimated);
        assert!(july.v.unwrap() > 200_000_000.0, "{:?}", july.v);
        assert_eq!(wage.value_at(m("2026-09")), Some(212_232_581.0));
        assert_eq!(fiscal_year(m("2026-09")), 2027);
        assert_eq!(fiscal_year(m("2026-06")), 2026);
    }
}
