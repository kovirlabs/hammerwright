//! A site's secrets from systemd credentials, the environment as a fallback.
//!
//! On a many-site host the units pass the database URL and the site key as
//! systemd credentials (`LoadCredential=`): files in
//! `$CREDENTIALS_DIRECTORY`, readable only by the unit's user, never in the
//! process environment, so `/proc/<pid>/environ` does not carry them
//! (DECISIONS.md, "Many sites on one host"). Anywhere else (development, a
//! container, the checks) the environment variable still works. A
//! credential wins over the variable; an empty one counts as unset.

use anyhow::{Context, Result};

/// Set by systemd for a unit with credentials.
pub const DIR_ENV: &str = "CREDENTIALS_DIRECTORY";

/// The request login's database URL (`ENGINE_DATABASE_URL`).
pub const DATABASE_URL: &str = "database-url";
/// The schema owner's database URL (`ENGINE_DATABASE_OWNER_URL`), migrate
/// unit only.
pub const DATABASE_OWNER_URL: &str = "database-owner-url";
/// The site key (`ENGINE_SECRET_KEY`).
pub const SECRET_KEY: &str = "secret-key";

/// The credential `name`, else the environment variable `env`; `None` when
/// neither is set (or both are blank). Trailing newlines are dropped. A
/// credential that exists but can't be read is an error, not a fallback.
pub fn read(name: &str, env: &str) -> Result<Option<String>> {
    from(std::env::var_os(DIR_ENV).as_deref(), name, env)
}

fn from(dir: Option<&std::ffi::OsStr>, name: &str, env: &str) -> Result<Option<String>> {
    if let Some(dir) = dir.filter(|d| !d.is_empty()) {
        let path = std::path::Path::new(dir).join(name);
        match std::fs::read_to_string(&path) {
            Ok(v) => {
                let v = v.trim_end_matches(['\r', '\n']);
                if !v.trim().is_empty() {
                    return Ok(Some(v.to_string()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("credential {name} ({})", path.display()));
            }
        }
    }
    Ok(std::env::var(env).ok().filter(|v| !v.trim().is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_credential_wins_and_the_environment_is_the_fallback() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("secret-key"), "from the credential\n").unwrap();
        std::fs::write(dir.path().join("blank"), "\n").unwrap();
        let d = Some(dir.path().as_os_str());
        // PATH is always set, so it stands in for the fallback variable.
        let path = std::env::var("PATH").unwrap();
        assert_eq!(
            from(d, "secret-key", "PATH").unwrap().as_deref(),
            Some("from the credential")
        );
        assert_eq!(from(d, "missing", "PATH").unwrap(), Some(path.clone()));
        assert_eq!(from(d, "blank", "PATH").unwrap(), Some(path.clone()));
        assert_eq!(from(None, "secret-key", "PATH").unwrap(), Some(path));
        assert_eq!(from(d, "missing", "HW_SURELY_UNSET_VAR").unwrap(), None);
        // A folder where the file should be: unreadable, so an error.
        std::fs::create_dir(dir.path().join("database-url")).unwrap();
        assert!(from(d, "database-url", "PATH").is_err());
    }
}
