use std::borrow::Cow;

use chrono::NaiveDate;
use serde::Serialize;

pub struct Line<'a> {
    pub date: NaiveDate,
    pub reference: &'a str,
    pub amount_cents: i64,
    pub description: Cow<'a, str>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Rejected<'a> {
    pub line: usize,
    pub text: &'a str,
    pub reason: &'static str,
}

#[derive(Default)]
pub struct Statement<'a> {
    pub lines: Vec<Line<'a>>,
    pub rejected: Vec<Rejected<'a>>,
}

pub fn parse(text: &str) -> Statement<'_> {
    let mut statement = Statement::default();
    for (index, raw) in text.lines().enumerate().skip(1) {
        if raw.is_empty() {
            continue;
        }
        match parse_line(raw) {
            Ok(line) => statement.lines.push(line),
            Err(reason) => statement.rejected.push(Rejected {
                line: index + 1,
                text: raw,
                reason,
            }),
        }
    }
    statement
}

fn parse_line(raw: &str) -> Result<Line<'_>, &'static str> {
    let mut fields = raw.splitn(4, ',');
    let (Some(date), Some(reference), Some(amount), Some(description)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err("expected 4 fields");
    };
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|_| "date is not YYYY-MM-DD")?;
    if reference.is_empty() {
        return Err("reference is empty");
    }
    let amount_cents = parse_cents(amount).ok_or("amount is not like 12.34")?;
    if amount_cents <= 0 {
        return Err("amount must be positive");
    }
    Ok(Line {
        date,
        reference,
        amount_cents,
        description: unquote(description),
    })
}

fn parse_cents(amount: &str) -> Option<i64> {
    let (units, cents) = amount.split_once('.')?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(units) || cents.len() != 2 || !digits(cents) {
        return None;
    }
    let units: i64 = units.parse().ok()?;
    let cents: i64 = cents.parse().ok()?;
    units.checked_mul(100)?.checked_add(cents)
}

fn unquote(field: &str) -> Cow<'_, str> {
    match field
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
    {
        Some(inner) if inner.contains("\"\"") => Cow::Owned(inner.replace("\"\"", "\"")),
        Some(inner) => Cow::Borrowed(inner),
        None => Cow::Borrowed(field),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "date,reference,amount,description\n\
        2026-12-01,TX-1,25.00,Salary\n\
        2026-12-02,TX-2,3.50,\"Coffee, milk\"\n\
        2026-12-03,TX-3,10.00,\"The \"\"good\"\" shop\"\n\
        2026-12-04,TX-4,ten,Oops\n";

    #[test]
    fn borrows_unless_it_must_copy() {
        let statement = parse(FILE);
        assert_eq!(statement.lines.len(), 3);
        assert_eq!(statement.lines[0].amount_cents, 2_500);
        assert!(matches!(
            statement.lines[1].description,
            Cow::Borrowed("Coffee, milk")
        ));
        assert!(
            matches!(&statement.lines[2].description, Cow::Owned(text) if text == "The \"good\" shop")
        );
    }

    #[test]
    fn bad_lines_keep_their_number_and_text() {
        let statement = parse(FILE);
        assert_eq!(
            statement.rejected,
            vec![Rejected {
                line: 5,
                text: "2026-12-04,TX-4,ten,Oops",
                reason: "amount is not like 12.34",
            }]
        );
    }
}
