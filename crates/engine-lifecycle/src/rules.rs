//! Declarative validation rules, one evaluator for every place that saves:
//! content type fields (`types/*.toml`), app models ([`crate::model`]) and
//! form fields share these checks, so `min_length`, `pattern` or a range
//! mean the same everywhere and give the same messages.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

/// Errors of one save, per field (`_` for the whole record), in the order
/// found. Shown inline in the admin and returned as `{"fields": {...}}` by
/// the API.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FieldErrors(pub Vec<(String, String)>);

impl FieldErrors {
    pub fn push(&mut self, field: &str, msg: impl Into<String>) {
        self.0.push((field.to_string(), msg.into()));
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn extend(&mut self, other: FieldErrors) {
        self.0.extend(other.0);
    }
    /// The first message for `field`.
    pub fn get(&self, field: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(f, _)| f == field)
            .map(|(_, m)| m.as_str())
    }
}

impl fmt::Display for FieldErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<String> = self
            .0
            .iter()
            .map(|(field, msg)| format!("`{field}` {msg}"))
            .collect();
        write!(f, "invalid: {}", parts.join("; "))
    }
}

impl std::error::Error for FieldErrors {}

/// A regular expression the whole value must match, compiled once when
/// its definition is read (a bad pattern is an error then, not at a save).
/// Written without anchors: `[A-Z]{2}[0-9]{4}` matches the whole value.
#[derive(Clone)]
pub struct Pattern {
    src: String,
    re: regex::Regex,
}

impl Pattern {
    pub fn new(src: &str) -> Result<Pattern, String> {
        // A size limit keeps a pathological pattern from a type file
        // compiling into megabytes.
        let re = regex::RegexBuilder::new(&format!("^(?:{src})$"))
            .size_limit(1 << 20)
            .build()
            .map_err(|e| format!("pattern `{src}` is not a valid regular expression: {e}"))?;
        Ok(Pattern {
            src: src.to_string(),
            re,
        })
    }
    pub fn as_str(&self) -> &str {
        &self.src
    }
    pub fn matches(&self, s: &str) -> bool {
        self.re.is_match(s)
    }
}

impl fmt::Debug for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pattern({:?})", self.src)
    }
}

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.src == other.src
    }
}

impl Serialize for Pattern {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.src)
    }
}

impl<'de> Deserialize<'de> for Pattern {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Pattern::new(&s).map_err(serde::de::Error::custom)
    }
}

/// Text length in characters within `min..=max`.
pub fn check_length(s: &str, min: Option<usize>, max: Option<usize>) -> Result<(), String> {
    let n = s.chars().count();
    if let Some(min) = min
        && n < min
    {
        return Err(if min == 1 {
            "must not be empty".into()
        } else {
            format!("is shorter than {min} characters")
        });
    }
    match max {
        Some(max) if n > max => Err(format!("is longer than {max} characters")),
        _ => Ok(()),
    }
}

/// The whole of `s` matches `p` (`message` replaces the default text).
pub fn check_pattern(s: &str, p: &Pattern, message: Option<&str>) -> Result<(), String> {
    if p.matches(s) {
        Ok(())
    } else {
        Err(message
            .map(str::to_string)
            .unwrap_or_else(|| format!("must match the pattern {}", p.as_str())))
    }
}

/// `s` is one of `allowed`.
pub fn check_one_of(s: &str, allowed: &[String]) -> Result<(), String> {
    if allowed.iter().any(|a| a == s) {
        Ok(())
    } else {
        Err(format!("must be one of: {}", allowed.join(", ")))
    }
}

/// `v` within `min..=max`.
pub fn check_range<T: PartialOrd + fmt::Display + Copy>(
    v: T,
    min: Option<T>,
    max: Option<T>,
) -> Result<(), String> {
    if let Some(min) = min
        && v < min
    {
        return Err(format!("must be at least {min}"));
    }
    match max {
        Some(max) if v > max => Err(format!("must be at most {max}")),
        _ => Ok(()),
    }
}

/// Whether a JSON value counts as not given.
pub fn is_empty(v: &Json) -> bool {
    match v {
        Json::Null => true,
        Json::String(s) => s.trim().is_empty(),
        Json::Array(a) => a.is_empty(),
        _ => false,
    }
}

/// The rules of one field of an app model (content types keep theirs in
/// the type file and run the same checks).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rules {
    pub required: bool,
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub pattern: Option<Pattern>,
    pub pattern_message: Option<String>,
    pub one_of: Vec<String>,
    /// No other row has the same value (checked in the save's transaction;
    /// back it with a unique index for concurrent saves).
    pub unique: bool,
    /// Never shown in the audit log or sent in webhooks (`[redacted]`).
    pub sensitive: bool,
}

impl Rules {
    pub fn new() -> Rules {
        Rules::default()
    }
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }
    pub fn length(mut self, min: usize, max: usize) -> Self {
        self.min_length = Some(min);
        self.max_length = Some(max);
        self
    }
    pub fn max_length(mut self, max: usize) -> Self {
        self.max_length = Some(max);
        self
    }
    pub fn range(mut self, min: f64, max: f64) -> Self {
        self.min = Some(min);
        self.max = Some(max);
        self
    }
    /// A pattern the whole value must match; panics on an invalid one
    /// (registrations are code: a typo fails the first test). Use
    /// [`Pattern::new`] to handle the error.
    pub fn pattern(mut self, re: &str) -> Self {
        self.pattern = Some(Pattern::new(re).unwrap_or_else(|e| panic!("{e}")));
        self
    }
    pub fn pattern_message(mut self, m: &str) -> Self {
        self.pattern_message = Some(m.to_string());
        self
    }
    pub fn one_of(mut self, values: &[&str]) -> Self {
        self.one_of = values.iter().map(|s| s.to_string()).collect();
        self
    }
    pub fn unique(mut self) -> Self {
        self.unique = true;
        self
    }
    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }

    /// Check a value (`None`: not given). Text rules apply to strings,
    /// the range to numbers (and numeric strings).
    pub fn check(&self, v: Option<&Json>) -> Result<(), String> {
        let v = match v {
            Some(v) if !is_empty(v) => v,
            _ => {
                return if self.required {
                    Err("is required".into())
                } else {
                    Ok(())
                };
            }
        };
        match v {
            Json::String(s) => {
                check_length(s, self.min_length, self.max_length)?;
                if let Some(p) = &self.pattern {
                    check_pattern(s, p, self.pattern_message.as_deref())?;
                }
                if !self.one_of.is_empty() {
                    check_one_of(s, &self.one_of)?;
                }
                if self.min.is_some() || self.max.is_some() {
                    let n: f64 = s.trim().parse().map_err(|_| "must be a number")?;
                    check_range(n, self.min, self.max)?;
                }
            }
            Json::Number(n) => {
                if let Some(x) = n.as_f64() {
                    check_range(x, self.min, self.max)?;
                }
                if !self.one_of.is_empty() {
                    check_one_of(&n.to_string(), &self.one_of)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// A check across fields of one record (`[[checks]]` in a type file):
/// `field` must be after (greater than) or before another field's value
/// (dates, numbers, text), or is required when another field is given or
/// has a value. Skipped when a compared value is empty.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_with: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_when: Option<When>,
    /// Replaces the default message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// `required_when = { field = "kind", equals = "event" }`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct When {
    pub field: String,
    pub equals: Json,
}

impl Check {
    /// The fields it names, for checking them against the definition.
    pub fn fields(&self) -> Vec<&str> {
        let mut v = vec![self.field.as_str()];
        v.extend(self.after.as_deref());
        v.extend(self.before.as_deref());
        v.extend(self.required_with.as_deref());
        v.extend(self.required_when.as_ref().map(|w| w.field.as_str()));
        v
    }

    /// Exactly one condition is given, and it names other fields.
    pub fn well_formed(&self) -> Result<(), String> {
        let n = [
            self.after.is_some(),
            self.before.is_some(),
            self.required_with.is_some(),
            self.required_when.is_some(),
        ]
        .iter()
        .filter(|b| **b)
        .count();
        if n != 1 {
            return Err(format!(
                "check on `{}` needs exactly one of after, before, required_with, required_when",
                self.field
            ));
        }
        if self.fields()[1..].contains(&self.field.as_str()) {
            return Err(format!("check on `{}` compares it with itself", self.field));
        }
        Ok(())
    }

    /// The error for `record`, if the check fails.
    pub fn run(&self, record: &Map<String, Json>) -> Option<String> {
        let get = |f: &str| record.get(f).filter(|v| !is_empty(v));
        let mine = get(&self.field);
        let fail = |default: String| Some(self.message.clone().unwrap_or(default));
        if let Some(other) = &self.after {
            if let (Some(a), Some(b)) = (mine, get(other))
                && compare(a, b) != Some(std::cmp::Ordering::Greater)
            {
                return fail(format!("must be after `{other}`"));
            }
        } else if let Some(other) = &self.before {
            if let (Some(a), Some(b)) = (mine, get(other))
                && compare(a, b) != Some(std::cmp::Ordering::Less)
            {
                return fail(format!("must be before `{other}`"));
            }
        } else if let Some(other) = &self.required_with {
            if mine.is_none() && get(other).is_some() {
                return fail(format!("is required when `{other}` is given"));
            }
        } else if let Some(w) = &self.required_when
            && mine.is_none()
            && record
                .get(&w.field)
                .is_some_and(|v| loosely_equal(v, &w.equals))
        {
            return fail(format!(
                "is required when `{}` is {}",
                w.field,
                shown(&w.equals)
            ));
        }
        None
    }
}

fn shown(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Equal, with a number and its text form (form input) the same.
fn loosely_equal(a: &Json, b: &Json) -> bool {
    a == b || shown(a) == shown(b)
}

/// Numbers numerically, text (ISO dates) by its characters.
fn compare(a: &Json, b: &Json) -> Option<std::cmp::Ordering> {
    let num = |v: &Json| match v {
        Json::Number(n) => n.as_f64(),
        Json::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    match (num(a), num(b)) {
        (Some(x), Some(y)) => x.partial_cmp(&y),
        _ => match (a, b) {
            (Json::String(x), Json::String(y)) => Some(x.cmp(y)),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rules_check_text_numbers_and_choices() {
        let r = Rules::new()
            .required()
            .length(2, 5)
            .pattern("[a-z]+")
            .pattern_message("must be lowercase letters");
        assert_eq!(r.check(None), Err("is required".into()));
        assert_eq!(r.check(Some(&json!("  "))), Err("is required".into()));
        assert!(
            r.check(Some(&json!("a")))
                .unwrap_err()
                .contains("shorter than 2")
        );
        assert!(
            r.check(Some(&json!("abcdef")))
                .unwrap_err()
                .contains("longer than 5")
        );
        assert_eq!(
            r.check(Some(&json!("ab1"))),
            Err("must be lowercase letters".into())
        );
        assert!(r.check(Some(&json!("abc"))).is_ok());
        // Anchored: a match inside the value is not enough.
        let p = Pattern::new("[0-9]{3}").unwrap();
        assert!(p.matches("123") && !p.matches("a1234"));
        assert!(Pattern::new("(").is_err());
        let n = Rules::new().range(1.0, 10.0);
        assert!(n.check(Some(&json!(0))).unwrap_err().contains("at least 1"));
        assert!(
            n.check(Some(&json!("11")))
                .unwrap_err()
                .contains("at most 10")
        );
        assert!(n.check(Some(&json!(5))).is_ok());
        assert!(n.check(None).is_ok());
        let c = Rules::new().one_of(&["a", "b"]);
        assert!(
            c.check(Some(&json!("c")))
                .unwrap_err()
                .contains("one of: a, b")
        );
        assert!(c.check(Some(&json!("b"))).is_ok());
    }

    #[test]
    fn checks_across_fields() {
        let after: Check = serde_json::from_value(json!({
            "field": "ends_on", "after": "starts_on"
        }))
        .unwrap();
        after.well_formed().unwrap();
        let rec = |v: Json| v.as_object().unwrap().clone();
        assert_eq!(
            after.run(&rec(
                json!({"starts_on": "2026-05-02", "ends_on": "2026-05-01"})
            )),
            Some("must be after `starts_on`".into())
        );
        assert_eq!(
            after.run(&rec(
                json!({"starts_on": "2026-05-02", "ends_on": "2026-05-03"})
            )),
            None
        );
        assert_eq!(after.run(&rec(json!({"starts_on": "2026-05-02"}))), None);
        let nums: Check =
            serde_json::from_value(json!({"field": "min", "before": "max", "message": "too big"}))
                .unwrap();
        assert_eq!(nums.run(&rec(json!({"min": 9, "max": "10"}))), None);
        assert_eq!(
            nums.run(&rec(json!({"min": 10, "max": 9}))),
            Some("too big".into())
        );
        let with: Check =
            serde_json::from_value(json!({"field": "venue", "required_with": "date"})).unwrap();
        assert!(with.run(&rec(json!({"date": "2026-01-01"}))).is_some());
        assert!(with.run(&rec(json!({"date": null}))).is_none());
        let when: Check = serde_json::from_value(
            json!({"field": "venue", "required_when": {"field": "kind", "equals": "event"}}),
        )
        .unwrap();
        assert_eq!(
            when.run(&rec(json!({"kind": "event", "venue": ""}))),
            Some("is required when `kind` is event".into())
        );
        assert!(when.run(&rec(json!({"kind": "note"}))).is_none());
        let bad: Check =
            serde_json::from_value(json!({"field": "a", "after": "b", "before": "c"})).unwrap();
        assert!(bad.well_formed().is_err());
        let selfish: Check = serde_json::from_value(json!({"field": "a", "after": "a"})).unwrap();
        assert!(selfish.well_formed().is_err());
    }
}
