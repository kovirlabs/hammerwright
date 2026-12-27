//! What an editor says about a file ([`Details`]), the rights that run out
//! ([`Rights`]), and `[media] withdraw_expired`.
//!
//! A file whose rights have ended keeps working by default: it is marked in
//! the library and in the picker. With `withdraw_expired = true` its public
//! folder is moved from `public/<id>` to `withdrawn/<id>`, so `/media/`
//! answers 410 whoever serves the folder, and its copies leave the bucket;
//! `media()` returns nothing for it. A later date, an empty one, or turning
//! the setting off puts everything back.

use engine_db::Timestamp;

use crate::store::{Media, MediaError, MediaStore, Row};
use crate::{process, sql};

/// Rights that end within this many days are "soon".
pub const SOON_DAYS: i64 = 30;

/// Where a file's rights stand on a day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rights {
    /// No end, or one further away than [`SOON_DAYS`].
    Fine,
    Soon,
    Expired,
}

impl Rights {
    pub fn as_str(self) -> &'static str {
        match self {
            Rights::Fine => "fine",
            Rights::Soon => "soon",
            Rights::Expired => "expired",
        }
    }
}

/// `YYYY-MM-DD` (UTC) `days` from now. ISO dates compare as text.
fn day(days: i64) -> String {
    let t = Timestamp::now().plus_seconds(days * 86_400);
    t.iso().chars().take(10).collect()
}

/// What an editor may change.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    pub alt: String,
    pub title: String,
    pub caption: String,
    pub credit: String,
    pub rights_note: String,
    /// `YYYY-MM-DD`: the last day the file may be used.
    pub rights_expires: Option<String>,
    pub keywords: String,
    /// From the left and from the top, 0 to 1; none is the centre.
    pub focal: Option<(f64, f64)>,
}

impl Details {
    pub fn of(m: &Media) -> Details {
        Details {
            alt: m.alt.clone(),
            title: m.title.clone(),
            caption: m.caption.clone(),
            credit: m.credit.clone(),
            rights_note: m.rights_note.clone(),
            rights_expires: m.rights_expires.clone(),
            keywords: m.keywords.clone(),
            focal: m.focal(),
        }
    }

    /// Trimmed and checked; the focal point in whole percents, which is
    /// what the crops' file names carry.
    fn checked(&self) -> Result<Details, MediaError> {
        let text = |what: &str, s: &str, max: usize| {
            let s = s.trim().replace("\r\n", "\n");
            if s.chars().count() > max {
                return Err(MediaError::Invalid(format!(
                    "the {what} is longer than {max} characters"
                )));
            }
            Ok(s)
        };
        let rights_expires = match self.rights_expires.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(d) => {
                // The parser takes more than plain dates.
                let ok = d.len() == 10
                    && chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
                        .is_ok_and(|p| p.format("%Y-%m-%d").to_string() == d);
                if !ok {
                    return Err(MediaError::Invalid(
                        "the date the rights end must be a day like 2027-03-31".into(),
                    ));
                }
                Some(d.to_string())
            }
        };
        let focal = match self.focal {
            None => None,
            Some((x, y)) if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) => {
                let r = |v: f64| (v * 100.0).round() / 100.0;
                Some((r(x), r(y)))
            }
            Some(_) => {
                return Err(MediaError::Invalid(
                    "the focal point must be between 0 and 100 percent".into(),
                ));
            }
        };
        Ok(Details {
            alt: text("description", &self.alt, 500)?,
            title: text("title", &self.title, 200)?,
            caption: text("caption", &self.caption, 1000)?,
            credit: text("credit", &self.credit, 300)?,
            rights_note: text("rights note", &self.rights_note, 2000)?,
            rights_expires,
            keywords: text("list of keywords", &self.keywords, 500)?,
            focal,
        })
    }
}

impl Media {
    /// Where the rights stand today (UTC).
    pub fn rights(&self) -> Rights {
        match self.rights_expires.as_deref() {
            Some(d) if d < day(0).as_str() => Rights::Expired,
            Some(d) if d <= day(SOON_DAYS).as_str() => Rights::Soon,
            _ => Rights::Fine,
        }
    }

    pub fn focal(&self) -> Option<(f64, f64)> {
        Some((self.focal_x?, self.focal_y?))
    }
}

impl MediaStore {
    /// Change what is said about a file read at `expected` version. New
    /// rights take effect at once.
    pub async fn set_details(
        &self,
        id: i64,
        expected: i32,
        d: &Details,
    ) -> Result<Media, MediaError> {
        let d = d.checked()?;
        let v: Option<i32> = sql::SET_DETAILS
            .bind(id)
            .bind(expected)
            .bind(d.alt)
            .bind(d.title)
            .bind(d.caption)
            .bind(d.credit)
            .bind(d.rights_note)
            .bind(d.rights_expires)
            .bind(d.keywords)
            .bind(d.focal.map(|f| f.0))
            .bind(d.focal.map(|f| f.1))
            .bind(Timestamp::now())
            .scalar_opt(&self.db)
            .await?;
        if v.is_none() {
            return Err(self.problem(id, expected).await?);
        }
        // Saved either way: the sweep tries again if the files can't move.
        if let Err(e) = self.settle(id).await {
            eprintln!("media: applying the rights of #{id}: {e:#}");
        }
        self.get(id).await?.ok_or(MediaError::NotFound)
    }

    /// Public files whose rights have ended or end soon, the earliest first.
    pub async fn expiring(&self, limit: i64, offset: i64) -> anyhow::Result<Vec<Media>> {
        let rows: Vec<Row> = sql::EXPIRING
            .bind(day(SOON_DAYS))
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.db)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn expiring_count(&self) -> anyhow::Result<i64> {
        Ok(sql::EXPIRING_COUNT
            .bind(day(SOON_DAYS))
            .scalar(&self.db)
            .await?)
    }

    /// Withdraw what is due and put back what no longer is; returns how
    /// many files changed. One indexed lookup when nothing is due.
    pub async fn apply_rights(&self) -> anyhow::Result<usize> {
        let due: Vec<i64> = sql::RIGHTS_DUE
            .bind(self.cfg.withdraw_expired)
            .bind(day(0))
            .scalars(&self.db)
            .await?;
        let mut n = 0;
        for id in due {
            match self.settle(id).await {
                Ok(true) => n += 1,
                Ok(false) => {}
                // One file's trouble doesn't hold up the others.
                Err(e) => eprintln!("media: applying the rights of #{id}: {e:#}"),
            }
        }
        Ok(n)
    }

    /// Bring file `id`'s folder, its copies in the bucket and its
    /// `withdrawn_at` in line with its rights. `true` if that changed.
    ///
    /// The row stays locked meanwhile (one node at a time) and is written
    /// last; every step can be repeated, so what a crash or an unreachable
    /// bucket leaves half done, the next run finishes.
    async fn settle(&self, id: i64) -> anyhow::Result<bool> {
        let mut tx = self.db.begin().await?;
        let row: Option<Row> = sql::GET_LOCKED.bind(id).fetch_optional(&mut tx).await?;
        let Some(m) = row.map(Media::from).filter(|m| !m.private) else {
            return Ok(false);
        };
        let out = self.cfg.withdraw_expired && m.rights() == Rights::Expired;
        let public = self.dir.join("public").join(id.to_string());
        let withdrawn = self.withdrawn_dir().join(id.to_string());
        let (from, to) = if out {
            (&public, &withdrawn)
        } else {
            (&withdrawn, &public)
        };
        let moved = tokio::fs::try_exists(from).await?;
        if !moved && m.withdrawn_at.is_some() == out {
            return Ok(false);
        }
        if moved {
            tokio::fs::create_dir_all(to.parent().unwrap_or(&self.dir)).await?;
            tokio::fs::rename(from, to).await?;
        }
        if let Some(st) = &self.public.0 {
            for (rel, mime) in Self::files_with_crops(&mut tx, &m).await? {
                if out {
                    st.delete(&rel).await?;
                } else {
                    let file = self.dir.join("public").join(&rel);
                    st.put(&rel, &tokio::fs::read(file).await?, mime).await?;
                }
            }
        }
        sql::SET_WITHDRAWN
            .bind(id)
            .bind(out.then(Timestamp::now))
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        let until = m.rights_expires.as_deref().unwrap_or("no end");
        if out {
            println!(
                "media: withdrew #{id} {}: its rights ended ({until})",
                m.file_name()
            );
        } else {
            println!("media: put back #{id} {} (rights: {until})", m.file_name());
        }
        Ok(true)
    }

    /// Remove crops cut around a focal point that has moved, a day after
    /// the move: pages published before it have been written again by then.
    pub async fn sweep_crops(&self) -> anyhow::Result<usize> {
        let old: Vec<(i64, String, String)> = sql::CROPS_OLD
            .bind(Timestamp::now().minus_days(1))
            .fetch_all(&self.db)
            .await?;
        let mut n = 0;
        for (id, ratio, focal) in old {
            let Some(m) = self.get(id).await? else {
                continue;
            };
            if focal == process::focal_key(m.focal()) {
                continue;
            }
            let Some(sizes) = self.crop_sizes(id, &ratio, &focal).await? else {
                continue;
            };
            for (w, _) in sizes {
                let file = m.crop_file(&ratio, &focal, w);
                match tokio::fs::remove_file(self.folder(&m).join(&file)).await {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
                if let Some(st) = &self.public.0 {
                    st.delete(&format!("{id}/{file}")).await?;
                }
            }
            sql::CROP_DELETE
                .bind(id)
                .bind(ratio)
                .bind(focal)
                .execute(&self.db)
                .await?;
            n += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_are_checked() {
        let date = |d: &str| {
            Details {
                rights_expires: Some(d.into()),
                ..Default::default()
            }
            .checked()
            .map(|d| d.rights_expires)
        };
        assert_eq!(date(" 2027-02-28 ").unwrap().as_deref(), Some("2027-02-28"));
        assert_eq!(date("").unwrap(), None);
        for bad in ["2027-02-30", "28.02.2027", "2027-2-8", "soon"] {
            assert!(date(bad).is_err(), "{bad}");
        }
        let focal = |x, y| {
            Details {
                focal: Some((x, y)),
                ..Default::default()
            }
            .checked()
            .map(|d| d.focal)
        };
        assert_eq!(focal(0.333, 1.0).unwrap(), Some((0.33, 1.0)));
        assert!(focal(1.2, 0.5).is_err());
        assert!(focal(f64::NAN, 0.5).is_err());
    }
}
