//! `[residency]`: the regions this site's data may be in, and the region
//! the operator says each place is in (spec v1.3, "Privacy tooling"; docs:
//! "site.toml").
//!
//! ```toml
//! [residency]
//! allowed = ["eu-central-1", "eu-west-3"]
//!
//! [residency.places]
//! site_database = "eu-central-1"
//! backup = "eu-west-3"
//! ```
//!
//! `engine doctor` holds the declaration against the configuration
//! ([`check`]). It can't find out where a server is: it checks what the
//! operator wrote, no more. Without the section nothing is checked.

use serde::{Deserialize, Serialize};

/// The places data goes to, as in `[residency.places]`, and what they are.
pub const PLACES: [(&str, &str); 7] = [
    ("site_database", "the site's database, with its replicas"),
    (
        "users_database",
        "the accounts' database, with its replicas",
    ),
    ("bucket", "the bucket published pages and media go to"),
    ("backup", "where backups are kept"),
    ("mail", "the mail relay"),
    ("key_service", "the key service"),
    ("audit_export", "the audit log's collector"),
];

/// `[residency]`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The regions data may be in: names of your choice, compared without
    /// regard to case.
    pub allowed: Vec<String>,
    #[serde(default)]
    pub places: Places,
}

/// `[residency.places]`: each place's region.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Places {
    pub site_database: Option<String>,
    pub users_database: Option<String>,
    pub bucket: Option<String>,
    pub backup: Option<String>,
    pub mail: Option<String>,
    pub key_service: Option<String>,
    pub audit_export: Option<String>,
}

impl Places {
    /// The stated region of a place of [`PLACES`].
    pub fn region(&self, place: &str) -> Option<&str> {
        match place {
            "site_database" => &self.site_database,
            "users_database" => &self.users_database,
            "bucket" => &self.bucket,
            "backup" => &self.backup,
            "mail" => &self.mail,
            "key_service" => &self.key_service,
            "audit_export" => &self.audit_export,
            _ => &None,
        }
        .as_deref()
        .map(str::trim)
    }
}

/// What the check says of one place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// Its region is not in `allowed`.
    Outside,
    /// The site uses it and its region is not stated.
    NotStated,
    /// The site doesn't use it, and no region is stated.
    NotUsed,
}

impl Verdict {
    pub fn fails(&self) -> bool {
        matches!(self, Verdict::Outside | Verdict::NotStated)
    }
}

impl Config {
    /// What is wrong with the section itself.
    pub fn problem(&self) -> Option<String> {
        if self.allowed.is_empty() || self.allowed.iter().any(|r| r.trim().is_empty()) {
            return Some(
                "[residency] allowed lists the regions data may be in, at least one".into(),
            );
        }
        PLACES
            .iter()
            .find(|(p, _)| self.places.region(p) == Some(""))
            .map(|(p, _)| format!("[residency.places] {p} is empty: state its region"))
    }

    fn allows(&self, region: &str) -> bool {
        self.allowed
            .iter()
            .any(|a| a.trim().to_lowercase() == region.to_lowercase())
    }
}

/// Every place of [`PLACES`] with what is stated and what that means.
/// `used`: whether the site's configuration sends data there. A stated
/// region counts for a place that is not used yet, too.
pub fn check(
    cfg: &Config,
    used: impl Fn(&str) -> bool,
) -> Vec<(&'static str, Option<String>, Verdict)> {
    PLACES
        .iter()
        .map(|(place, _)| {
            let region = cfg.places.region(place);
            let verdict = match region {
                Some(r) if cfg.allows(r) => Verdict::Allowed,
                Some(_) => Verdict::Outside,
                None if used(place) => Verdict::NotStated,
                None => Verdict::NotUsed,
            };
            (*place, region.map(str::to_string), verdict)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(t: &str) -> Config {
        toml::from_str(t).unwrap()
    }

    #[test]
    fn every_place_gets_a_verdict() {
        let c = cfg(
            "allowed = ['eu-1', 'EU-2']\n[places]\nsite_database = 'EU-1'\n\
                     backup = 'us-1'\nkey_service = 'eu-2'",
        );
        assert_eq!(c.problem(), None);
        let got = check(&c, |p| p != "bucket");
        assert_eq!(got.len(), PLACES.len());
        let of = |p: &str| got.iter().find(|g| g.0 == p).unwrap().2.clone();
        assert_eq!(of("site_database"), Verdict::Allowed);
        assert_eq!(of("key_service"), Verdict::Allowed);
        assert_eq!(of("backup"), Verdict::Outside);
        assert_eq!(of("mail"), Verdict::NotStated);
        assert_eq!(of("bucket"), Verdict::NotUsed);
    }

    #[test]
    fn the_places_are_the_sections_keys() {
        for (p, _) in PLACES {
            let c = cfg(&format!("allowed = ['x']\n[places]\n{p} = 'x'"));
            assert_eq!(c.places.region(p), Some("x"));
        }
        assert!(toml::from_str::<Config>("allowed = ['x']\n[places]\nmoon = 'x'").is_err());
        assert!(toml::from_str::<Config>("[places]\nmail = 'x'").is_err());
        assert!(cfg("allowed = []").problem().is_some());
        let empty = cfg("allowed = ['x']\n[places]\nmail = ' '").problem();
        assert!(empty.unwrap().contains("mail"));
    }
}
