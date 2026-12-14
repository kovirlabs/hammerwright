//! Numbers, currency and dates for a locale ([`super::data`]), and time
//! zones (IANA names, read with `jiff`: the system's zoneinfo when it has
//! one, else the copy of the time zone database built into the binary).
//!
//! Stored times are UTC; a time is moved into a zone only to be shown. A
//! date without a time (`2026-11-30`, a `date` field) is a calendar day and
//! is never moved.

use super::data::{self, LocaleData};

/// `x` with between `min` and `max` fraction digits, the locale's decimal
/// sign, group separators and digits.
pub fn number(d: &LocaleData, x: f64, min: usize, max: usize) -> String {
    if !x.is_finite() {
        return x.to_string();
    }
    let max = max.min(12);
    let min = min.min(max);
    let s = format!("{:.*}", max, x.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let mut frac = frac.trim_end_matches('0').to_string();
    while frac.len() < min {
        frac.push('0');
    }
    let negative = x < 0.0 && (int.bytes().any(|b| b != b'0') || frac.bytes().any(|b| b != b'0'));
    let mut out = String::with_capacity(s.len() + 8);
    if negative {
        out.push('-');
    }
    // The first group (from the right) has three digits; later groups
    // have `group2` (3, or 2 for lakh/crore: 12,34,567).
    let grouped = int.len() >= 4 + (d.min_grouping.max(1) as usize - 1);
    let g2 = d.group2.max(1) as usize;
    for (i, c) in int.chars().enumerate() {
        let rest = int.len() - i;
        if grouped && i > 0 && rest >= 3 && (rest - 3) % g2 == 0 {
            out.push_str(d.group);
        }
        out.push(c);
    }
    if !frac.is_empty() {
        out.push_str(d.decimal);
        out.push_str(&frac);
    }
    native_digits(d, out)
}

fn native_digits(d: &LocaleData, s: String) -> String {
    match d.digits {
        None => s,
        Some(digits) => s
            .chars()
            .map(|c| match c.to_digit(10) {
                Some(n) if c.is_ascii_digit() => digits[n as usize],
                _ => c,
            })
            .collect(),
    }
}

/// A number as messages print it: integers whole, others with up to three
/// fraction digits.
pub fn plain_number(d: &LocaleData, x: f64) -> String {
    number(d, x, 0, 3)
}

/// `amount` of the currency `code` (ISO 4217): `$1,234.50`, `1.234,50 €`,
/// `1 234,50 zł`.
pub fn currency(d: &LocaleData, amount: f64, code: &str) -> String {
    let (symbol, digits) = data::currency(code);
    let n = number(d, amount.abs(), digits, digits);
    let body = d
        .currency
        .replace(' ', "\u{a0}")
        .replace('#', &n)
        .replace('¤', symbol);
    if amount < 0.0 && n.chars().any(|c| c.is_numeric() && c != '0' && c != '٠') {
        format!("-{body}")
    } else {
        body
    }
}

/// `x` (a fraction: 0.25) as a percentage.
pub fn percent(d: &LocaleData, x: f64, max: usize) -> String {
    let n = number(d, x * 100.0, 0, max);
    d.percent.replace(' ', "\u{a0}").replace('#', &n)
}

/// A moment or a calendar day read from a template value.
#[derive(Debug, Clone, PartialEq)]
pub enum When {
    /// A moment (stored UTC).
    At(jiff::Timestamp),
    /// A calendar day, never moved between zones.
    Day(jiff::civil::Date),
}

/// Read `2026-11-30T10:00:00Z` (any RFC 3339 time, or `2026-11-30
/// 10:00:00+00` as PostgreSQL writes it), `2026-11-30` or Unix seconds.
pub fn parse_when(s: &str) -> Option<When> {
    let s = s.trim();
    if s.len() == 10
        && let Ok(d) = s.parse::<jiff::civil::Date>()
    {
        return Some(When::Day(d));
    }
    if let Ok(t) = s.parse::<jiff::Timestamp>() {
        return Some(When::At(t));
    }
    // `2026-11-30 10:00:00+00`: a space instead of `T`, a short offset.
    if s.len() > 11 && s.as_bytes()[10] == b' ' {
        let mut t = s.replacen(' ', "T", 1);
        if let Some(p) = t.rfind(['+', '-'])
            && p > 10
            && t.len() - p == 3
        {
            t.push_str(":00");
        }
        if let Ok(t) = t.parse::<jiff::Timestamp>() {
            return Some(When::At(t));
        }
    }
    s.parse::<i64>()
        .ok()
        .and_then(|n| jiff::Timestamp::from_second(n).ok())
        .map(When::At)
}

/// A time zone by IANA name (`Europe/Warsaw`), `UTC` for empty or `UTC`.
pub fn zone(name: &str) -> Result<jiff::tz::TimeZone, String> {
    let name = name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case("utc") {
        return Ok(jiff::tz::TimeZone::UTC);
    }
    jiff::tz::TimeZone::get(name).map_err(|_| format!("no time zone `{name}`"))
}

/// Whether `name` is a time zone the engine can use.
pub fn valid_zone(name: &str) -> bool {
    zone(name).is_ok()
}

/// The fields a date pattern reads.
struct Parts {
    year: i16,
    month: i8,
    day: i8,
    /// 0 = Monday.
    weekday: usize,
    hour: i8,
    minute: i8,
    second: i8,
    zone: Option<String>,
}

fn parts(when: &When, tz: &jiff::tz::TimeZone) -> Parts {
    match when {
        When::Day(d) => Parts {
            year: d.year(),
            month: d.month(),
            day: d.day(),
            weekday: d.weekday().to_monday_zero_offset() as usize,
            hour: 0,
            minute: 0,
            second: 0,
            zone: None,
        },
        When::At(t) => {
            let z = t.to_zoned_datetime(tz.clone());
            let abbr = tz.to_offset_info(*t).abbreviation().to_string();
            Parts {
                year: z.year(),
                month: z.month(),
                day: z.day(),
                weekday: z.weekday().to_monday_zero_offset() as usize,
                hour: z.hour(),
                minute: z.minute(),
                second: z.second(),
                zone: Some(abbr),
            }
        }
    }
}

/// Write `p` with CLDR pattern letters.
fn pattern(d: &LocaleData, pat: &str, p: &Parts) -> String {
    let mut out = String::with_capacity(pat.len() + 16);
    let chars: Vec<char> = pat.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            // Quoted text; `''` is a quote.
            let mut j = i + 1;
            if chars.get(j) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            while j < chars.len() && chars[j] != '\'' {
                out.push(chars[j]);
                j += 1;
            }
            i = j + 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            out.push(c);
            i += 1;
            continue;
        }
        let mut n = 1;
        while chars.get(i + n) == Some(&c) {
            n += 1;
        }
        let h12 = || {
            let h = p.hour.rem_euclid(12);
            if h == 0 { 12 } else { h }
        };
        match (c, n) {
            ('d', 1) => out.push_str(&p.day.to_string()),
            ('d', _) => out.push_str(&format!("{:02}", p.day)),
            ('M' | 'L', 1) => out.push_str(&p.month.to_string()),
            ('M' | 'L', 2) => out.push_str(&format!("{:02}", p.month)),
            ('M' | 'L', 3) => out.push_str(d.months_abbr[(p.month - 1) as usize]),
            ('M' | 'L', _) => out.push_str(d.months[(p.month - 1) as usize]),
            ('y', 2) => out.push_str(&format!("{:02}", p.year.rem_euclid(100))),
            ('y', _) => out.push_str(&p.year.to_string()),
            ('E', 4) => out.push_str(d.weekdays[p.weekday]),
            ('E', _) => out.push_str(d.weekdays_abbr[p.weekday]),
            ('H', 1) => out.push_str(&p.hour.to_string()),
            ('H', _) => out.push_str(&format!("{:02}", p.hour)),
            ('h', 1) => out.push_str(&h12().to_string()),
            ('h', _) => out.push_str(&format!("{:02}", h12())),
            ('m', _) => out.push_str(&format!("{:02}", p.minute)),
            ('s', _) => out.push_str(&format!("{:02}", p.second)),
            ('a', _) => out.push_str(d.am_pm[usize::from(p.hour >= 12)]),
            ('z', _) => out.push_str(p.zone.as_deref().unwrap_or("")),
            _ => {
                for _ in 0..n {
                    out.push(c);
                }
            }
        }
        i += n;
    }
    native_digits(d, out)
}

/// A date style: `full`, `long`, `medium` (default) or `short`.
pub fn date_style(style: &str) -> Option<usize> {
    match style {
        "full" => Some(0),
        "long" => Some(1),
        "" | "medium" => Some(2),
        "short" => Some(3),
        _ => None,
    }
}

/// What to write: a style name or a CLDR pattern (anything else).
fn date_pattern<'a>(d: &'a LocaleData, style: &'a str) -> &'a str {
    match date_style(style) {
        Some(i) => d.date[i],
        None => style,
    }
}

/// `when` as a date in `tz`.
pub fn date(d: &LocaleData, when: &When, tz: &jiff::tz::TimeZone, style: &str) -> String {
    pattern(d, date_pattern(d, style), &parts(when, tz))
}

/// `when` as a time of day in `tz` (`short` without seconds, the default;
/// `medium` with them; `short z`/`medium z` with the zone's abbreviation).
pub fn time(d: &LocaleData, when: &When, tz: &jiff::tz::TimeZone, style: &str) -> String {
    let (style, with_zone) = match style.strip_suffix(" z") {
        Some(s) => (s, true),
        None => (style, false),
    };
    let pat = match style {
        "" | "short" => d.time[1],
        "medium" | "long" | "full" => d.time[0],
        other => other,
    };
    let mut s = pattern(d, pat, &parts(when, tz));
    if with_zone && let When::At(_) = when {
        let p = parts(when, tz);
        if let Some(z) = p.zone {
            s.push(' ');
            s.push_str(&z);
        }
    }
    s
}

/// `when` as a date and time in `tz`, joined as the locale does; with the
/// zone's abbreviation when `zone` is true. A calendar day has no time.
pub fn datetime(
    d: &LocaleData,
    when: &When,
    tz: &jiff::tz::TimeZone,
    style: &str,
    zone: bool,
) -> String {
    let day = date(d, when, tz, style);
    if let When::Day(_) = when {
        return day;
    }
    let t = time(d, when, tz, if zone { "short z" } else { "short" });
    d.datetime.replace("{1}", &day).replace("{0}", &t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::data::for_tag;

    #[test]
    fn numbers_per_locale() {
        assert_eq!(number(for_tag("en"), 1234567.891, 0, 2), "1,234,567.89");
        assert_eq!(number(for_tag("de"), 1234.5, 2, 2), "1.234,50");
        assert_eq!(number(for_tag("pl"), 1234.0, 0, 0), "1234");
        assert_eq!(number(for_tag("pl"), 12345.0, 0, 0), "12\u{a0}345");
        assert_eq!(number(for_tag("fr"), -1234.25, 0, 2), "-1\u{202f}234,25");
        assert_eq!(number(for_tag("ar"), 1234.5, 0, 2), "١٬٢٣٤٫٥");
        assert_eq!(number(for_tag("en"), -0.001, 0, 2), "0");
        assert_eq!(plain_number(for_tag("en"), 3.0), "3");
    }

    #[test]
    fn currency_per_locale() {
        assert_eq!(currency(for_tag("en"), 1234.5, "USD"), "$1,234.50");
        assert_eq!(currency(for_tag("de"), 1234.5, "EUR"), "1.234,50\u{a0}€");
        assert_eq!(currency(for_tag("pl"), 1234.5, "PLN"), "1234,50\u{a0}zł");
        assert_eq!(currency(for_tag("en"), -5.0, "GBP"), "-£5.00");
        assert_eq!(currency(for_tag("en"), 1500.0, "JPY"), "¥1,500");
        assert_eq!(currency(for_tag("en"), 2.0, "XYZ"), "XYZ2.00");
        // East Africa and Bangladesh: the Ugandan shilling has no minor unit.
        assert_eq!(currency(for_tag("en"), 1234.5, "KES"), "Ksh1,234.50");
        assert_eq!(currency(for_tag("en"), 1234.5, "TZS"), "TSh1,234.50");
        assert_eq!(currency(for_tag("en"), 15000.0, "UGX"), "USh15,000");
        assert_eq!(currency(for_tag("en"), 1234.5, "BDT"), "৳1,234.50");
        assert_eq!(
            currency(for_tag("fr"), 1234.5, "KES"),
            "1\u{202f}234,50\u{a0}Ksh"
        );
        assert_eq!(percent(for_tag("de"), 0.256, 1), "25,6\u{a0}%");
    }

    #[test]
    fn dates_in_zones() {
        let when = parse_when("2026-11-30T23:30:00Z").unwrap();
        let utc = zone("UTC").unwrap();
        let waw = zone("Europe/Warsaw").unwrap();
        let ny = zone("America/New_York").unwrap();
        assert_eq!(date(for_tag("en"), &when, &utc, "medium"), "Nov 30, 2026");
        // Past midnight in Warsaw: the next day there.
        assert_eq!(date(for_tag("pl"), &when, &waw, "long"), "1 grudnia 2026");
        assert_eq!(
            date(for_tag("pl"), &when, &waw, "full"),
            "wtorek, 1 grudnia 2026"
        );
        assert_eq!(time(for_tag("en"), &when, &ny, "short"), "6:30 PM");
        assert_eq!(time(for_tag("en-GB"), &when, &waw, "short z"), "00:30 CET");
        assert_eq!(
            datetime(for_tag("en"), &when, &utc, "medium", true),
            "Nov 30, 2026, 11:30 PM UTC"
        );
        assert_eq!(date(for_tag("ar"), &when, &utc, "long"), "٣٠ نوفمبر ٢٠٢٦");
        assert_eq!(
            date(for_tag("es"), &when, &utc, "long"),
            "30 de noviembre de 2026"
        );
        assert_eq!(date(for_tag("en"), &when, &utc, "y-MM-dd"), "2026-11-30");
        // A calendar day stays the same day in every zone.
        let day = parse_when("2026-11-30").unwrap();
        assert_eq!(date(for_tag("en"), &day, &ny, "medium"), "Nov 30, 2026");
        assert_eq!(
            datetime(for_tag("en"), &day, &ny, "medium", true),
            "Nov 30, 2026"
        );
    }

    #[test]
    fn swahili_hindi_bengali() {
        let (sw, hi, bn) = (for_tag("sw"), for_tag("hi"), for_tag("bn"));
        // Seven digits: lakh/crore grouping for Hindi and Bengali, and
        // Bengali digits by default.
        assert_eq!(number(sw, 1234567.0, 0, 0), "1,234,567");
        assert_eq!(number(hi, 1234567.0, 0, 0), "12,34,567");
        assert_eq!(number(bn, 1234567.0, 0, 0), "১২,৩৪,৫৬৭");
        assert_eq!(number(hi, 123456789.5, 0, 1), "12,34,56,789.5");
        assert_eq!(number(hi, 1234.0, 0, 0), "1,234");
        assert_eq!(number(hi, 123.0, 0, 0), "123");
        // Prices.
        assert_eq!(currency(sw, 1234.5, "USD"), "$\u{a0}1,234.50");
        assert_eq!(currency(hi, 123456.5, "INR"), "₹1,23,456.50");
        assert_eq!(currency(bn, 123456.5, "INR"), "১,২৩,৪৫৬.৫০₹");
        assert_eq!(currency(hi, -5.0, "INR"), "-₹5.00");
        assert_eq!(percent(bn, 0.25, 0), "২৫%");
        // Long and full dates.
        let when = parse_when("2026-11-30T10:00:00Z").unwrap();
        let utc = zone("UTC").unwrap();
        assert_eq!(date(sw, &when, &utc, "long"), "30 Novemba 2026");
        assert_eq!(date(sw, &when, &utc, "full"), "Jumatatu, 30 Novemba 2026");
        assert_eq!(date(hi, &when, &utc, "long"), "30 नवंबर 2026");
        assert_eq!(date(hi, &when, &utc, "full"), "सोमवार, 30 नवंबर 2026");
        assert_eq!(date(bn, &when, &utc, "long"), "৩০ নভেম্বর, ২০২৬");
        assert_eq!(date(bn, &when, &utc, "full"), "সোমবার, ৩০ নভেম্বর, ২০২৬");
        assert_eq!(time(hi, &when, &utc, "short"), "10:00 am");
        assert_eq!(time(sw, &when, &utc, "short"), "10:00");
    }

    #[test]
    fn times_as_postgres_and_unix_write_them() {
        let a = parse_when("2026-11-30 10:00:00+00").unwrap();
        let b = parse_when("2026-11-30T10:00:00.123456Z").unwrap();
        let c = parse_when("1796032800").unwrap();
        let utc = zone("").unwrap();
        for w in [a, b, c] {
            assert_eq!(time(for_tag("en-GB"), &w, &utc, "short"), "10:00");
        }
        assert!(parse_when("soon").is_none());
        assert!(zone("Mars/Olympus").is_err());
        assert!(valid_zone("Asia/Tokyo"));
    }
}
