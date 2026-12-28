//! Finding files in the library ([`Filter`]) and changing many of them at
//! once ([`Change`]): the ticked ones, or everything a filter matches.
//!
//! The search reads `engine_media.tsv`, a generated `tsvector` like the site
//! search's; not `engine_search` itself, which holds what visitors may find.

use engine_db::Timestamp;

use crate::library::{SOON_DAYS, checked_day, day, text};
use crate::sql;
use crate::store::{Media, MediaError, MediaStore, Row};

/// The most files one bulk change takes.
pub const MAX_BULK: i64 = 5000;

/// Where files are looked for.
#[derive(Debug, Clone, PartialEq)]
pub enum Within {
    /// In no folder.
    None,
    /// In any of these ([`crate::Folders::under`]).
    Folders(Vec<i64>),
}

/// Where the rights stand, as a filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightsAre {
    /// Without an end.
    Open,
    Soon,
    Expired,
    /// Ended or ending soon.
    Due,
}

/// What the library's list shows. The default is every public file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    /// Form attachments instead of the library.
    pub private: bool,
    /// `image` or `pdf`.
    pub family: Option<String>,
    /// Words of the name, title, description, keywords, caption or credit;
    /// each may be the start of a longer one.
    pub text: String,
    /// One keyword, whole.
    pub tag: String,
    pub within: Option<Within>,
    pub rights: Option<RightsAre>,
    /// `YYYY-MM-DD`: rights that end on this day or before.
    pub ends_by: Option<String>,
}

/// `words` as a `tsquery` that asks for all of them, each as a beginning.
/// Letters and digits only, so nothing in it is an operator.
fn prefix_query(words: &str) -> Option<String> {
    let all: Vec<String> = words
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(10)
        .map(|w| format!("'{}':*", w.chars().take(60).collect::<String>()))
        .collect();
    (!all.is_empty()).then(|| all.join(" & "))
}

/// Bind `$1` to `$9`, the conditions LIST, COUNT and MATCHING share.
macro_rules! bind_filter {
    ($sql:expr, $f:expr) => {{
        let f: &Filter = $f;
        let (from, to) = f.days();
        let (folders, nowhere) = match &f.within {
            // An empty list means "anywhere" to the statement; a folder that
            // is gone holds nothing.
            Some(Within::Folders(ids)) if ids.is_empty() => (vec![0], false),
            Some(Within::Folders(ids)) => (ids.clone(), false),
            Some(Within::None) => (Vec::new(), true),
            None => (Vec::new(), false),
        };
        $sql.bind(f.private)
            .bind(match f.family.as_deref() {
                Some("image") => Some("image/%"),
                Some("pdf") => Some("application/pdf"),
                _ => None,
            })
            .bind(prefix_query(&f.text))
            .bind(Some(f.tag.trim().to_string()).filter(|t| !t.is_empty()))
            .bind(folders)
            .bind(nowhere)
            .bind(from)
            .bind(to)
            .bind(f.rights == Some(RightsAre::Open))
    }};
}

impl Filter {
    /// The first and the last day the rights may end on.
    fn days(&self) -> (Option<String>, Option<String>) {
        let (from, to) = match self.rights {
            None | Some(RightsAre::Open) => (None, None),
            Some(RightsAre::Soon) => (Some(day(0)), Some(day(SOON_DAYS))),
            Some(RightsAre::Expired) => (None, Some(day(-1))),
            Some(RightsAre::Due) => (None, Some(day(SOON_DAYS))),
        };
        // ISO dates compare as text.
        let to = match (to, self.ends_by.clone()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        (from, to)
    }

    /// Refuses a day that is none.
    pub fn checked(mut self) -> Result<Filter, MediaError> {
        self.ends_by = checked_day(self.ends_by.as_deref())?;
        Ok(self)
    }
}

/// The files a change is for.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    Ids(Vec<i64>),
    /// Everything the filter matches: `shown` files when the editor looked.
    Matching {
        filter: Filter,
        shown: i64,
    },
}

/// A change to many files. What it doesn't name stays as it is.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Into a folder, or out of all.
    Move(Option<i64>),
    Tag(String),
    Untag(String),
    Rights {
        /// The last day of use; `Some(None)`: no end.
        ends: Option<Option<String>>,
        note: Option<String>,
        credit: Option<String>,
    },
}

/// What a bulk change did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub picked: i64,
    /// Fewer than `picked` when some were like that already (or had no room
    /// for another keyword).
    pub changed: i64,
}

fn one_tag(s: &str) -> Result<String, MediaError> {
    let tag = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if tag.is_empty() || tag.contains(',') {
        return Err(MediaError::Invalid("give one keyword".into()));
    }
    text("keyword", &tag, 100)
}

impl Change {
    fn checked(self) -> Result<Change, MediaError> {
        Ok(match self {
            Change::Move(to) => Change::Move(to),
            Change::Tag(t) => Change::Tag(one_tag(&t)?),
            Change::Untag(t) => Change::Untag(one_tag(&t)?),
            Change::Rights { ends, note, credit } => {
                if ends.is_none() && note.is_none() && credit.is_none() {
                    return Err(MediaError::Invalid(
                        "give a day, a rights note or a credit".into(),
                    ));
                }
                Change::Rights {
                    ends: match ends {
                        Some(d) => Some(checked_day(d.as_deref())?),
                        None => None,
                    },
                    note: note.map(|n| text("rights note", &n, 2000)).transpose()?,
                    credit: credit.map(|c| text("credit", &c, 300)).transpose()?,
                }
            }
        })
    }
}

impl MediaStore {
    /// The files `f` matches: the newest first, or the earliest end of
    /// rights first when it asks about that.
    pub async fn search(&self, f: &Filter, limit: i64, offset: i64) -> anyhow::Result<Vec<Media>> {
        let by_end = f.days() != (None, None);
        let rows: Vec<Row> = bind_filter!(sql::LIST, f)
            .bind(by_end)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.db)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn search_count(&self, f: &Filter) -> anyhow::Result<i64> {
        Ok(bind_filter!(sql::COUNT, f).scalar(&self.db).await?)
    }

    /// Change many files in one transaction: all of them or none. Rights
    /// that now have ended take effect with the next
    /// [`MediaStore::apply_rights`], which the caller starts.
    pub async fn apply(&self, pick: Pick, change: Change) -> Result<Applied, MediaError> {
        let change = change.checked()?;
        if let Change::Move(to) = change {
            self.folder_exists(to).await?;
        }
        let too_many = || {
            MediaError::Invalid(format!(
                "at most {MAX_BULK} files can be changed at once: narrow the search"
            ))
        };
        let mut tx = self.db.begin().await?;
        let ids: Vec<i64> = match pick {
            Pick::Ids(ids) if ids.is_empty() => {
                return Err(MediaError::Invalid("tick at least one file".into()));
            }
            Pick::Ids(ids) if ids.len() as i64 > MAX_BULK => return Err(too_many()),
            Pick::Ids(ids) => sql::PICKED.bind(ids).scalars(&mut tx).await?,
            Pick::Matching { filter, shown } => {
                if filter.private {
                    return Err(MediaError::Invalid(
                        "form attachments are not part of the library".into(),
                    ));
                }
                let filter = &filter.checked()?;
                let ids: Vec<i64> = bind_filter!(sql::MATCHING, filter)
                    .bind(MAX_BULK + 1)
                    .scalars(&mut tx)
                    .await?;
                let now = ids.len() as i64;
                if now > MAX_BULK {
                    return Err(too_many());
                }
                if now != shown {
                    return Err(MediaError::ListChanged { shown, now });
                }
                ids
            }
        };
        let (picked, now) = (ids.len() as i64, Timestamp::now());
        let changed = match change {
            Change::Move(to) => sql::BULK_MOVE.bind(ids).bind(to).bind(now),
            Change::Tag(t) => sql::BULK_TAG.bind(ids).bind(t).bind(now),
            Change::Untag(t) => sql::BULK_UNTAG.bind(ids).bind(t).bind(now),
            Change::Rights { ends, note, credit } => sql::BULK_RIGHTS
                .bind(ids)
                .bind(ends.is_some())
                .bind(ends.flatten())
                .bind(note)
                .bind(credit)
                .bind(now),
        }
        .execute(&mut tx)
        .await?;
        tx.commit().await?;
        Ok(Applied {
            picked,
            changed: changed as i64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_become_beginnings_and_nothing_else() {
        let q = |s| prefix_query(s);
        assert_eq!(q("harb"), Some("'harb':*".into()));
        assert_eq!(
            q("  Dusk | !forge_yard.jpg "),
            Some("'Dusk':* & 'forge':* & 'yard':* & 'jpg':*".into())
        );
        assert_eq!(q("a' & b\\"), Some("'a':* & 'b':*".into()));
        assert_eq!(q("ميناء"), Some("'ميناء':*".into()));
        assert_eq!(q(" &!()*: "), None);
    }

    #[test]
    fn the_earlier_day_counts() {
        let f = Filter {
            rights: Some(RightsAre::Due),
            ends_by: Some("2020-01-01".into()),
            ..Default::default()
        };
        assert_eq!(f.days(), (None, Some("2020-01-01".into())));
        let wrong = Filter {
            ends_by: Some("2020-02-30".into()),
            ..Default::default()
        };
        assert!(wrong.checked().is_err());
    }
}
