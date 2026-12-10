//! Philadelphia International Airport, monthly Aviation Activity Reports:
//! passengers, aircraft movements, and mail and freight tonnage.
//!
//! The airport publishes one PDF a month, linked from a single index page
//! that goes back to 2011. The file names follow at least three patterns and
//! include typos and revisions, so an address is never constructed: every
//! link is read off the index page, and the month printed inside each report
//! must match the month its link claims.
//!
//! The reports are one-page tables exported from a spreadsheet. Each line is
//! a label followed by numbers, and the first number is always the month's
//! own figure, in every layout the airport has used. A report is accepted
//! only if its own arithmetic holds: domestic plus international passengers
//! must equal the total.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use scraper::{ElementRef, Html, Node};

use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, Series, SourceRef, Status};
use crate::pdftext;
use crate::sources::{Cadence, Fetch, FetchCx, RawDoc, Source};

const INDEX_URL: &str = "https://www.phl.org/business/reports/activity-reports";
const SITE: &str = "https://www.phl.org";
const SOURCE_NAME: &str = "Philadelphia International Airport, Aviation Activity Reports";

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

/// What is read from each report: series key, title, unit, and the labels
/// the row has carried over the years (matched after normalizing).
const MEASURES: [(&str, &str, &str, &[&str]); 6] = [
    (
        "passengers",
        "Passengers, arriving and departing",
        "passengers",
        &["total passenger traffic"],
    ),
    (
        "domestic",
        "Passengers on domestic flights",
        "passengers",
        &["sub-total domestic passengers"],
    ),
    (
        "international",
        "Passengers on international flights",
        "passengers",
        &["sub-total international passengers"],
    ),
    (
        "movements",
        "Takeoffs and landings",
        "aircraft movements",
        &["total plane movements"],
    ),
    ("mail", "Air mail", "tons", &["total air mail"]),
    (
        "freight",
        "Air freight",
        "tons",
        &["total air cargo", "total air freight"],
    ),
];

pub struct Airport;

impl Source for Airport {
    fn id(&self) -> &'static str {
        "airport"
    }

    fn label(&self) -> &'static str {
        "Airport passengers, flights and cargo"
    }

    fn publisher(&self) -> &'static str {
        "Philadelphia International Airport"
    }

    fn home_url(&self) -> &'static str {
        INDEX_URL
    }

    fn terms(&self) -> &'static str {
        "Published reports of the City of Philadelphia Department of Aviation. Cite the airport as the source."
    }

    fn cadence(&self) -> Cadence {
        Cadence::Daily
    }

    fn fetch(&self, cx: &mut FetchCx<'_>) -> Result<Fetch> {
        let index = cx.fetcher.get(INDEX_URL)?;
        let links = report_links(&String::from_utf8_lossy(&index.bytes))?;
        // The marker is the links already dealt with, by month. A month is
        // fetched when it is new or its links have changed, which is how the
        // airport publishes a revision.
        let seen: BTreeMap<String, String> = cx.marker.and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
        let full = cx.starting_over();
        let marker: BTreeMap<String, String> = links.iter().map(|(p, urls)| (p.to_string(), urls.join(" "))).collect();
        let wanted: Vec<(&Period, &Vec<String>)> = links
            .iter()
            .filter(|(period, _)| full || seen.get(&period.to_string()) != marker.get(&period.to_string()))
            .collect();
        if wanted.is_empty() {
            return Ok(Fetch::unchanged());
        }

        let mut docs = Vec::new();
        let mut unreadable = Vec::new();
        for (period, candidates) in &wanted {
            // The page sometimes links a month to another year's report as
            // well as its own. The first link whose report says it is for
            // this month is the one; a dead link is passed over.
            let mut found = None;
            let mut problem = String::from("no link");
            for url in *candidates {
                let text = match cx.fetcher.get_if_exists(url)? {
                    Some(got) => pdftext::layout(&got.bytes),
                    None => Err(anyhow::anyhow!("the link is dead")),
                };
                match text {
                    Ok(text) if printed_month(&text) == Some(**period) => {
                        found = Some((url.clone(), text));
                        break;
                    }
                    Ok(_) => problem = "the linked report is for another month".into(),
                    Err(e) => problem = format!("{e:#}"),
                }
            }
            match found {
                Some((url, text)) => docs.push(RawDoc {
                    name: format!("{period}.txt"),
                    url,
                    bytes: text.into_bytes(),
                }),
                None => unreadable.push(format!("{period}: {problem}")),
            }
        }
        // A few bad links in fifteen years of reports are expected. Most of
        // them failing means something else is wrong, such as no pdftotext.
        if docs.is_empty() || unreadable.len() * 4 > wanted.len() {
            bail!(
                "{} of {} reports could not be read; first: {}",
                unreadable.len(),
                wanted.len(),
                unreadable.first().map_or("", String::as_str)
            );
        }
        Ok(Fetch::of(docs, full).with_marker(serde_json::to_string(&marker)?))
    }

    fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
        let mut months: BTreeMap<Period, Report> = BTreeMap::new();
        let mut failures = Vec::new();
        for doc in docs {
            let claimed: Result<Period> = doc
                .name
                .strip_suffix(".txt")
                .context("not a file name this source wrote")
                .and_then(|p| p.parse());
            match claimed
                .and_then(|period| parse_report(&String::from_utf8_lossy(&doc.bytes), period).map(|v| (period, v)))
            {
                Ok((period, values)) => {
                    months.insert(period, values);
                }
                Err(e) => failures.push(format!("{}: {e:#}", doc.name)),
            }
        }
        // Old reports with a quirk are skipped and leave a gap. A new report
        // that will not parse is news, and fails the run so that it shows.
        let tolerated = if docs.len() <= 3 { 0 } else { docs.len() / 10 };
        if failures.len() > tolerated || months.is_empty() {
            bail!(
                "{} of {} reports could not be parsed; first: {}",
                failures.len(),
                docs.len(),
                failures.first().map_or("none", String::as_str)
            );
        }

        let series = |key: &str, title: &str, unit: &str, pick: &dyn Fn(&Report) -> Option<f64>| Series {
            id: format!("phl.air.{key}"),
            title: title.into(),
            geo: Geo {
                kind: GeoKind::Facility,
                code: "PHL".into(),
                name: "Philadelphia International Airport".into(),
            },
            freq: Freq::Monthly,
            unit: unit.into(),
            adjust: Adjust::None,
            source: SourceRef {
                name: SOURCE_NAME.into(),
                url: INDEX_URL.into(),
                code: None,
            },
            notes: Vec::new(),
            obs: months
                .iter()
                .map(|(p, report)| match pick(report) {
                    Some(v) => Observation::new(*p, v),
                    None => Observation::missing(*p, Status::NotAvailable),
                })
                .collect(),
        };
        let mut out: Vec<Series> = MEASURES
            .iter()
            .enumerate()
            .map(|(i, (key, title, unit, _))| series(key, title, unit, &move |r| Some(r.month[i])))
            .collect();
        // Mail and freight together, which later reports also print.
        out.push(series("cargo", "Air cargo, mail and freight together", "tons", &|r| {
            Some(((r.month[MAIL] + r.month[FREIGHT]) * 10.0).round() / 10.0)
        }));
        // The running total for the calendar year, as each report prints it.
        // Kept so that a month with no report can be worked out from the
        // reports either side of it; see `fill_from_year_to_date`.
        for (i, (key, title, unit, _)) in MEASURES.iter().enumerate() {
            out.push(series(
                &format!("{key}.to_date"),
                &format!("{title}, calendar year to date"),
                unit,
                &move |r| r.to_date[i],
            ));
        }
        Ok(out)
    }

    fn finish(&self, series: &mut [Series]) {
        fill_from_year_to_date(series);
    }
}

/// Work out each month that has no readable report from the reports either
/// side of it: the year-to-date total in the next month's report, less that
/// month's own figure, less the year-to-date total a month before the gap.
/// The result is marked as estimated. It is exact unless the airport revised
/// an earlier month in between.
///
/// A December gap cannot be filled this way, because the running total
/// starts again in January. A month is filled only if every measure can be
/// worked out and the passenger figures still add up.
pub fn fill_from_year_to_date(series: &mut [Series]) {
    let find = |id: &str| series.iter().position(|s| s.id == id);
    let Some(indexes) = MEASURES
        .iter()
        .map(|(key, ..)| {
            Some((
                find(&format!("phl.air.{key}"))?,
                find(&format!("phl.air.{key}.to_date"))?,
            ))
        })
        .collect::<Option<Vec<(usize, usize)>>>()
    else {
        return;
    };

    let mut worked: BTreeMap<Period, [Option<f64>; MEASURES.len()]> = BTreeMap::new();
    for (i, (monthly, to_date)) in indexes.iter().enumerate() {
        let (monthly, to_date) = (&series[*monthly], &series[*to_date]);
        for o in &monthly.obs {
            // An earlier estimate is worked out afresh, so the answer
            // depends only on the reports.
            if o.v.is_some() && o.st != Status::Estimated {
                continue;
            }
            let Period::Month { month, .. } = o.p else { continue };
            let next = o.p.next();
            let before = if month == 1 {
                Some(0.0)
            } else {
                to_date.value_at(o.p.prev())
            };
            let (Some(after), Some(total_after), Some(before)) =
                (monthly.value_at(next), to_date.value_at(next), before)
            else {
                continue;
            };
            let value = ((total_after - after - before) * 10.0).round() / 10.0;
            if month != 12 && value > 0.0 {
                worked.entry(o.p).or_default()[i] = Some(value);
            }
        }
    }

    let cargo = find("phl.air.cargo");
    for (period, values) in worked {
        let Some(values) = values.iter().copied().collect::<Option<Vec<f64>>>() else {
            continue;
        };
        if (values[1] + values[2] - values[0]).abs() > 2.0 {
            continue;
        }
        let mut set = |index: usize, value: f64| {
            if let Some(o) = series[index].obs.iter_mut().find(|o| o.p == period) {
                o.v = Some(value);
                o.st = Status::Estimated;
            }
        };
        for (i, (monthly, _)) in indexes.iter().enumerate() {
            set(*monthly, values[i]);
        }
        if let Some(cargo) = cargo {
            set(cargo, ((values[MAIL] + values[FREIGHT]) * 10.0).round() / 10.0);
        }
    }
}

/// Every report link on the index page, by the month it claims to be for.
/// A month can have more than one: the page has a few stray links that sit
/// under one month and point at another year's report, so which link is
/// right is settled later, by the month printed in the report itself.
///
/// The page is a table per year: a cell holding the year, then rows of links
/// whose text is a month. Reading it in document order, a link belongs to
/// the last year seen before it. Links with no month in their text are
/// skipped; the page has a few stray empty ones.
pub fn report_links(html: &str) -> Result<BTreeMap<Period, Vec<String>>> {
    let document = Html::parse_document(html);
    let mut links: BTreeMap<Period, Vec<String>> = BTreeMap::new();
    let mut year: Option<i32> = None;
    for node in document.root_element().descendants() {
        match node.value() {
            Node::Text(text) => {
                let t = clean(text);
                if t.len() == 4
                    && let Ok(y) = t.parse::<i32>()
                    && (2000..2100).contains(&y)
                {
                    year = Some(y);
                }
            }
            Node::Element(element) if element.name() == "a" => {
                let (Some(href), Some(year)) = (element.attr("href"), year) else {
                    continue;
                };
                if !href.to_ascii_lowercase().contains(".pdf") {
                    continue;
                }
                let Some(anchor) = ElementRef::wrap(node) else { continue };
                let label = clean(&anchor.text().collect::<String>()).to_lowercase();
                let Some(month) = MONTHS
                    .iter()
                    .position(|m| label.len() >= 3 && m.starts_with(label.as_str()))
                else {
                    continue;
                };
                let period = Period::month(year, month as u8 + 1)?;
                let url = absolute(href);
                let candidates = links.entry(period).or_default();
                if !candidates.contains(&url) {
                    candidates.push(url);
                }
            }
            _ => {}
        }
    }
    if links.len() < 12 {
        bail!(
            "found only {} report links on the index page; its layout may have changed",
            links.len()
        );
    }
    Ok(links)
}

/// Text with the page's invisible characters removed.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{200b}' | '\u{feff}'))
        .collect::<String>()
        .replace('\u{a0}', " ")
        .trim()
        .to_string()
}

/// A link as written on the page (sometimes with stray spaces or doubled
/// slashes) as a full address.
fn absolute(href: &str) -> String {
    let href = href.trim();
    let (base, path) = match href.split_once("://") {
        Some((scheme, rest)) => match rest.split_once('/') {
            Some((host, path)) => (format!("{scheme}://{host}"), format!("/{path}")),
            None => (format!("{scheme}://{rest}"), String::new()),
        },
        None => (SITE.to_string(), format!("/{}", href.trim_start_matches('/'))),
    };
    let mut tidy = String::with_capacity(path.len());
    for c in path.chars() {
        if c == '/' && tidy.ends_with('/') {
            continue;
        }
        tidy.push(c);
    }
    format!("{base}{tidy}")
}

/// A label reduced to what stays the same between layouts: lower case, one
/// space between words, and no unit in parentheses.
fn normalize(label: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in label.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            _ if depth == 0 => out.push(c.to_ascii_lowercase()),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A number as the reports print it: `2,711,663` or `1,501.0`.
fn number(token: &str) -> Option<f64> {
    let digits = token.replace(',', "");
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    digits.parse().ok()
}

/// Where mail and freight sit in [`MEASURES`].
const MAIL: usize = 4;
const FREIGHT: usize = 5;

/// One report's figures, each array in the order of [`MEASURES`].
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// The month's own figures.
    pub month: [f64; MEASURES.len()],
    /// The calendar year's running totals through this month, where the row
    /// could be read with confidence.
    pub to_date: [Option<f64>; MEASURES.len()],
}

/// The year-to-date figure among a row's numbers. The older layout prints
/// the month and the year to date, then two percentages; the newer one
/// prints the month, the same month a year before, the year to date and
/// last year's to date, with percentages between. Percentages are not
/// counted here, so a row has two numbers or four. Anything else is not a
/// layout this knows, and gives no figure rather than a guessed one.
fn year_to_date(numbers: &[f64]) -> Option<f64> {
    let (month, to_date) = match numbers {
        [month, to_date] => (*month, *to_date),
        [month, _, to_date, _] => (*month, *to_date),
        _ => return None,
    };
    (to_date >= month).then_some(to_date)
}

/// One report's figures from its text.
pub fn parse_report(text: &str, claimed: Period) -> Result<Report> {
    let printed = printed_month(text).context("the report does not say which month it is for")?;
    if printed != claimed {
        bail!(
            "the link is for {} but the report inside is for {}",
            claimed.label(),
            printed.label()
        );
    }

    let mut values = [f64::NAN; MEASURES.len()];
    let mut to_date = [None; MEASURES.len()];
    for line in text.lines() {
        // Columns are separated by runs of spaces; a label has single ones.
        let line = line.trim();
        let Some(split) = line.find("  ") else { continue };
        let label = normalize(&line[..split]);
        let Some(i) = MEASURES
            .iter()
            .position(|(_, _, _, labels)| labels.contains(&label.as_str()))
        else {
            continue;
        };
        // The first number on the line is the month's own figure.
        let numbers: Vec<f64> = line[split..].split_whitespace().filter_map(number).collect();
        if values[i].is_nan()
            && let Some(v) = numbers.first()
        {
            values[i] = *v;
            to_date[i] = year_to_date(&numbers);
        }
    }
    if let Some(i) = values.iter().position(|v| v.is_nan()) {
        bail!("the report has no readable row for {}", MEASURES[i].1.to_lowercase());
    }
    let [total, domestic, international, ..] = values;
    if (domestic + international - total).abs() > 1.0 {
        bail!(
            "domestic ({domestic}) plus international ({international}) passengers do not add up to the total ({total})"
        );
    }
    Ok(Report { month: values, to_date })
}

/// The first `Month Year` in the text, which every layout prints near the top.
fn printed_month(text: &str) -> Option<Period> {
    let words: Vec<&str> = text.split_whitespace().take(400).collect();
    words.windows(2).find_map(|pair| {
        let month = MONTHS.iter().position(|m| pair[0].eq_ignore_ascii_case(m))?;
        let year: i32 = pair[1].trim_matches(|c: char| !c.is_ascii_digit()).parse().ok()?;
        (2000..2100)
            .contains(&year)
            .then(|| Period::month(year, month as u8 + 1).ok())
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = include_str!("../../tests/fixtures/airport/index.html");
    const JUN_2012: &str = include_str!("../../tests/fixtures/airport/2012-06.txt");
    const JUN_2019: &str = include_str!("../../tests/fixtures/airport/2019-06.txt");
    const SEP_2026: &str = include_str!("../../tests/fixtures/airport/2026-09.txt");

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    #[test]
    fn every_month_on_the_index_page_gets_its_own_link() {
        let links = report_links(INDEX).unwrap();
        // January 2011 through September 2026.
        assert_eq!(links.keys().next(), Some(&m("2011-01")));
        assert_eq!(links.keys().next_back(), Some(&m("2026-09")));
        assert_eq!(links.len(), 189, "one link for every month in that span");
        assert_eq!(
            links[&m("2026-09")],
            vec!["https://www.phl.org/drupalbin/media/phl-aviation-activity-report-september-2026.pdf"]
        );
        // Three naming eras, a lower-case one-off, and a doubled slash tidied.
        assert_eq!(
            links[&m("2012-06")],
            vec!["https://www.phl.org/drupalbin/media/aar0612.pdf"]
        );
        assert_eq!(
            links[&m("2017-10")],
            vec!["https://www.phl.org/drupalbin/media/AAR1017.pdf"]
        );
        assert_eq!(
            links[&m("2021-03")],
            vec!["https://www.phl.org/drupalbin/media/PHL%20Aviation%20Activity%20Report%20-%20March%202021.pdf"]
        );
        assert_eq!(
            links[&m("2026-05")],
            vec!["https://www.phl.org/drupalbin/media/phl-aviation-activity-report-may-2026.pdf"]
        );
    }

    #[test]
    fn the_pages_one_mislinked_month_is_kept_as_listed_for_the_report_to_refuse() {
        // The page links July 2020 to the July 2021 report and to nothing
        // else. The link is kept as the page gives it; the report's own
        // heading then shows it is the wrong one, and July 2020 stays a gap
        // rather than being filled with another year's figures.
        let links = report_links(INDEX).unwrap();
        let july = &links[&m("2020-07")];
        assert_eq!(july.len(), 1, "{july:?}");
        assert!(july[0].contains("July%202021"), "{july:?}");
        // Every other month's link names its own year, where it names one.
        for (period, urls) in &links {
            if *period == m("2020-07") {
                continue;
            }
            for url in urls {
                let lower = url.to_lowercase();
                let year = period.year();
                let old_style = lower.contains("/aar") && lower.ends_with(&format!("{:02}.pdf", year % 100));
                assert!(lower.contains(&year.to_string()) || old_style, "{period}: {url}");
            }
        }
    }

    #[test]
    fn reads_the_current_layout() {
        let report = parse_report(SEP_2026, m("2026-09")).unwrap();
        let v = report.month;
        assert_eq!(v[0], 2_537_614.0, "total passengers");
        assert_eq!(v[1], 2_164_613.0, "domestic");
        assert_eq!(v[2], 373_001.0, "international");
        assert_eq!(v[3], 28_973.0, "takeoffs and landings");
        assert_eq!(v[4], 4_831.1, "mail");
        assert_eq!(v[5], 38_765.9, "freight");
        // The report prints mail and freight together as 43,597.0.
        assert!((v[4] + v[5] - 43_597.0).abs() < 0.05);
        assert_eq!(parse_report(JUN_2019, m("2019-06")).unwrap().month[0], 3_076_537.0);
        // The year to date is the third number on a row in this layout, after
        // the same month a year earlier.
        assert_eq!(report.to_date[0], Some(22_844_742.0));
        assert_eq!(report.to_date[3], Some(251_049.0));
        assert_eq!(report.to_date[4], Some(48_025.6));
    }

    #[test]
    fn reads_the_older_layout_with_its_different_labels() {
        let report = parse_report(JUN_2012, m("2012-06")).unwrap();
        let v = report.month;
        // Here the year to date is the second number; percentages follow.
        assert_eq!(report.to_date[0], Some(14_941_940.0));
        assert_eq!(report.to_date[5], Some(198_548.0));
        assert_eq!(v[0], 2_711_663.0);
        assert_eq!(v[1] + v[2], v[0]);
        assert_eq!(v[3], 37_753.0);
        assert_eq!(v[4], 2_392.0);
        assert_eq!(v[5], 33_181.0, "called air cargo in this layout");
    }

    #[test]
    fn a_report_for_a_different_month_than_its_link_is_refused() {
        let err = parse_report(SEP_2026, m("2026-08")).unwrap_err();
        assert_eq!(
            err.to_string(),
            "the link is for August 2026 but the report inside is for September 2026"
        );
    }

    #[test]
    fn a_report_whose_passengers_do_not_add_up_is_refused() {
        let broken = SEP_2026.replace("373,001", "999,001");
        let err = parse_report(&broken, m("2026-09")).unwrap_err();
        assert!(err.to_string().contains("do not add up"), "{err}");
        let missing = SEP_2026.replace("Total Plane Movements", "Total Movements");
        let err = parse_report(&missing, m("2026-09")).unwrap_err();
        assert!(
            err.to_string().contains("no readable row for takeoffs and landings"),
            "{err}"
        );
        assert!(parse_report("<html>Not Found</html>", m("2026-09")).is_err());
    }

    fn doc(period: &str, text: &str) -> RawDoc {
        RawDoc {
            name: format!("{period}.txt"),
            url: String::new(),
            bytes: text.as_bytes().to_vec(),
        }
    }

    #[test]
    fn reports_become_series_and_a_single_bad_new_report_fails_the_run() {
        let series = Airport
            .parse(&[doc("2019-06", JUN_2019), doc("2026-09", SEP_2026)])
            .unwrap();
        let ids: Vec<&str> = series.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "phl.air.passengers",
                "phl.air.domestic",
                "phl.air.international",
                "phl.air.movements",
                "phl.air.mail",
                "phl.air.freight",
                "phl.air.cargo",
                "phl.air.passengers.to_date",
                "phl.air.domestic.to_date",
                "phl.air.international.to_date",
                "phl.air.movements.to_date",
                "phl.air.mail.to_date",
                "phl.air.freight.to_date",
            ]
        );
        assert_eq!(series[7].value_at(m("2026-09")), Some(22_844_742.0));
        assert_eq!(series[0].value_at(m("2026-09")), Some(2_537_614.0));
        assert_eq!(
            series[0].obs.len(),
            2,
            "only the months with reports; gaps are filled later"
        );
        assert!((series[6].value_at(m("2019-06")).unwrap() - 49_532.1).abs() < 0.05);

        let err = Airport.parse(&[doc("2026-10", SEP_2026)]).unwrap_err();
        assert!(err.to_string().contains("1 of 1 reports could not be parsed"), "{err}");
    }

    #[test]
    fn a_row_with_an_unfamiliar_set_of_numbers_gives_no_year_to_date() {
        assert_eq!(year_to_date(&[10.0, 40.0]), Some(40.0));
        assert_eq!(year_to_date(&[10.0, 9.0, 40.0, 38.0]), Some(40.0));
        assert_eq!(
            year_to_date(&[10.0, 9.0, 40.0]),
            None,
            "three numbers match neither layout"
        );
        assert_eq!(year_to_date(&[10.0]), None);
        assert_eq!(
            year_to_date(&[10.0, 4.0]),
            None,
            "a running total is never below its latest month"
        );
    }

    /// Five months of made-up reports for one year, every measure growing by
    /// a fixed step, with running totals that add up.
    fn spring() -> Vec<Series> {
        let mut docs = BTreeMap::new();
        let mut totals = [0.0; MEASURES.len()];
        for month in 1..=5u8 {
            let k = f64::from(month);
            let values = [
                1000.0 + 300.0 * k,
                800.0 + 200.0 * k,
                200.0 + 100.0 * k,
                50.0 + k,
                10.5 + k,
                20.5 + k,
            ];
            for (total, v) in totals.iter_mut().zip(values) {
                *total += v;
            }
            docs.insert(
                Period::month(2025, month).unwrap(),
                Report {
                    month: values,
                    to_date: totals.map(Some),
                },
            );
        }
        let text = |r: &Report| {
            let mut out = String::from("Aviation Activity Report\n");
            for (i, (_, _, _, labels)) in MEASURES.iter().enumerate() {
                out.push_str(&format!(
                    "{}      {}      {}      1.0%      1.0%\n",
                    labels[0],
                    r.month[i],
                    r.to_date[i].unwrap()
                ));
            }
            out
        };
        const NAMES: [&str; 5] = ["January", "February", "March", "April", "May"];
        let raw: Vec<RawDoc> = docs
            .iter()
            .map(|(p, r)| {
                doc(
                    &p.to_string(),
                    &format!(
                        "{} 2025\n{}",
                        NAMES[p.to_string()[5..].parse::<usize>().unwrap() - 1],
                        text(r)
                    ),
                )
            })
            .collect();
        Airport.parse(&raw).unwrap()
    }

    /// The series with one month's own report taken away, as the runner
    /// would hand them to `finish`: the gap made explicit.
    fn without(mut series: Vec<Series>, period: &str) -> Vec<Series> {
        for s in &mut series {
            s.obs.retain(|o| o.p != m(period));
        }
        crate::sources::fill_gaps(&mut series);
        series
    }

    #[test]
    fn a_month_with_no_report_is_worked_out_from_the_reports_either_side() {
        let whole = spring();
        let mut series = without(whole.clone(), "2025-03");
        assert_eq!(series[0].value_at(m("2025-03")), None);
        fill_from_year_to_date(&mut series);
        for key in [
            "passengers",
            "domestic",
            "international",
            "movements",
            "mail",
            "freight",
            "cargo",
        ] {
            let id = format!("phl.air.{key}");
            let got = series.iter().find(|s| s.id == id).unwrap();
            let want = whole.iter().find(|s| s.id == id).unwrap();
            let o = got.obs.iter().find(|o| o.p == m("2025-03")).unwrap();
            assert_eq!(o.v, want.value_at(m("2025-03")), "{key}");
            assert_eq!(o.st, Status::Estimated, "{key}");
        }
        // The months with their own reports are untouched.
        assert_eq!(series[0].obs[1], whole[0].obs[1]);
        // The running totals themselves are not invented for the missing month.
        let to_date = series.iter().find(|s| s.id == "phl.air.passengers.to_date").unwrap();
        assert_eq!(to_date.value_at(m("2025-03")), None);
        // Running it again changes nothing.
        let once = series.clone();
        fill_from_year_to_date(&mut series);
        assert_eq!(series, once);
    }

    #[test]
    fn january_is_worked_out_from_february_alone() {
        let whole = spring();
        // January is the first month on file, so drop it by blanking it.
        let mut series = whole.clone();
        for s in &mut series {
            let o = s.obs.iter_mut().find(|o| o.p == m("2025-01")).unwrap();
            o.v = None;
            o.st = Status::NotAvailable;
        }
        fill_from_year_to_date(&mut series);
        assert_eq!(series[0].value_at(m("2025-01")), whole[0].value_at(m("2025-01")));
    }

    #[test]
    fn two_missing_months_in_a_row_stay_missing() {
        // With March and April both gone, neither has a report on each side.
        let mut series = without(without(spring(), "2025-03"), "2025-04");
        fill_from_year_to_date(&mut series);
        assert_eq!(series[0].value_at(m("2025-03")), None);
        assert_eq!(series[0].value_at(m("2025-04")), None);
    }

    #[test]
    fn links_are_made_absolute_and_tidy() {
        assert_eq!(
            absolute(" /drupalbin/media/x.pdf"),
            "https://www.phl.org/drupalbin/media/x.pdf"
        );
        assert_eq!(
            absolute("/drupalbin/media//x.pdf"),
            "https://www.phl.org/drupalbin/media/x.pdf"
        );
        assert_eq!(absolute("https://example.org/a//b.pdf"), "https://example.org/a/b.pdf");
        assert_eq!(normalize("Total Air  Freight (Tons)"), "total air freight");
    }
}
