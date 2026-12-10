//! Acceptance gates. Newly parsed data replaces a source's last good data
//! only if it passes these; otherwise the previous data stays in place and
//! the source is marked delayed.

use anyhow::{Result, bail};

use crate::model::{Series, Status};

/// Share of previously published values that may change before the run log
/// calls it out. Revisions are normal (annual benchmarks rewrite years of
/// history), so this warns and never rejects.
const REVISION_WARN_SHARE: f64 = 0.25;

/// Check new data against what was last accepted. `Err` rejects the new
/// data; the returned strings are warnings for the run log.
pub fn check(new: &[Series], old: Option<&[Series]>) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    if new.is_empty() {
        bail!("no series were parsed");
    }
    for s in new {
        // A series with no values is a broken download, with one exception:
        // a figure the publisher withholds in every period, such as a small
        // county's employment in one industry, is real and is all gaps.
        let withheld = !s.obs.is_empty() && s.obs.iter().all(|o| o.st == Status::Suppressed);
        if s.latest().is_none() && !withheld {
            bail!("series {} has no values at all", s.id);
        }
        if let Some(pair) = s.obs.windows(2).find(|w| w[1].p != w[0].p.next()) {
            bail!("series {} skips from {} to {}", s.id, pair[0].p, pair[1].p);
        }
    }
    let Some(old) = old else {
        return Ok(warnings);
    };
    for prev in old {
        let Some(now) = new.iter().find(|s| s.id == prev.id) else {
            bail!("series {} was published before and is now missing", prev.id);
        };
        if now.obs.len() < prev.obs.len() {
            bail!(
                "series {} shrank from {} to {} periods",
                prev.id,
                prev.obs.len(),
                now.obs.len()
            );
        }
        if now.data_through() < prev.data_through() {
            bail!(
                "series {} now ends at {:?}, earlier than the {:?} already published",
                prev.id,
                now.data_through().map(|p| p.to_string()),
                prev.data_through().map(|p| p.to_string()),
            );
        }
        let compared = prev.obs.iter().filter(|o| o.v.is_some()).count();
        let changed = prev
            .obs
            .iter()
            .filter(|o| o.v.is_some() && now.value_at(o.p) != o.v)
            .count();
        if compared > 0 && changed as f64 / compared as f64 > REVISION_WARN_SHARE {
            warnings.push(format!(
                "series {}: {changed} of {compared} earlier values were revised",
                prev.id
            ));
        }
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, SourceRef};

    fn series(id: &str, start: &str, values: &[Option<f64>]) -> Series {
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
            id: id.into(),
            title: id.into(),
            geo: Geo {
                kind: GeoKind::Us,
                code: "US".into(),
                name: "United States".into(),
            },
            freq: Freq::Monthly,
            unit: "index".into(),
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

    #[test]
    fn first_load_passes_with_nothing_to_compare() {
        let new = [series("a", "2026-01", &[Some(1.0), Some(2.0)])];
        assert!(check(&new, None).unwrap().is_empty());
    }

    #[test]
    fn a_longer_series_with_an_explicit_gap_passes() {
        let old = [series("a", "2025-09", &[Some(1.0), None, Some(3.0)])];
        let new = [series("a", "2025-09", &[Some(1.0), None, Some(3.0), Some(4.0)])];
        assert!(check(&new, Some(&old)).unwrap().is_empty());
    }

    #[test]
    fn empty_or_valueless_data_is_rejected() {
        assert!(check(&[], None).is_err());
        assert!(check(&[series("a", "2026-01", &[None, None])], None).is_err());
    }

    #[test]
    fn a_series_the_publisher_withholds_throughout_is_accepted() {
        let mut withheld = series("a", "2026-01", &[None, None]);
        for o in &mut withheld.obs {
            o.st = Status::Suppressed;
        }
        assert!(check(&[withheld.clone()], None).unwrap().is_empty());
        // One period merely missing, rather than withheld, is not the same thing.
        withheld.obs[0].st = Status::NotAvailable;
        assert!(check(&[withheld], None).is_err());
    }

    #[test]
    fn a_missing_or_shrunken_series_is_rejected() {
        let old = [
            series("a", "2026-01", &[Some(1.0), Some(2.0), Some(3.0)]),
            series("b", "2026-01", &[Some(1.0)]),
        ];
        let dropped = [series("a", "2026-01", &[Some(1.0), Some(2.0), Some(3.0)])];
        assert!(
            check(&dropped, Some(&old))
                .unwrap_err()
                .to_string()
                .contains("now missing")
        );
        let shorter = [
            series("a", "2026-01", &[Some(1.0), Some(2.0)]),
            series("b", "2026-01", &[Some(1.0)]),
        ];
        assert!(check(&shorter, Some(&old)).unwrap_err().to_string().contains("shrank"));
    }

    #[test]
    fn data_that_ends_earlier_than_before_is_rejected() {
        let old = [series("a", "2026-01", &[Some(1.0), Some(2.0), Some(3.0)])];
        let new = [series("a", "2026-01", &[Some(1.0), Some(2.0), None])];
        assert!(
            check(&new, Some(&old))
                .unwrap_err()
                .to_string()
                .contains("earlier than")
        );
    }

    #[test]
    fn a_skipped_period_is_rejected() {
        let mut s = series("a", "2026-01", &[Some(1.0), Some(2.0), Some(3.0)]);
        s.obs.remove(1);
        assert!(check(&[s], None).unwrap_err().to_string().contains("skips"));
    }

    #[test]
    fn heavy_revision_warns_but_is_accepted() {
        let old = [series("a", "2026-01", &[Some(1.0), Some(2.0), Some(3.0), Some(4.0)])];
        let new = [series("a", "2026-01", &[Some(1.5), Some(2.5), Some(3.0), Some(4.0)])];
        let warnings = check(&new, Some(&old)).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("2 of 4"));
    }
}
