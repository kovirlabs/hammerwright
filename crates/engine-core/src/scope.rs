//! What part of a content type a role's rights cover: the sections and the
//! languages it is limited to.
//!
//! Only the data lives here, shared by the crate that stores rights
//! (`engine-auth`) and the one that knows items (`engine-content`, whose
//! `scope` module decides whether an item is covered, in Rust and in SQL).

use serde::{Deserialize, Serialize};

/// The limits of a role on a content type. An empty list does not limit;
/// with both lists filled, an item must be in one of the sections **and**
/// in one of the languages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    /// `path:<prefix>` or `term:<name>`, the forms of workflow definitions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<String>,
    /// Language tags. An item without a language is in none of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locales: Vec<String>,
}

impl Scope {
    /// Limits nothing.
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty() && self.locales.is_empty()
    }
}

/// Whether `s` is a section as an administrator may write it:
/// `path:<prefix>` or `term:<name>`, at most 200 characters.
pub fn valid_section(s: &str) -> bool {
    s.chars().count() <= 200
        && ["path:", "term:"]
            .iter()
            .any(|p| s.strip_prefix(p).is_some_and(|r| !r.trim().is_empty()))
}
