//! Lines built from a model together with the answer the model expects: days written every way,
//! spans and shifts of days, clock times across days, sums of money between comment words,
//! percentage phrases. The expected answer is worked out here, apart from the engine, so a failure
//! is a wrong answer rather than a changed one (as in the snapshots), and nothing depends on what
//! SoulverCore happens to say.
//!
//! Each case comes from a template; failures are grouped by template, so one group is one cause.
//! Numbers in text are off (`in_ambiguity_prefer_something_to_nothing`): a line the engine doesn't
//! understand can't pass by picking the right number out of it. The cases are the same on every
//! run; `MODEL_SEED=$RANDOM cargo test --lib models` draws others.

use std::collections::BTreeMap;
use std::fmt;

use jiff::civil::{Date, DateTime, Weekday};
use jiff::{SpanRelativeTo, Unit as JiffUnit};

use super::{calculator, config, convert};
use crate::config::Config;
use crate::number::Number;
use crate::units::registry;
use crate::value::{Duration, Value};

/// Today in the tests' clock: Wed 23 Sep 2026.
fn today() -> Date {
    Date::constant(2026, 9, 23)
}

/// SplitMix64: cases are the same on every run. `MODEL_SEED=$RANDOM` looks further.
struct Rng(u64);

impl Rng {
    /// The cases of one test: `n` mixed with `MODEL_SEED`, if set.
    fn new(n: u64) -> Rng {
        let seed = std::env::var("MODEL_SEED").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        Rng(n ^ seed.wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `lo..=hi`.
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next() as usize % items.len()]
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    /// A day between 2020 and 2031.
    fn date(&mut self) -> Date {
        let year = self.range(2020, 2031) as i16;
        let month = self.range(1, 12) as i8;
        let first = Date::new(year, month, 1).unwrap();
        let day = self.range(1, first.days_in_month() as i64) as i8;
        Date::new(year, month, day).unwrap()
    }

    /// A day up to `max` days after `start`.
    fn date_after(&mut self, start: Date, max: i64) -> Date {
        start.checked_add(jiff::Span::new().days(self.range(0, max))).unwrap()
    }
}

/// What a line should answer.
#[derive(Clone, Debug)]
enum Want {
    /// A moment on this day.
    Date(Date),
    /// A length of time of this many days, as a span or an amount of a time unit.
    Days(i64),
    /// A length of time of this many hours.
    Hours(Number),
    Workdays(i64),
    /// An amount of US dollars.
    Dollars(Number),
    Number(Number),
    Percent(Number),
}

impl fmt::Display for Want {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Want::Date(d) => write!(f, "{}", d.strftime("%a, %-d %b %Y")),
            Want::Days(n) => write!(f, "{n} days"),
            Want::Hours(n) => write!(f, "{n} hours"),
            Want::Workdays(n) => write!(f, "{n} workdays"),
            Want::Dollars(n) => write!(f, "${n}"),
            Want::Number(n) => write!(f, "{n}"),
            Want::Percent(n) => write!(f, "{n}%"),
        }
    }
}

struct Case {
    /// The template the line came from: failures are grouped by it.
    form: String,
    line: String,
    want: Want,
}

/// Equal up to the digits a number holds.
fn close(a: Number, b: Number) -> bool {
    a == b || ((a - b).abs().to_f64() <= 1e-9 * b.abs().to_f64().max(1.0))
}

/// An amount in the unit named, if the value is one of that kind.
fn amount_in(value: &Value, unit: &str) -> Option<Number> {
    let q = value.as_quantity()?;
    let to = registry().lookup(unit)?;
    convert(q, &to).ok().map(|q| q.number)
}

/// The hours of a span between two moments, or of one with no calendar units.
fn hours_of(d: &Duration) -> Option<Number> {
    let hours = match (d.start(), d.end()) {
        (Some(start), Some(end)) => start.until((JiffUnit::Hour, end)).ok()?.total(JiffUnit::Hour).ok()?,
        _ => d.span.total((JiffUnit::Hour, SpanRelativeTo::days_are_24_hours())).ok()?,
    };
    Some(Number::from_f64(hours))
}

fn matches(value: &Value, want: &Want) -> bool {
    match want {
        Want::Date(day) => value.as_moment().is_some_and(|m| m.time.date() == *day),
        Want::Days(days) => match value {
            Value::Duration(d) => hours_of(d).is_some_and(|h| close(h, Number::from_i64(days * 24))),
            v => amount_in(v, "day").is_some_and(|n| close(n, Number::from_i64(*days))),
        },
        Want::Hours(hours) => match value {
            Value::Duration(d) => hours_of(d).is_some_and(|h| close(h, *hours)),
            v => amount_in(v, "hour").is_some_and(|n| close(n, *hours)),
        },
        Want::Workdays(n) => amount_in(value, "workday").is_some_and(|w| close(w, Number::from_i64(*n))),
        Want::Dollars(n) => amount_in(value, "USD").is_some_and(|d| close(d, *n)),
        Want::Number(n) => value.as_number().is_some_and(|v| close(v, *n)),
        Want::Percent(n) => value.as_percent().is_some_and(|v| close(v, *n)),
    }
}

/// Works out every case and fails with the templates whose lines answered wrong.
fn check(cases: Vec<Case>) {
    let config = Config {
        features: crate::config::Features { in_ambiguity_prefer_something_to_nothing: false, ..config().features },
        ..config()
    };
    let mut calc = calculator(config);
    let mut forms: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    for case in &cases {
        let entry = forms.entry(case.form.clone()).or_default();
        entry.0 += 1;
        calc.clear();
        let got = match calc.calculate(&case.line) {
            Ok(Some(answer)) if matches(answer.value(), &case.want) => continue,
            Ok(Some(answer)) => answer.text().to_string(),
            Ok(None) => "<none>".into(),
            Err(e) => format!("<error: {e}>"),
        };
        entry.1.push(format!("{}  →  {got}   [want {}]", case.line, case.want));
    }
    let failed: Vec<_> = forms.iter().filter(|(_, (_, fails))| !fails.is_empty()).collect();
    if failed.is_empty() {
        return;
    }
    let mut report = format!("{} of {} templates answer wrong:\n", failed.len(), forms.len());
    for (form, (total, fails)) in &failed {
        report += &format!("\n{form}: {} of {total}\n", fails.len());
        for fail in fails.iter().take(3) {
            report += &format!("    {fail}\n");
        }
    }
    panic!("{report}");
}

// Days ---------------------------------------------------------------------------------------------

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Short month names; September is also "Sept".
fn short_month(d: Date, sept: bool) -> String {
    match d.month() {
        9 if sept => "Sept".into(),
        m => MONTHS[m as usize - 1][..3].into(),
    }
}

fn long_month(d: Date) -> &'static str {
    MONTHS[d.month() as usize - 1]
}

fn ordinal(n: i8) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// A way to write something, by name: ("Oct 5, 2026", how).
type Spelling<T> = (&'static str, fn(T) -> String);

/// Ways to write a day with its year.
const DAYS_WITH_YEAR: &[Spelling<Date>] = &[
    ("Oct 5, 2026", |d| format!("{} {}, {}", short_month(d, false), d.day(), d.year())),
    ("Oct 5 2026", |d| format!("{} {} {}", short_month(d, false), d.day(), d.year())),
    ("Oct. 5, 2026", |d| format!("{}. {}, {}", short_month(d, false), d.day(), d.year())),
    ("Sept 5 2026", |d| format!("{} {} {}", short_month(d, true), d.day(), d.year())),
    ("oct 5 2026", |d| format!("{} {} {}", short_month(d, false).to_lowercase(), d.day(), d.year())),
    ("October 5, 2026", |d| format!("{} {}, {}", long_month(d), d.day(), d.year())),
    ("October 5th, 2026", |d| format!("{} {}, {}", long_month(d), ordinal(d.day()), d.year())),
    ("5 Oct 2026", |d| format!("{} {} {}", d.day(), short_month(d, false), d.year())),
    ("5 October 2026", |d| format!("{} {} {}", d.day(), long_month(d), d.year())),
    ("5th of October 2026", |d| format!("{} of {} {}", ordinal(d.day()), long_month(d), d.year())),
    ("the 5th of October 2026", |d| format!("the {} of {} {}", ordinal(d.day()), long_month(d), d.year())),
    ("2026-10-05", |d| d.strftime("%Y-%m-%d").to_string()),
    // The tests' config reads the day first, as `Config::default`.
    ("5/10/2026", |d| format!("{}/{}/{}", d.day(), d.month(), d.year())),
    ("05.10.2026", |d| d.strftime("%d.%m.%Y").to_string()),
];

/// Ways to write a day of this year without it.
const DAYS_THIS_YEAR: &[Spelling<Date>] = &[
    ("Oct 5", |d| format!("{} {}", short_month(d, false), d.day())),
    ("oct 5", |d| format!("{} {}", short_month(d, false).to_lowercase(), d.day())),
    ("Oct 5th", |d| format!("{} {}", short_month(d, false), ordinal(d.day()))),
    ("October 5", |d| format!("{} {}", long_month(d), d.day())),
    ("5 Oct", |d| format!("{} {}", d.day(), short_month(d, false))),
    ("5th of October", |d| format!("{} of {}", ordinal(d.day()), long_month(d))),
    ("the 5th of October", |d| format!("the {} of {}", ordinal(d.day()), long_month(d))),
];

fn days(a: Date, b: Date) -> i64 {
    a.until(b).unwrap().get_days() as i64
}

/// Monday to Friday from `a` up to, not including, `b`.
fn workdays(a: Date, b: Date) -> i64 {
    a.series(jiff::Span::new().days(1))
        .take_while(|d| *d < b)
        .filter(|d| !matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday))
        .count() as i64
}

/// Templates of two days, `a` not after `b` unless `reversed`.
struct Span {
    form: &'static str,
    /// The line, from the two days as written.
    line: fn(&str, &str) -> String,
    want: fn(Date, Date) -> Want,
    /// Also with the later day first.
    reversed: bool,
}

const SPANS: &[Span] = &[
    Span {
        form: "A to B",
        line: |a, b| format!("{a} to {b}"),
        want: |a, b| Want::Days(days(a, b).abs()),
        reversed: true,
    },
    Span {
        form: "from A to B",
        line: |a, b| format!("from {a} to {b}"),
        want: |a, b| Want::Days(days(a, b).abs()),
        reversed: false,
    },
    Span {
        form: "A until B",
        line: |a, b| format!("{a} until {b}"),
        want: |a, b| Want::Days(days(a, b)),
        reversed: false,
    },
    Span {
        form: "A - B",
        line: |a, b| format!("{a} - {b}"),
        want: |a, b| Want::Days(days(a, b).abs()),
        reversed: true,
    },
    Span {
        form: "A through B",
        line: |a, b| format!("{a} through {b}"),
        want: |a, b| Want::Days(days(a, b) + 1),
        reversed: false,
    },
    Span {
        form: "between A and B",
        line: |a, b| format!("between {a} and {b}"),
        want: |a, b| Want::Days(days(a, b)),
        reversed: false,
    },
    Span {
        form: "days between A and B",
        line: |a, b| format!("days between {a} and {b}"),
        want: |a, b| Want::Days(days(a, b)),
        reversed: true,
    },
    Span {
        form: "days from A to B",
        line: |a, b| format!("days from {a} to {b}"),
        want: |a, b| Want::Days(days(a, b)),
        reversed: false,
    },
    Span {
        form: "A to B in days",
        line: |a, b| format!("{a} to {b} in days"),
        want: |a, b| Want::Days(days(a, b).abs()),
        reversed: false,
    },
    Span {
        form: "A to B in weeks",
        line: |a, b| format!("{a} to {b} in weeks"),
        want: |a, b| Want::Days(days(a, b).abs()),
        reversed: false,
    },
    Span {
        form: "weeks between A and B",
        line: |a, b| format!("weeks between {a} and {b}"),
        want: |a, b| Want::Days(days(a, b)),
        reversed: false,
    },
    Span {
        form: "A to B in workdays",
        line: |a, b| format!("{a} to {b} in workdays"),
        want: |a, b| Want::Workdays(workdays(a, b)),
        reversed: false,
    },
    Span {
        form: "workdays between A and B",
        line: |a, b| format!("workdays between {a} and {b}"),
        want: |a, b| Want::Workdays(workdays(a, b)),
        reversed: false,
    },
];

#[test]
fn spans_of_days() {
    let mut rng = Rng::new(1);
    let mut cases = Vec::new();
    // From today, ahead or behind: negative when the day is behind.
    for (spelling, write) in DAYS_WITH_YEAR {
        for _ in 0..12 {
            let a = rng.date();
            let to = days(today(), a);
            for (form, line, want) in [
                ("days until A", format!("days until {}", write(a)), to),
                ("days since A", format!("days since {}", write(a)), -to),
                ("days between today and A", format!("days between today and {}", write(a)), to),
                ("today to A in days", format!("today to {} in days", write(a)), to.abs()),
            ] {
                cases.push(Case { form: format!("{form} / {spelling}"), line, want: Want::Days(want) });
            }
        }
    }
    for span in SPANS {
        for (spelling, write) in DAYS_WITH_YEAR {
            for _ in 0..12 {
                let a = rng.date();
                let max = if rng.chance(70) { 120 } else { 900 };
                let b = rng.date_after(a, max);
                let (first, second) = if span.reversed && rng.chance(30) { (b, a) } else { (a, b) };
                cases.push(Case {
                    form: format!("{} / {spelling}", span.form),
                    line: (span.line)(&write(first), &write(second)),
                    want: (span.want)(first, second),
                });
            }
        }
        // Days of this year: both well within the 270 days that keep a day in it.
        for (spelling, write) in DAYS_THIS_YEAR {
            for _ in 0..12 {
                let a = Date::constant(2026, 1, 1).checked_add(jiff::Span::new().days(rng.range(0, 300))).unwrap();
                let b = rng.date_after(a, 364 - a.day_of_year() as i64);
                cases.push(Case {
                    form: format!("{} / {spelling}", span.form),
                    line: (span.line)(&write(a), &write(b)),
                    want: (span.want)(a, b),
                });
            }
        }
    }
    check(cases);
}

/// A template that moves a day: its form, the line from the day, the amount and its unit, and the sign.
type Shift = (&'static str, fn(&str, i64, &str) -> String, i64);

/// Templates that move a day by an amount of time.
const SHIFTS: &[Shift] = &[
    ("A + n units", |a, n, u| format!("{a} + {n} {u}"), 1),
    ("A - n units", |a, n, u| format!("{a} - {n} {u}"), -1),
    ("n units after A", |a, n, u| format!("{n} {u} after {a}"), 1),
    ("n units before A", |a, n, u| format!("{n} {u} before {a}"), -1),
    ("n units from A", |a, n, u| format!("{n} {u} from {a}"), 1),
    ("A plus n units", |a, n, u| format!("{a} plus {n} {u}"), 1),
];

/// A template that moves today: its form, the line from the amount and its unit, and the sign.
type FromToday = (&'static str, fn(i64, &str) -> String, i64);

/// Templates that move today by an amount of time.
const FROM_TODAY: &[FromToday] = &[
    ("n units ago", |n, u| format!("{n} {u} ago"), -1),
    ("n units from now", |n, u| format!("{n} {u} from now"), 1),
    ("n units from today", |n, u| format!("{n} {u} from today"), 1),
    ("today + n units", |n, u| format!("today + {n} {u}"), 1),
    ("today - n units", |n, u| format!("today - {n} {u}"), -1),
    ("date in n units", |n, u| format!("date in {n} {u}"), 1),
];

#[test]
fn shifts_of_days() {
    let mut rng = Rng::new(2);
    let mut cases = Vec::new();
    for (form, line, sign) in SHIFTS {
        for (spelling, write) in DAYS_WITH_YEAR {
            for (unit, step) in [("days", 1), ("weeks", 7), ("months", 0), ("years", 0)] {
                for _ in 0..4 {
                    let a = rng.date();
                    let n = rng.range(1, if unit == "years" { 10 } else { 40 });
                    let span = match unit {
                        "months" => jiff::Span::new().months(sign * n),
                        "years" => jiff::Span::new().years(sign * n),
                        _ => jiff::Span::new().days(sign * n * step),
                    };
                    cases.push(Case {
                        form: format!("{form} / {unit} / {spelling}"),
                        line: line(&write(a), n, unit),
                        want: Want::Date(a.checked_add(span).unwrap()),
                    });
                }
            }
        }
    }
    // Days from today.
    for (form, line, sign) in FROM_TODAY {
        for (unit, step) in [("days", 1), ("weeks", 7), ("months", 0), ("years", 0)] {
            for _ in 0..8 {
                let n = rng.range(1, if unit == "years" { 10 } else { 40 });
                let span = match unit {
                    "months" => jiff::Span::new().months(sign * n),
                    "years" => jiff::Span::new().years(sign * n),
                    _ => jiff::Span::new().days(sign * n * step),
                };
                cases.push(Case {
                    form: format!("{form} / {unit}"),
                    line: line(n, unit),
                    want: Want::Date(today().checked_add(span).unwrap()),
                });
            }
        }
    }
    // A day alone.
    for (spelling, write) in DAYS_WITH_YEAR {
        for _ in 0..20 {
            let a = rng.date();
            cases.push(Case { form: format!("A / {spelling}"), line: write(a), want: Want::Date(a) });
        }
    }
    check(cases);
}

// Clock times across days ---------------------------------------------------------------------------

/// Ways to write a time of day, from minutes after midnight.
const CLOCKS: &[Spelling<i64>] = &[
    ("5pm", |m| format!("{}{}", (m / 60 + 11) % 12 + 1, if m < 720 { "am" } else { "pm" })),
    ("5:30 pm", |m| format!("{}:{:02} {}", (m / 60 + 11) % 12 + 1, m % 60, if m < 720 { "am" } else { "pm" })),
    ("17:30", |m| format!("{}:{:02}", m / 60, m % 60)),
];

const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

/// The first such weekday from today on (today is a Wednesday).
fn next_weekday(index: usize) -> Date {
    let today = today();
    (0..7)
        .map(|n| today.checked_add(jiff::Span::new().days(n)).unwrap())
        .find(|d| d.weekday().to_monday_zero_offset() as usize == index)
        .unwrap()
}

#[test]
fn clock_times_across_days() {
    let mut rng = Rng::new(3);
    let mut cases = Vec::new();
    for (clock, write) in CLOCKS {
        // Whole hours only for "5pm".
        let minutes = |rng: &mut Rng| if *clock == "5pm" { rng.range(0, 23) * 60 } else { rng.range(0, 95) * 15 };
        for _ in 0..12 {
            let a = rng.date();
            let b = rng.date_after(a, 10);
            let (ma, mb) = (minutes(&mut rng), minutes(&mut rng));
            let start = DateTime::from(a) + jiff::Span::new().minutes(ma);
            let end = DateTime::from(b) + jiff::Span::new().minutes(mb);
            push_forward(&mut cases, start, end, |want| {
                let (da, db) = (DAYS_WITH_YEAR[0].1(a), DAYS_WITH_YEAR[0].1(b));
                vec![
                    (
                        format!("A t to B t / {clock}"),
                        format!("{da} {} to {db} {}", write(ma), write(mb)),
                        want.clone(),
                    ),
                    (
                        format!("A t to B t in hours / {clock}"),
                        format!("{da} {} to {db} {} in hours", write(ma), write(mb)),
                        want.clone(),
                    ),
                    (format!("t A to t B / {clock}"), format!("{} {da} to {} {db}", write(ma), write(mb)), want),
                ]
            });
        }
        // Weekdays: the first from today on, the second the next one after it.
        for _ in 0..12 {
            let first = rng.range(0, 6) as usize;
            let second = (first + rng.range(1, 6) as usize) % 7;
            let a = next_weekday(first);
            let b = (1..=7)
                .map(|n| a.checked_add(jiff::Span::new().days(n)).unwrap())
                .find(|d| d.weekday().to_monday_zero_offset() as usize == second)
                .unwrap();
            let (ma, mb) = (minutes(&mut rng), minutes(&mut rng));
            let start = DateTime::from(a) + jiff::Span::new().minutes(ma);
            let end = DateTime::from(b) + jiff::Span::new().minutes(mb);
            let (wa, wb) = (WEEKDAYS[first], WEEKDAYS[second]);
            push_forward(&mut cases, start, end, |want| {
                vec![
                    (
                        format!("W t to W t / {clock}"),
                        format!("{wa} {} to {wb} {}", write(ma), write(mb)),
                        want.clone(),
                    ),
                    (
                        format!("W t to W t in hours / {clock}"),
                        format!("{wa} {} to {wb} {} in hours", write(ma), write(mb)),
                        want.clone(),
                    ),
                    (format!("t W to t W / {clock}"), format!("{} {wa} to {} {wb}", write(ma), write(mb)), want),
                ]
            });
        }
    }
    check(cases);
}

/// Adds the cases of a span of clock time, if it runs forward.
fn push_forward(
    cases: &mut Vec<Case>,
    start: DateTime,
    end: DateTime,
    lines: impl FnOnce(Want) -> Vec<(String, String, Want)>,
) {
    if end <= start {
        return;
    }
    let hours = start.until((JiffUnit::Minute, end)).unwrap().get_minutes();
    let want = Want::Hours(Number::ratio(hours, 60));
    cases.extend(lines(want).into_iter().map(|(form, line, want)| Case { form, line, want }));
}

// Money between words -------------------------------------------------------------------------------

/// Things money is spent on.
const NOUNS: &[&str] = &[
    "books",
    "food",
    "lunch",
    "taxi",
    "rent",
    "gifts",
    "coffee",
    "tickets",
    "groceries",
    "parking",
    "dinner",
    "snacks",
    "the plumber",
    "my phone",
    "train tickets",
    "drinks",
];

/// An amount with what it was for, from both as written.
type Item = fn(&str, &str) -> String;

/// Ways to write an amount with what it was for.
const ITEMS: &[(&str, Item)] = &[
    ("$a", |a, _| a.to_string()),
    ("$a for N", |a, n| format!("{a} for {n}")),
    ("$a on N", |a, n| format!("{a} on {n}")),
    ("$a N", |a, n| format!("{a} {n}")),
    ("N $a", |a, n| format!("{n} {a}")),
];

const JOINS: &[&str] = &[" + ", " and ", ", ", " plus "];

/// An amount of dollars as written: "$40", "$12.50", "$1,250".
fn dollars(rng: &mut Rng) -> (String, Number) {
    match rng.range(0, 2) {
        0 => {
            let n = rng.range(1, 500);
            (format!("${n}"), Number::from_i64(n))
        }
        1 => {
            let cents = rng.range(100, 50_000);
            (format!("${}.{:02}", cents / 100, cents % 100), Number::ratio(cents, 100))
        }
        _ => {
            let n = rng.range(1000, 9999);
            (format!("${},{:03}", n / 1000, n % 1000), Number::from_i64(n))
        }
    }
}

#[test]
fn sums_of_money_in_notes() {
    let mut rng = Rng::new(4);
    let mut cases = Vec::new();
    for (item, write) in ITEMS {
        for join in JOINS {
            for _ in 0..15 {
                let count = rng.range(2, 3);
                let mut total = Number::from_i64(0);
                let mut parts = Vec::new();
                for _ in 0..count {
                    let (text, n) = dollars(&mut rng);
                    total = total + n;
                    parts.push(write(&text, rng.pick(NOUNS)));
                }
                let line = parts.join(join);
                let line = if rng.chance(20) { format!("I spent {line}") } else { line };
                cases.push(Case { form: format!("{item} joined by {join:?}"), line, want: Want::Dollars(total) });
            }
        }
    }
    check(cases);
}

// Percentages ---------------------------------------------------------------------------------------

const PERCENTS: &[i64] = &[5, 10, 15, 20, 25, 30, 40, 50, 75, 150];

fn pct(p: i64) -> Number {
    Number::ratio(p, 100)
}

/// A template of an amount `x`, a second amount `y` above it and a percentage `p`: its form, the
/// line from `x` and `y` as written, and the answer.
type Percentage = (&'static str, fn(&str, &str, i64) -> String, fn(Number, Number, i64) -> Want);

/// Templates of percentages.
const PERCENTAGES: &[Percentage] = &[
    ("p% of x", |x, _, p| format!("{p}% of {x}"), |x, _, p| Want::Number(x * pct(p))),
    ("x + p%", |x, _, p| format!("{x} + {p}%"), |x, _, p| Want::Number(x * (Number::from_i64(1) + pct(p)))),
    ("x - p%", |x, _, p| format!("{x} - {p}%"), |x, _, p| Want::Number(x * (Number::from_i64(1) - pct(p)))),
    ("p% off x", |x, _, p| format!("{p}% off {x}"), |x, _, p| Want::Number(x * (Number::from_i64(1) - pct(p)))),
    ("p% on x", |x, _, p| format!("{p}% on {x}"), |x, _, p| Want::Number(x * (Number::from_i64(1) + pct(p)))),
    (
        "increase x by p%",
        |x, _, p| format!("increase {x} by {p}%"),
        |x, _, p| Want::Number(x * (Number::from_i64(1) + pct(p))),
    ),
    (
        "x increased by p%",
        |x, _, p| format!("{x} increased by {p}%"),
        |x, _, p| Want::Number(x * (Number::from_i64(1) + pct(p))),
    ),
    (
        "decrease x by p%",
        |x, _, p| format!("decrease {x} by {p}%"),
        |x, _, p| Want::Number(x * (Number::from_i64(1) - pct(p))),
    ),
    (
        "x decreased by p%",
        |x, _, p| format!("{x} decreased by {p}%"),
        |x, _, p| Want::Number(x * (Number::from_i64(1) - pct(p))),
    ),
    (
        "x is what % of y",
        |x, y, _| format!("{x} is what % of {y}"),
        |x, y, _| Want::Percent(x / y * Number::from_i64(100)),
    ),
    (
        "what % of y is x",
        |x, y, _| format!("what % of {y} is {x}"),
        |x, y, _| Want::Percent(x / y * Number::from_i64(100)),
    ),
    ("x as a % of y", |x, y, _| format!("{x} as a % of {y}"), |x, y, _| Want::Percent(x / y * Number::from_i64(100))),
    (
        "x is what % less than y",
        |x, y, _| format!("{x} is what % less than {y}"),
        |x, y, _| Want::Percent((y - x) / y * Number::from_i64(100)),
    ),
    (
        "y is what % more than x",
        |x, y, _| format!("{y} is what % more than {x}"),
        |x, y, _| Want::Percent((y - x) / x * Number::from_i64(100)),
    ),
    (
        "percentage change from x to y",
        |x, y, _| format!("percentage change from {x} to {y}"),
        |x, y, _| Want::Percent((y - x) / x * Number::from_i64(100)),
    ),
    (
        "% change from y to x",
        |x, y, _| format!("% change from {y} to {x}"),
        |x, y, _| Want::Percent((x - y) / y * Number::from_i64(100)),
    ),
    (
        "x to y is what % change",
        |x, y, _| format!("{x} to {y} is what % change"),
        |x, y, _| Want::Percent((y - x) / x * Number::from_i64(100)),
    ),
    ("p% of what is x", |x, _, p| format!("{p}% of what is {x}"), |x, _, p| Want::Number(x / pct(p))),
    ("x is p% of what", |x, _, p| format!("{x} is {p}% of what"), |x, _, p| Want::Number(x / pct(p))),
];

#[test]
fn percentages() {
    let mut rng = Rng::new(5);
    let mut cases = Vec::new();
    for (form, line, want) in PERCENTAGES {
        for money in [false, true] {
            for _ in 0..15 {
                let x = rng.range(1, 2000);
                let y = x + rng.range(1, 2000);
                let p = *rng.pick(PERCENTS);
                let write = |n: i64| if money { format!("${n}") } else { n.to_string() };
                let want = match want(Number::from_i64(x), Number::from_i64(y), p) {
                    Want::Number(n) if money => Want::Dollars(n),
                    w => w,
                };
                cases.push(Case {
                    form: format!("{form}{}", if money { " / money" } else { "" }),
                    line: line(&write(x), &write(y), p),
                    want,
                });
            }
        }
    }
    check(cases);
}

// Numbers that matter -------------------------------------------------------------------------------

/// An audit, not a test: in every line of the file `AUDIT_LINES`, each number is changed in turn,
/// and a line whose answer stays the same is listed: the number was lost on the way, as in
/// "3 weeks ago in days" = 1 day. `AUDIT_LINES=lines.txt cargo test --lib numbers_matter -- --ignored`.
#[test]
#[ignore]
fn numbers_matter() {
    let Ok(path) = std::env::var("AUDIT_LINES") else { return };
    let text = std::fs::read_to_string(path).unwrap();
    let config = Config {
        features: crate::config::Features { in_ambiguity_prefer_something_to_nothing: false, ..config().features },
        ..config()
    };
    let mut calc = calculator(config);
    let mut answer = |line: &str| {
        calc.clear();
        match calc.calculate(line) {
            // The value, not the text, which rounds: "$3.29/day" a year of $1,200 or $1,201.
            Ok(Some(a)) => Some((format!("{:?}", a.value()), a.text().to_string())),
            _ => None,
        }
    };
    let mut lost = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
        let Some(before) = answer(line) else { continue };
        for (start, end) in plain_numbers(line) {
            let n: f64 = line[start..end].parse().unwrap();
            // Two changes, one small and one large, so that "max(1, 5)" or "round 56 to 10" don't count.
            let same = [n + 1.0, n * 10.0 + 7.0].into_iter().all(|m| {
                let changed = format!("{}{m}{}", &line[..start], &line[end..]);
                answer(&changed).is_some_and(|after| after.0 == before.0)
            });
            if same {
                lost.push(format!("{line}  →  {}   (the same without {})", before.1, &line[start..end]));
                break;
            }
        }
    }
    assert!(lost.is_empty(), "{} lines lose a number:\n{}", lost.len(), lost.join("\n"));
}

/// Where the numbers of a line are that stand alone: not part of a date, a time, a word or a list.
fn plain_numbers(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_digit() || (bytes[i] == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)))
        {
            i += 1;
        }
        let glued = |b: Option<&u8>| b.is_some_and(|&b| b.is_ascii_alphanumeric() || b"/:-,_'".contains(&b));
        let before = start.checked_sub(1).map(|k| &bytes[k]);
        if !glued(before) && !glued(bytes.get(i)) {
            found.push((start, i));
        }
    }
    found
}

// Words of answers ----------------------------------------------------------------------------------

/// One of a unit spelled out is singular, however it was worked out: "60 minutes in hours" = 1 hour,
/// though a minute is a sixtieth of an hour, which a decimal doesn't hold exactly.
#[test]
fn one_is_singular() {
    let reg = registry();
    let mut spelled: Vec<(&str, crate::units::Unit)> = Vec::new();
    for spelling in reg.spellings() {
        let unit = reg.lookup(spelling).unwrap();
        if unit.single().is_some_and(|d| d.spelled && d.name != d.plural) && !spelled.iter().any(|(_, u)| *u == unit) {
            spelled.push((spelling, unit));
        }
    }
    let mut cases = Vec::new();
    for (_, big) in &spelled {
        for (_, small) in &spelled {
            let (b, s) = (big.single().unwrap(), small.single().unwrap());
            if b.dim != s.dim || b.scale <= s.scale {
                continue;
            }
            // How many of the small one make the big one, if a whole number.
            let Ok(k) = convert(&crate::value::Quantity::new(Number::from_i64(1), big.clone()), small) else {
                continue;
            };
            let k = k.number.round_dp(9);
            if !k.is_integer() || k.to_f64() > 1e7 {
                continue;
            }
            cases.push((format!("{k} {} in {}", s.plural, b.plural), format!("1 {}", b.name)));
        }
    }
    let mut calc = calculator(config());
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(line, want)| {
            calc.clear();
            let got = match calc.calculate(line) {
                Ok(Some(a)) => a.text().to_string(),
                other => format!("{other:?}"),
            };
            (got != *want).then(|| format!("{line}  →  {got}   [want {want}]"))
        })
        .collect();
    assert!(!cases.is_empty());
    assert!(wrong.is_empty(), "{} of {} lines:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
}
