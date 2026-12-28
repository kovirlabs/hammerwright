//! The library's folders: a tree editors make, move and rename. A folder is
//! only a place in the library: a file's address never depends on it.
//!
//! The whole tree is read in one query and put in order here; there are at
//! most [`MAX_FOLDERS`]. Changes run one at a time under an advisory lock,
//! so two moves can't make a circle.

use std::collections::HashMap;

use engine_db::Timestamp;

use crate::library::text;
use crate::sql;
use crate::store::{MediaError, MediaStore};

pub const MAX_FOLDERS: usize = 1000;
/// Folders inside each other.
pub const MAX_DEPTH: usize = 8;

type Row = (i64, Option<i64>, String);

#[derive(Debug, Clone, PartialEq)]
pub struct Folder {
    pub id: i64,
    pub parent: Option<i64>,
    pub name: String,
    /// 1 at the top.
    pub depth: usize,
    /// `Campaigns / Spring`.
    pub path: String,
}

/// The tree, each folder followed by what is in it, by name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Folders(Vec<Folder>);

impl Folders {
    /// `rows` in the order folders of one parent are shown in.
    fn of(rows: Vec<Row>) -> Folders {
        let mut inside: HashMap<Option<i64>, Vec<(i64, String)>> = HashMap::new();
        for (id, parent, name) in rows {
            inside.entry(parent).or_default().push((id, name));
        }
        let mut out = Vec::new();
        // What is still to visit, the next one last.
        let mut todo: Vec<Folder> = Vec::new();
        let mut open = |todo: &mut Vec<Folder>, parent: Option<&Folder>| {
            let all = inside.remove(&parent.map(|p| p.id)).unwrap_or_default();
            todo.extend(all.into_iter().rev().map(|(id, name)| Folder {
                id,
                parent: parent.map(|p| p.id),
                depth: parent.map_or(1, |p| p.depth + 1),
                path: match parent {
                    Some(p) => format!("{} / {name}", p.path),
                    None => name.clone(),
                },
                name,
            }));
        };
        open(&mut todo, None);
        while let Some(f) = todo.pop() {
            open(&mut todo, Some(&f));
            out.push(f);
        }
        Folders(out)
    }

    pub fn all(&self) -> &[Folder] {
        &self.0
    }

    pub fn iter(&self) -> impl Iterator<Item = &Folder> {
        self.0.iter()
    }

    pub fn get(&self, id: i64) -> Option<&Folder> {
        self.0.iter().find(|f| f.id == id)
    }

    /// Folder `id` and everything inside it; empty if there is none.
    pub fn under(&self, id: i64) -> &[Folder] {
        let Some(at) = self.0.iter().position(|f| f.id == id) else {
            return &[];
        };
        let depth = self.0[at].depth;
        let more = self.0[at + 1..].iter().take_while(|f| f.depth > depth);
        &self.0[at..=at + more.count()]
    }

    /// Whether a folder called `name` may be in `parent`: `moving` is the
    /// folder that goes there, none a new one.
    fn check(
        &self,
        parent: Option<i64>,
        name: &str,
        moving: Option<i64>,
    ) -> Result<String, MediaError> {
        let no = |m: &str| Err(MediaError::Invalid(m.into()));
        let name = text("folder's name", name, 100)?;
        if name.is_empty() {
            return no("give the folder a name");
        }
        if name.contains(|c: char| c == '/' || c.is_control()) {
            return no("a folder's name can't contain \"/\"");
        }
        let above = match parent {
            None => 0,
            Some(p) => match self.get(p) {
                Some(f) => f.depth,
                None => return no("the folder it should be in is gone"),
            },
        };
        let tree = moving.map_or(&[][..], |m| self.under(m));
        if tree.iter().any(|f| Some(f.id) == parent) {
            return no("a folder can't be moved into itself");
        }
        let top = tree.first().map_or(1, |f| f.depth);
        let height = tree.iter().map(|f| f.depth + 1 - top).max().unwrap_or(1);
        if above + height > MAX_DEPTH {
            return Err(MediaError::Invalid(format!(
                "folders can be at most {MAX_DEPTH} deep"
            )));
        }
        let same = |f: &&Folder| {
            f.parent == parent
                && Some(f.id) != moving
                && f.name.to_lowercase() == name.to_lowercase()
        };
        if self.0.iter().find(same).is_some() {
            return Err(MediaError::Invalid(format!(
                "there is already a folder \"{name}\" there"
            )));
        }
        Ok(name)
    }
}

impl MediaStore {
    pub async fn folders(&self) -> anyhow::Result<Folders> {
        Ok(Folders::of(sql::FOLDERS.q().fetch_all(&self.db).await?))
    }

    /// How many files are directly in each folder that has any.
    pub async fn folder_files(&self) -> anyhow::Result<HashMap<i64, i64>> {
        let rows: Vec<(i64, i64)> = sql::FOLDER_FILES.q().fetch_all(&self.db).await?;
        Ok(rows.into_iter().collect())
    }

    /// Refuses a folder that is gone.
    pub(crate) async fn folder_exists(&self, id: Option<i64>) -> Result<(), MediaError> {
        let Some(id) = id else {
            return Ok(());
        };
        if sql::FOLDER_EXISTS.bind(id).scalar(&self.db).await? {
            Ok(())
        } else {
            Err(MediaError::Invalid("that folder is gone".into()))
        }
    }

    pub async fn add_folder(&self, parent: Option<i64>, name: &str) -> Result<i64, MediaError> {
        let mut tx = self.db.begin().await?;
        sql::FOLDERS_LOCK.q().execute(&mut tx).await?;
        let all = Folders::of(sql::FOLDERS.q().fetch_all(&mut tx).await?);
        if all.0.len() >= MAX_FOLDERS {
            return Err(MediaError::Invalid(format!(
                "the library has {MAX_FOLDERS} folders, the most it can have"
            )));
        }
        let name = all.check(parent, name, None)?;
        let id = sql::FOLDER_ADD
            .bind(parent)
            .bind(name)
            .bind(Timestamp::now())
            .scalar(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Rename folder `id` and put it (with all that is in it) into `parent`.
    pub async fn set_folder(
        &self,
        id: i64,
        parent: Option<i64>,
        name: &str,
    ) -> Result<(), MediaError> {
        let mut tx = self.db.begin().await?;
        sql::FOLDERS_LOCK.q().execute(&mut tx).await?;
        let all = Folders::of(sql::FOLDERS.q().fetch_all(&mut tx).await?);
        if all.get(id).is_none() {
            return Err(MediaError::NotFound);
        }
        let name = all.check(parent, name, Some(id))?;
        sql::FOLDER_SET
            .bind(id)
            .bind(parent)
            .bind(name)
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Delete an empty folder.
    pub async fn delete_folder(&self, id: i64) -> Result<(), MediaError> {
        let mut tx = self.db.begin().await?;
        sql::FOLDERS_LOCK.q().execute(&mut tx).await?;
        let all = Folders::of(sql::FOLDERS.q().fetch_all(&mut tx).await?);
        let tree = all.under(id);
        if tree.is_empty() {
            return Err(MediaError::NotFound);
        }
        if tree.len() > 1 || sql::FOLDER_HAS_FILES.bind(id).scalar(&mut tx).await? {
            return Err(MediaError::Invalid(
                "the folder isn't empty: move what is in it first".into(),
            ));
        }
        sql::FOLDER_DELETE.bind(id).execute(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Folders {
        // As the query gives them: by name.
        let row = |id, parent, name: &str| (id, parent, name.to_string());
        Folders::of(vec![
            row(4, Some(2), "Autumn"),
            row(1, None, "Campaigns"),
            row(3, None, "Press"),
            row(2, Some(1), "Spring"),
        ])
    }

    #[test]
    fn the_tree_is_in_reading_order() {
        let t = tree();
        let paths: Vec<_> = t.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "Campaigns",
                "Campaigns / Spring",
                "Campaigns / Spring / Autumn",
                "Press"
            ]
        );
        let ids = |id| t.under(id).iter().map(|f| f.id).collect::<Vec<_>>();
        assert_eq!(ids(1), [1, 2, 4]);
        assert_eq!(ids(3), [3]);
        assert!(ids(9).is_empty());
    }

    #[test]
    fn moves_that_make_no_tree_are_refused() {
        let t = tree();
        let ok = |parent, name: &str, moving| t.check(parent, name, moving).is_ok();
        assert!(ok(Some(3), " Spring ", Some(2)));
        assert!(ok(None, "campaigns", Some(1)), "only its case changes");
        assert!(!ok(Some(4), "Campaigns", Some(1)), "into itself");
        assert!(!ok(Some(1), "Campaigns", Some(1)));
        assert!(!ok(None, "PRESS", None), "the name is taken");
        assert!(!ok(Some(9), "New", None), "no such parent");
        assert!(!ok(None, " ", None) && !ok(None, "a/b", None));
        let deep = (1..=8).map(|i| (i, (i > 1).then(|| i - 1), format!("f{i}")));
        let deep = Folders::of(deep.chain([(9, None, "x".into())]).collect());
        assert!(deep.check(Some(8), "New", None).is_err());
        assert!(deep.check(Some(7), "New", None).is_ok());
        assert!(
            deep.check(Some(9), "f1", Some(1)).is_err(),
            "8 below another"
        );
        assert!(deep.check(Some(9), "f2", Some(2)).is_ok());
    }
}
