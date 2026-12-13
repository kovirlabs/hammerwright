//! CLDR cardinal plural rules (<https://cldr.unicode.org>, "Language
//! Plural Rules"), written out for the languages the engine knows. A
//! language not listed uses English's rule (`one` for 1, else `other`) and
//! `engine doctor` says so.

/// A plural category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl Category {
    pub fn as_str(self) -> &'static str {
        match self {
            Category::Zero => "zero",
            Category::One => "one",
            Category::Two => "two",
            Category::Few => "few",
            Category::Many => "many",
            Category::Other => "other",
        }
    }
}

/// CLDR's operands of a number: `n` absolute value, `i` integer digits,
/// `v` visible fraction digits, `f` the fraction digits as a number.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Operands {
    pub n: f64,
    pub i: u64,
    pub v: u32,
    pub f: u64,
}

impl Operands {
    /// The operands of `x` as it would be written with at most six
    /// fraction digits (trailing zeros are not visible).
    pub fn from_f64(x: f64) -> Self {
        let n = x.abs();
        if !n.is_finite() {
            return Operands {
                n: 0.0,
                i: 0,
                v: 0,
                f: 0,
            };
        }
        let s = format!("{n:.6}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        let (int, frac) = s.split_once('.').unwrap_or((s, ""));
        Operands {
            n,
            i: int.parse().unwrap_or(u64::MAX),
            v: frac.len() as u32,
            f: frac.parse().unwrap_or(0),
        }
    }
}

type Rule = fn(&Operands) -> Category;

fn one_other(o: &Operands) -> Category {
    // en, de, nl, sv, da, nb, fi, it, es, ca, el, et, hu, tr...: one is the
    // integer 1 written without fraction digits.
    if o.i == 1 && o.v == 0 {
        Category::One
    } else {
        Category::Other
    }
}

fn french(o: &Operands) -> Category {
    // fr, pt (Brazil's rule is CLDR's `pt`): one for 0 and 1 (and 1.5).
    if o.i <= 1 {
        Category::One
    } else {
        Category::Other
    }
}

fn hindi(o: &Operands) -> Category {
    // hi, bn (and gu, kn, as, fa...): `i = 0 or n = 1`, so one for 0, every
    // fraction below 1, and 1 itself; 1.5 and 2 are other.
    if o.i == 0 || o.n == 1.0 {
        Category::One
    } else {
        Category::Other
    }
}

fn polish(o: &Operands) -> Category {
    let (i, v) = (o.i, o.v);
    if i == 1 && v == 0 {
        Category::One
    } else if v == 0 && (2..=4).contains(&(i % 10)) && !(12..=14).contains(&(i % 100)) {
        Category::Few
    } else if v == 0
        && ((i != 1 && i % 10 <= 1)
            || (5..=9).contains(&(i % 10))
            || (12..=14).contains(&(i % 100)))
    {
        Category::Many
    } else {
        Category::Other
    }
}

fn east_slavic(o: &Operands) -> Category {
    // ru, uk, be.
    let (i, v) = (o.i, o.v);
    if v == 0 && i % 10 == 1 && i % 100 != 11 {
        Category::One
    } else if v == 0 && (2..=4).contains(&(i % 10)) && !(12..=14).contains(&(i % 100)) {
        Category::Few
    } else if v == 0
        && (i % 10 == 0 || (5..=9).contains(&(i % 10)) || (11..=14).contains(&(i % 100)))
    {
        Category::Many
    } else {
        Category::Other
    }
}

fn czech(o: &Operands) -> Category {
    // cs, sk.
    if o.i == 1 && o.v == 0 {
        Category::One
    } else if (2..=4).contains(&o.i) && o.v == 0 {
        Category::Few
    } else if o.v != 0 {
        Category::Many
    } else {
        Category::Other
    }
}

fn arabic(o: &Operands) -> Category {
    let n = o.n;
    let whole = n.fract() == 0.0;
    let n100 = (n % 100.0) as u64;
    if n == 0.0 {
        Category::Zero
    } else if n == 1.0 {
        Category::One
    } else if n == 2.0 {
        Category::Two
    } else if whole && (3..=10).contains(&n100) {
        Category::Few
    } else if whole && (11..=99).contains(&n100) {
        Category::Many
    } else {
        Category::Other
    }
}

fn hebrew(o: &Operands) -> Category {
    if (o.i == 1 && o.v == 0) || (o.i == 0 && o.v != 0) {
        Category::One
    } else if o.i == 2 && o.v == 0 {
        Category::Two
    } else {
        Category::Other
    }
}

fn other_only(_: &Operands) -> Category {
    Category::Other
}

const RULES: &[(&str, Rule)] = &[
    ("ar", arabic),
    ("be", east_slavic),
    ("bn", hindi),
    ("ca", one_other),
    ("cs", czech),
    ("da", one_other),
    ("de", one_other),
    ("el", one_other),
    ("en", one_other),
    ("es", one_other),
    ("et", one_other),
    ("fi", one_other),
    ("fr", french),
    ("he", hebrew),
    ("hi", hindi),
    ("hu", one_other),
    ("id", other_only),
    ("it", one_other),
    ("ja", other_only),
    ("ko", other_only),
    ("nb", one_other),
    ("nl", one_other),
    ("nn", one_other),
    ("no", one_other),
    ("pl", polish),
    ("pt", french),
    ("ru", east_slavic),
    ("sk", czech),
    ("sv", one_other),
    ("sw", one_other),
    ("th", other_only),
    ("tr", one_other),
    ("uk", east_slavic),
    ("vi", other_only),
    ("zh", other_only),
];

/// The rule of `tag`'s language, if the engine knows it.
pub fn known(tag: &str) -> Option<Rule> {
    let lang = tag.split(['-', '_']).next().unwrap_or(tag);
    RULES
        .binary_search_by(|(l, _)| (*l).cmp(lang))
        .ok()
        .map(|i| RULES[i].1)
}

/// The rule of `tag`'s language; English's for languages not listed.
pub fn rules_for(tag: &str) -> Rule {
    // Portugal's Portuguese follows the one/other rule; `pt` (Brazil) the
    // French one.
    if tag.eq_ignore_ascii_case("pt-PT") {
        return one_other;
    }
    known(tag).unwrap_or(one_other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat(tag: &str, x: f64) -> &'static str {
        rules_for(tag)(&Operands::from_f64(x)).as_str()
    }

    #[test]
    fn rules_are_sorted_for_lookup() {
        assert!(RULES.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn cldr_examples() {
        assert_eq!(cat("en", 1.0), "one");
        assert_eq!(cat("en", 1.5), "other");
        assert_eq!(cat("en-GB", 0.0), "other");
        assert_eq!(cat("pl", 1.0), "one");
        for n in [2.0, 3.0, 4.0, 22.0, 104.0] {
            assert_eq!(cat("pl", n), "few", "{n}");
        }
        for n in [0.0, 5.0, 11.0, 12.0, 14.0, 21.0, 112.0] {
            assert_eq!(cat("pl", n), "many", "{n}");
        }
        assert_eq!(cat("pl", 1.5), "other");
        assert_eq!(cat("ru", 21.0), "one");
        assert_eq!(cat("ru", 11.0), "many");
        assert_eq!(cat("ar", 0.0), "zero");
        assert_eq!(cat("ar", 2.0), "two");
        assert_eq!(cat("ar", 3.0), "few");
        assert_eq!(cat("ar", 11.0), "many");
        assert_eq!(cat("ar", 100.0), "other");
        assert_eq!(cat("fr", 0.0), "one");
        assert_eq!(cat("cs", 2.5), "many");
        assert_eq!(cat("ja", 1.0), "other");
        assert_eq!(cat("pt-PT", 0.0), "other");
        assert_eq!(cat("xx", 1.0), "one");
        assert!(known("xx").is_none());
    }

    #[test]
    fn swahili_hindi_bengali() {
        // CLDR: sw is `i = 1 and v = 0`; hi and bn are `i = 0 or n = 1`.
        let cases = [
            ("sw", ["other", "other", "one", "other", "other"]),
            ("hi", ["one", "one", "one", "other", "other"]),
            ("bn", ["one", "one", "one", "other", "other"]),
        ];
        for (tag, want) in cases {
            for (x, w) in [0.0, 0.5, 1.0, 2.0, 21.0].into_iter().zip(want) {
                assert_eq!(cat(tag, x), w, "{tag} {x}");
            }
            assert!(known(tag).is_some(), "{tag}");
        }
        assert_eq!(cat("hi", 1.5), "other");
        assert_eq!(cat("bn-IN", 0.25), "one");
        assert_eq!(cat("sw", 1.5), "other");
    }
}
