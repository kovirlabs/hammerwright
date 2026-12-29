//! A site's databases as the engine holds them: the site's pool, and a
//! second one for the users database when `[database] users_url` names one
//! (DECISIONS.md, "Two pools and migration targets").
//!
//! A feature is given the one pool its tables are in, [`Pools::site`] or
//! [`Pools::users`]; with one database they are the same pool. PostgreSQL
//! has no query across databases, so nothing may join the two, and no
//! transaction covers both.
//!
//! The migration runner's functions here take the whole list and run each
//! migration in its target's database (`crate::migrate`).

use std::borrow::Cow;

use anyhow::{Context, Result};

use crate::config::Databases;
use crate::migrate::{self, Migration, Status, Target};
use crate::{Db, DbConfig};

#[derive(Debug, Clone)]
pub struct Pools {
    pub site: Db,
    users: Option<Db>,
}

impl Pools {
    /// Both pools of `cfg`, each with its part of the connections.
    pub async fn connect(cfg: &Databases) -> Result<Pools> {
        let site = Db::connect(&cfg.site).await?;
        let users = match &cfg.users {
            Some(c) => Some(Db::connect(c).await.context("the users database")?),
            None => None,
        };
        Ok(Pools { site, users })
    }

    /// One database for everything.
    pub fn one(db: Db) -> Pools {
        Pools {
            site: db,
            users: None,
        }
    }

    /// Two databases (tests; the engine uses [`Pools::connect`]).
    pub fn two(site: Db, users: Db) -> Pools {
        Pools {
            site,
            users: Some(users),
        }
    }

    /// The pool accounts are in: the users database's, else the site's.
    pub fn users(&self) -> &Db {
        self.users.as_ref().unwrap_or(&self.site)
    }

    /// The users database's pool, when it is a database of its own.
    pub fn split(&self) -> Option<&Db> {
        self.users.as_ref()
    }

    /// Every pool once.
    pub fn each(&self) -> impl Iterator<Item = &Db> {
        std::iter::once(&self.site).chain(&self.users)
    }

    /// Whether a database is known to be down.
    pub fn is_down(&self) -> bool {
        self.each().any(|d| d.health().is_down())
    }

    /// A pool of `n` connections of its own for each ([`Db::reserved`]).
    pub fn reserved(&self, n: u32) -> Pools {
        Pools {
            site: self.site.reserved(n),
            users: self.users.as_ref().map(|d| d.reserved(n)),
        }
    }

    pub async fn close(&self) {
        for d in self.each() {
            d.close().await;
        }
    }

    /// Each pool with the migrations that belong in it.
    fn sets<'a>(&'a self, all: &'a [Migration]) -> Vec<(&'a Db, Cow<'a, [Migration]>)> {
        match &self.users {
            None => vec![(&self.site, Cow::Borrowed(all))],
            Some(users) => vec![
                (
                    &self.site,
                    Cow::Owned(migrate::of_target(all, Target::Site)),
                ),
                (users, Cow::Owned(migrate::of_target(all, Target::Users))),
            ],
        }
    }

    /// [`migrate::status`] of every migration, in its own database.
    pub async fn status(&self, all: &[Migration]) -> Result<Vec<Status>> {
        let mut out = Vec::new();
        for (db, set) in self.sets(all) {
            out.extend(migrate::status(db, &set).await?);
        }
        Ok(out)
    }

    /// [`migrate::pending`] in either database.
    pub async fn pending(&self, all: &[Migration]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for (db, set) in self.sets(all) {
            out.extend(migrate::pending(db, &set).await?);
        }
        Ok(out)
    }

    /// [`migrate::ahead`] in either database.
    pub async fn ahead(&self, all: &[Migration]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for db in self.each() {
            out.extend(migrate::ahead(db, all).await?);
        }
        Ok(out)
    }

    /// [`migrate::apply`]: the site's set, then the users'. With two
    /// databases, the site's gets stand-ins for the account tables its
    /// shipped migrations reference ([`Migration::with_account_refs`]).
    pub async fn apply(&self, all: &[Migration]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for (db, set) in self.sets(all) {
            let split = self.users.is_some();
            out.extend(migrate::apply_on(db, &set, false, split).await?);
        }
        if let Some(users) = &self.users {
            crate::records::share_cell(&self.site, users).await?;
        }
        Ok(out)
    }

    /// [`migrate::rollback`] over both databases as one history.
    pub async fn rollback(
        &self,
        all: &[Migration],
        to: Option<&str>,
        quiet: bool,
    ) -> Result<Vec<String>> {
        let dbs: Vec<(&Db, Option<Target>)> = match &self.users {
            None => vec![(&self.site, None)],
            Some(u) => vec![(&self.site, Some(Target::Site)), (u, Some(Target::Users))],
        };
        migrate::rollback_on(&dbs, all, to, quiet).await
    }
}

/// Whether every database of `cfg` takes a connection now
/// ([`crate::reachable`]).
pub async fn reachable(cfg: &Databases) -> Result<bool> {
    for c in cfg.each() {
        if !crate::reachable(c).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

impl From<Db> for Pools {
    /// One database.
    fn from(site: Db) -> Pools {
        Pools::one(site)
    }
}

impl From<DbConfig> for Databases {
    /// One database.
    fn from(site: DbConfig) -> Databases {
        Databases { site, users: None }
    }
}
