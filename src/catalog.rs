//! Fixed facts the site is built around: who it credits, how it is titled by
//! default, and reference dates that are not fetched from anywhere.

use crate::model::Period;

/// The page this project is modelled on. The credit appears in the page
/// footer, in the About section, in the README and in the Excel download,
/// and tests assert that it is present in the rendered page.
pub const REFERENCE_URL: &str = "https://www.briem.com/econdata.html";
pub const REFERENCE_TITLE: &str = "Pittsburgh Regional Economic Data";
pub const REFERENCE_AUTHOR: &str = "Christopher Briem";

/// Placeholder until the owner picks a name; override with `--site-title`.
pub const DEFAULT_SITE_TITLE: &str = "Greater Philadelphia Economic Indicators";

pub const REGION_NAME: &str = "Philadelphia-Camden-Wilmington metropolitan area";

/// One of the metropolitan area's counties.
pub struct County {
    /// State and county FIPS codes together, five digits.
    pub fips: &'static str,
    pub name: &'static str,
    pub state: &'static str,
}

impl County {
    /// `Philadelphia, PA`: how the county is named in tables.
    pub fn label(&self) -> String {
        format!("{}, {}", self.name, self.state)
    }
}

/// The eleven counties of the Philadelphia-Camden-Wilmington metropolitan
/// statistical area (CBSA 37980), unchanged between the 2013 and 2023
/// delineations. Listed by state, the core county first.
pub const COUNTIES: [County; 11] = [
    County {
        fips: "42101",
        name: "Philadelphia",
        state: "PA",
    },
    County {
        fips: "42017",
        name: "Bucks",
        state: "PA",
    },
    County {
        fips: "42029",
        name: "Chester",
        state: "PA",
    },
    County {
        fips: "42045",
        name: "Delaware",
        state: "PA",
    },
    County {
        fips: "42091",
        name: "Montgomery",
        state: "PA",
    },
    County {
        fips: "34005",
        name: "Burlington",
        state: "NJ",
    },
    County {
        fips: "34007",
        name: "Camden",
        state: "NJ",
    },
    County {
        fips: "34015",
        name: "Gloucester",
        state: "NJ",
    },
    County {
        fips: "34033",
        name: "Salem",
        state: "NJ",
    },
    County {
        fips: "10003",
        name: "New Castle",
        state: "DE",
    },
    County {
        fips: "24015",
        name: "Cecil",
        state: "MD",
    },
];

pub fn county(fips: &str) -> Option<&'static County> {
    COUNTIES.iter().find(|c| c.fips == fips)
}

/// Dates shown to readers are in the region's own time zone.
pub const TIME_ZONE: &str = "America/New_York";

/// The household survey behind the unemployment figures was not run for
/// October 2025, during a lapse in federal appropriations, so that month
/// does not exist in any series built on it. BLS flags the month itself;
/// this is for sources that only leave the cell blank.
const HOUSEHOLD_SURVEY_SKIPPED: [Period; 1] = [Period::Month { year: 2025, month: 10 }];

pub fn household_survey_skipped(period: Period) -> bool {
    HOUSEHOLD_SURVEY_SKIPPED.contains(&period)
}

/// What to tell readers about that month wherever it leaves a hole.
pub const SKIPPED_MONTH_NOTE: &str =
    "October 2025 is missing because the survey was not conducted during that month's federal government shutdown.";

/// U.S. recessions as dated by the National Bureau of Economic Research:
/// (peak month, trough month). https://www.nber.org/research/business-cycle-dating
const RECESSIONS: [((i32, u8), (i32, u8)); 8] = [
    ((1969, 12), (1970, 11)),
    ((1973, 11), (1975, 3)),
    ((1980, 1), (1980, 7)),
    ((1981, 7), (1982, 11)),
    ((1990, 7), (1991, 3)),
    ((2001, 3), (2001, 11)),
    ((2007, 12), (2009, 6)),
    ((2020, 2), (2020, 4)),
];

/// Recessions that overlap the months `from..=to`, clipped to that window.
pub fn recessions_between(from: Period, to: Period) -> Vec<(Period, Period)> {
    RECESSIONS
        .iter()
        .map(|&((py, pm), (ty, tm))| {
            (
                Period::Month { year: py, month: pm },
                Period::Month { year: ty, month: tm },
            )
        })
        .filter(|&(peak, trough)| trough >= from && peak <= to)
        .map(|(peak, trough)| (peak.max(from), trough.min(to)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(text: &str) -> Period {
        text.parse().unwrap()
    }

    #[test]
    fn recessions_are_clipped_to_the_window() {
        let got = recessions_between(m("2008-06"), m("2026-11"));
        assert_eq!(got, vec![(m("2008-06"), m("2009-06")), (m("2020-02"), m("2020-04"))]);
    }

    #[test]
    fn a_window_between_recessions_has_none() {
        assert!(recessions_between(m("2010-01"), m("2019-12")).is_empty());
    }

    #[test]
    fn recession_list_is_ordered_and_well_formed() {
        for pair in RECESSIONS.windows(2) {
            assert!(pair[0].1 < pair[1].0, "recessions must not overlap or be out of order");
        }
        for (peak, trough) in RECESSIONS {
            assert!(peak < trough);
        }
    }
}
