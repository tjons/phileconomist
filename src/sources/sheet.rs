//! Small helpers for reading spreadsheet cells, shared by the sources that
//! come as workbooks.

use anyhow::{Context, Result, bail};
use calamine::Data;

use crate::model::Period;

/// The month a date cell falls in. Excel stores a date as a count of days
/// from 30 December 1899; a few files carry it as text instead.
pub fn month_of(cell: Option<&Data>) -> Result<Period> {
    let serial = match cell {
        Some(Data::DateTime(dt)) => dt.as_f64(),
        Some(Data::Float(v)) => *v,
        Some(Data::Int(v)) => *v as f64,
        other => bail!("{other:?} is not a date"),
    };
    if !(1.0..200_000.0).contains(&serial) {
        bail!("date serial {serial} is out of range");
    }
    let date = jiff::civil::date(1899, 12, 30)
        .checked_add(jiff::Span::new().days(serial.floor() as i64))
        .with_context(|| format!("date serial {serial}"))?;
    let year = i32::from(date.year());
    if !(1950..=2200).contains(&year) {
        bail!("date {date} is implausible for this file");
    }
    Period::month(year, date.month() as u8)
}

/// A numeric cell's value; `None` for an empty cell.
pub fn number(cell: Option<&Data>) -> Result<Option<f64>> {
    match cell {
        Some(Data::Float(v)) => Ok(Some(*v)),
        Some(Data::Int(v)) => Ok(Some(*v as f64)),
        Some(Data::Empty) | None => Ok(None),
        Some(Data::String(s)) if s.trim().is_empty() => Ok(None),
        Some(other) => bail!("{other:?} is not a number"),
    }
}

/// The position of the column whose header is `name`, ignoring case.
pub fn column(header: &[Data], name: &str) -> Result<usize> {
    header
        .iter()
        .position(|cell| matches!(cell, Data::String(s) if s.trim().eq_ignore_ascii_case(name)))
        .with_context(|| format!("the sheet has no {name:?} column"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_cells_map_to_months() {
        // 32874 is 1 January 1990 in Excel's day count.
        let m = |t: &str| t.parse::<Period>().unwrap();
        assert_eq!(month_of(Some(&Data::Float(32874.0))).unwrap(), m("1990-01"));
        assert_eq!(month_of(Some(&Data::Float(32905.0))).unwrap(), m("1990-02"));
        assert!(month_of(Some(&Data::String("soon".into()))).is_err());
        assert!(month_of(Some(&Data::Float(5.0))).is_err());
        assert!(month_of(None).is_err());
    }

    #[test]
    fn numbers_and_blanks_are_told_apart() {
        assert_eq!(number(Some(&Data::Float(3.5))).unwrap(), Some(3.5));
        assert_eq!(number(Some(&Data::Int(4))).unwrap(), Some(4.0));
        assert_eq!(number(Some(&Data::Empty)).unwrap(), None);
        assert_eq!(number(None).unwrap(), None);
        assert!(number(Some(&Data::String("n/a".into()))).is_err());
        let header = [Data::String("Date".into()), Data::String(" PA ".into())];
        assert_eq!(column(&header, "pa").unwrap(), 1);
        assert!(column(&header, "NJ").is_err());
    }
}
