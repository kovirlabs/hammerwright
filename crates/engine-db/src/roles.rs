//! The database logins of a site: an owner and a request role for each of
//! its databases.
//!
//! * The **owner** (`<site>_owner`) owns the site's database, its `public`
//!   schema and every table in it. Only `engine migrate` uses it
//!   (`ENGINE_DATABASE_OWNER_URL`, or `[database] owner_url`); `engine
//!   serve` never reads that setting.
//! * The **request role** (`<site>_app`, `ENGINE_DATABASE_URL`) is what the
//!   server, its jobs and every other command run as. It may read and
//!   write rows (`SELECT`, `INSERT`, `UPDATE`, `DELETE`, and the sequences)
//!   and nothing else: no `CREATE`, `DROP`, `ALTER`, `TRUNCATE`, no
//!   superuser, no new roles or databases. An SQL injection can't change
//!   the schema or reach the shell (`COPY ... TO PROGRAM` needs a
//!   superuser).
//!
//! The site's accounts have a database of their own, `<site>_users`, with
//! an owner and a request role of its own (`<site>_users_owner`,
//! `<site>_users_app`): the engine opens it as a second pool when
//! `ENGINE_DATABASE_USERS_URL` is set (`config::Databases`). An injection
//! through a content query reaches a login that can't open it.
//!
//! No login can connect to any database but its own (the site's
//! other one, or another site's): `CONNECT` is revoked from `PUBLIC` and
//! granted to that database's request role only; its owner has it by
//! owning the database.
//!
//! [`setup_script`] is the SQL a PostgreSQL superuser runs once per site
//! (`engine migrate roles --name <site>` prints it). [`grant`] is run by
//! `engine migrate`, as the owner, after the migrations, so the request
//! role can use tables made before the default privileges were set (an
//! existing site whose single login becomes its owner).
//!
//! A site with one login (development, or before the split) still works:
//! without an owner URL, `engine migrate` uses `ENGINE_DATABASE_URL`;
//! `engine doctor` then says the requests run with schema rights.

use anyhow::{Result, bail};

use crate::Db;
use crate::sql::{query, raw};

/// A role or database name: `[a-z_][a-z0-9_]{0,62}` (quoted anyway).
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

fn ident(name: &str) -> Result<String> {
    if !valid_name(name) {
        bail!("`{name}` is not a usable role or database name (lower-case letters, digits, _)");
    }
    Ok(format!("\"{name}\""))
}

/// The statements a superuser runs for one database, in two parts: on any
/// database of the server (`cluster`), then connected to the new database
/// (`in_database`).
pub struct Setup {
    pub database: String,
    pub owner: String,
    pub app: String,
    pub cluster: Vec<String>,
    pub in_database: Vec<String>,
}

/// The owner and request roles of the database `name` (`<name>_owner`,
/// `<name>_app`): the site's, or its [`users_database`].
pub fn names(name: &str) -> (String, String) {
    (format!("{name}_owner"), format!("{name}_app"))
}

/// The users database of the site `name`.
pub fn users_database(name: &str) -> String {
    format!("{name}_users")
}

/// What a superuser runs to give the site `name` its two databases, the
/// site's (`<name>`) and the users' (`<name>_users`), each with an owner
/// and a request role (no passwords: set them with `\password`).
pub fn setup(name: &str) -> Result<[Setup; 2]> {
    Ok([setup_one(name)?, setup_one(&users_database(name))?])
}

fn setup_one(database: &str) -> Result<Setup> {
    let (owner, app) = names(database);
    let (d, o, a) = (ident(database)?, ident(&owner)?, ident(&app)?);
    let attrs = "LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS";
    Ok(Setup {
        cluster: vec![
            format!("CREATE ROLE {o} {attrs}"),
            format!("CREATE ROLE {a} {attrs}"),
            format!("CREATE DATABASE {d} OWNER {o}"),
            // No other login (the site's other database's, another
            // site's) may connect.
            format!("REVOKE ALL ON DATABASE {d} FROM PUBLIC"),
            format!("GRANT CONNECT, TEMPORARY ON DATABASE {d} TO {a}"),
        ],
        in_database: vec![
            format!("ALTER SCHEMA public OWNER TO {o}"),
            // Up to PostgreSQL 14 everyone may create in `public`.
            "REVOKE ALL ON SCHEMA public FROM PUBLIC".into(),
            format!("GRANT USAGE ON SCHEMA public TO {a}"),
        ],
        database: database.to_string(),
        owner,
        app,
    })
}

/// [`setup`] as a `psql` script.
pub fn setup_script(name: &str) -> Result<String> {
    let both = setup(name)?;
    let [site, users] = &both;
    let mut out = format!(
        "-- Hammerwright site `{name}`: its database and a second one for its\n\
         -- accounts, each with an owner role for migrations and a request role\n\
         -- for everything else. Run as a PostgreSQL superuser:\n\
         --   psql -v ON_ERROR_STOP=1 -f this.sql\n\
         -- then set the passwords (\\password {so}, \\password {sa},\n\
         -- \\password {uo}, \\password {ua}), put\n\
         --   ENGINE_DATABASE_URL=postgres://{sa}:...@host/{sd}\n\
         --   ENGINE_DATABASE_OWNER_URL=postgres://{so}:...@host/{sd}\n\
         --   ENGINE_DATABASE_USERS_URL=postgres://{ua}:...@host/{ud}\n\
         --   ENGINE_DATABASE_USERS_OWNER_URL=postgres://{uo}:...@host/{ud}\n\
         -- in the site's environment and run `engine migrate`. Without the two\n\
         -- USERS lines the site keeps everything in {sd}, and {ud} stays empty.\n",
        so = site.owner,
        sa = site.app,
        sd = site.database,
        uo = users.owner,
        ua = users.app,
        ud = users.database,
    );
    push_statements(&mut out, &both);
    Ok(out)
}

/// The users database's half of [`setup`] as a `psql` script, for a site
/// that has its own database already (`engine db split`).
pub fn users_setup_script(name: &str) -> Result<String> {
    let [_, users] = setup(name)?;
    let mut out = format!(
        "-- The users database of Hammerwright site `{name}`, which has its own\n\
         -- database already. Run as a PostgreSQL superuser, on the same server:\n\
         --   psql -v ON_ERROR_STOP=1 -f this.sql\n\
         -- then set the passwords (\\password {o}, \\password {a})\n\
         -- and move the accounts with `engine db split`, given\n\
         --   ENGINE_DATABASE_USERS_URL=postgres://{a}:...@host/{d}\n\
         --   ENGINE_DATABASE_USERS_OWNER_URL=postgres://{o}:...@host/{d}\n",
        o = users.owner,
        a = users.app,
        d = users.database,
    );
    push_statements(&mut out, &[users]);
    Ok(out)
}

/// Every role and database first: `\connect` stays for what follows.
fn push_statements(out: &mut String, all: &[Setup]) {
    for st in all.iter().flat_map(|s| &s.cluster) {
        out.push_str(st);
        out.push_str(";\n");
    }
    for s in all {
        out.push_str(&format!("\\connect {}\n", s.database));
        for st in &s.in_database {
            out.push_str(st);
            out.push_str(";\n");
        }
    }
}

/// The statements the owner runs so `app` may use every table and
/// sequence, now and later (default privileges of the owner).
pub fn grant_statements(app: &str) -> Result<Vec<String>> {
    let a = ident(app)?;
    let rows = "SELECT, INSERT, UPDATE, DELETE";
    let seqs = "USAGE, SELECT, UPDATE";
    Ok(vec![
        format!("GRANT USAGE ON SCHEMA public TO {a}"),
        format!("GRANT {rows} ON ALL TABLES IN SCHEMA public TO {a}"),
        format!("GRANT {seqs} ON ALL SEQUENCES IN SCHEMA public TO {a}"),
        format!("ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT {rows} ON TABLES TO {a}"),
        format!("ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT {seqs} ON SEQUENCES TO {a}"),
    ])
}

/// Run [`grant_statements`] on `owner` (a pool connected as the owner).
pub async fn grant(owner: &Db, app: &str) -> Result<()> {
    let mut tx = owner.begin().await?;
    for st in grant_statements(app)? {
        raw(&mut tx, &st).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// What the login of a pool may do, for `engine doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rights {
    pub role: String,
    pub superuser: bool,
    pub create_role: bool,
    pub create_db: bool,
    pub bypass_rls: bool,
    /// May create objects in `public` (or owns it).
    pub create_in_schema: bool,
    /// Tables of `public` it owns (it may drop or alter them).
    pub owned_tables: i64,
    /// Any login may connect to this database.
    pub public_connect: bool,
}

impl Rights {
    /// Rows only: what a request role must be.
    pub fn least_privilege(&self) -> bool {
        !(self.superuser
            || self.create_role
            || self.create_db
            || self.bypass_rls
            || self.create_in_schema
            || self.owned_tables > 0)
    }

    /// One line per problem, empty when there is none.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.superuser {
            out.push(format!(
                "{} is a superuser: an SQL injection could run shell commands \
                 (COPY ... TO PROGRAM)",
                self.role
            ));
        }
        for (on, what) in [
            (self.create_role, "create roles"),
            (self.create_db, "create databases"),
            (self.bypass_rls, "bypass row-level security"),
        ] {
            if on {
                out.push(format!("{} may {what}", self.role));
            }
        }
        if self.owned_tables > 0 || self.create_in_schema {
            out.push(format!(
                "{} owns {} table(s) or may create in the schema: requests could change it \
                 (CREATE, DROP, ALTER); give migrations their own owner login \
                 (`engine migrate roles`)",
                self.role, self.owned_tables
            ));
        }
        if self.public_connect {
            out.push(
                "any login may connect to this database: REVOKE ALL ON DATABASE ... FROM PUBLIC"
                    .into(),
            );
        }
        out
    }
}

/// The rights of the pool's login in its database.
pub async fn inspect(db: &Db) -> Result<Rights> {
    let row = query(
        "SELECT r.rolname::text AS role, r.rolsuper AS superuser, \
                r.rolcreaterole AS create_role, r.rolcreatedb AS create_db, \
                r.rolbypassrls AS bypass_rls, \
                has_schema_privilege('public', 'CREATE') AS create_in_schema, \
                (SELECT count(*) FROM pg_tables t \
                  WHERE t.schemaname = 'public' AND t.tableowner = current_user) AS owned_tables, \
                has_database_privilege('public', current_database(), 'CONNECT') AS public_connect \
           FROM pg_roles r WHERE r.rolname = current_user",
    )
    .rows(db)
    .await?
    .into_iter()
    .next()
    .ok_or_else(|| anyhow::anyhow!("the current role is not in pg_roles"))?;
    Ok(Rights {
        role: row.get("role")?,
        superuser: row.get("superuser")?,
        create_role: row.get("create_role")?,
        create_db: row.get("create_db")?,
        bypass_rls: row.get("bypass_rls")?,
        create_in_schema: row.get("create_in_schema")?,
        owned_tables: row.get("owned_tables")?,
        public_connect: row.get("public_connect")?,
    })
}

/// The user name of a `postgres://user[:password]@host/...` URL.
pub fn url_user(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?']).next()?;
    let (userinfo, _) = authority.rsplit_once('@')?;
    let user = userinfo.split(':').next()?;
    (!user.is_empty()).then(|| user.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked_and_quoted() {
        assert!(valid_name("blog_app"));
        assert!(!valid_name("Blog"));
        assert!(!valid_name("a\"; DROP"));
        assert!(!valid_name(""));
        assert!(setup("x;").is_err());
        // `<name>_users_owner` must fit in 63 characters too.
        assert!(setup(&"x".repeat(52)).is_err() && setup(&"x".repeat(51)).is_ok());
        let s = setup_script("blog").unwrap();
        assert!(s.contains("CREATE DATABASE \"blog\" OWNER \"blog_owner\";"));
        assert!(s.contains("REVOKE ALL ON DATABASE \"blog\" FROM PUBLIC;"));
        assert!(s.contains("\\connect blog\n"));
        assert!(s.contains("CREATE DATABASE \"blog_users\" OWNER \"blog_users_owner\";"));
        assert!(s.contains("REVOKE ALL ON DATABASE \"blog_users\" FROM PUBLIC;"));
        assert!(s.contains(
            "GRANT CONNECT, TEMPORARY ON DATABASE \"blog_users\" TO \"blog_users_app\";"
        ));
        assert!(s.contains("\\connect blog_users\n"));
    }

    #[test]
    fn the_user_of_a_url() {
        assert_eq!(url_user("postgres://a:b@h/d").as_deref(), Some("a"));
        assert_eq!(url_user("postgres://a@h:5432/d?x=1").as_deref(), Some("a"));
        assert_eq!(url_user("postgres://h/d"), None);
    }
}
