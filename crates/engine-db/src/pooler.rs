//! Does the PgBouncer in front of the database meet what transaction
//! mode needs (DECISIONS.md, "PgBouncer transaction mode needs 1.21+")?
//!
//! The engine keeps its prepared statements behind a pooler in transaction
//! mode. They are protocol-level statements, which PgBouncer tracks per
//! server connection from version 1.21 on, when `max_prepared_statements`
//! is above 0. An older PgBouncer, or the setting at 0, hands a statement
//! prepared on one server connection to a transaction on another, and the
//! query fails with "prepared statement does not exist".
//!
//! A normal connection through PgBouncer can't tell: `SHOW` goes to the
//! server. So this asks PgBouncer's admin console (database `pgbouncer` on
//! the same host and port as `url`, as `url`'s user, which must be in
//! `stats_users` or `admin_users`). When the console can't be reached the
//! answer is "can't tell", a warning and never a failure.

use std::time::Duration;

use sqlx::{Connection, Row};

use crate::config::{DbConfig, Pooler};

/// The first PgBouncer that tracks protocol-level prepared statements.
pub const MIN_VERSION: (u32, u32) = (1, 21);

/// What the admin console said, or why it couldn't be asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Version and setting are as transaction mode needs.
    Met {
        version: String,
        max_prepared_statements: u64,
    },
    /// The console answered and something is short (each reason a sentence).
    Unmet {
        version: String,
        reasons: Vec<String>,
    },
    /// The console couldn't be asked, or its answer couldn't be read.
    Unknown(String),
}

/// The requirement, in the words the docs use.
pub const REQUIREMENT: &str = "pooler = \"transaction\" keeps prepared statements, which needs \
     PgBouncer 1.21 or later with max_prepared_statements above 0 (e.g. 200)";

/// `1.22.1` from `PgBouncer 1.22.1` (or `PgBouncer 1.21.0 (some build)`,
/// or a bare `1.21`).
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let word = s
        .split_whitespace()
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()))?;
    let mut parts = word.split('.').map(|p| {
        let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u32>().ok()
    });
    let major = parts.next()??;
    let minor = parts.next()??;
    let patch = parts.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

/// Judge `SHOW VERSION`'s text and `SHOW CONFIG`'s `(key, value)` rows.
pub fn judge(version: &str, config: &[(String, String)]) -> Verdict {
    let version = version.trim().to_string();
    let Some((major, minor, _)) = parse_version(&version) else {
        return Verdict::Unknown(format!(
            "couldn't read PgBouncer's version from {version:?}"
        ));
    };
    let mut reasons = Vec::new();
    if (major, minor) < MIN_VERSION {
        reasons.push(format!(
            "{version} is older than 1.21, which is the first to track prepared statements"
        ));
    }
    let setting = config
        .iter()
        .find(|(k, _)| k == "max_prepared_statements")
        .map(|(_, v)| v.trim().parse::<u64>());
    let max = match setting {
        Some(Ok(n)) => n,
        Some(Err(_)) => {
            return Verdict::Unknown("couldn't read max_prepared_statements".to_string());
        }
        // Older than 1.21 has no such setting; already said.
        None if !reasons.is_empty() => 0,
        None => {
            return Verdict::Unknown("SHOW CONFIG has no max_prepared_statements".to_string());
        }
    };
    if max == 0 && reasons.is_empty() {
        reasons.push("max_prepared_statements is 0".to_string());
    }
    if reasons.is_empty() {
        Verdict::Met {
            version,
            max_prepared_statements: max,
        }
    } else {
        Verdict::Unmet { version, reasons }
    }
}

impl Verdict {
    /// One line for `engine doctor`, without the leading indent.
    pub fn doctor_line(&self) -> String {
        match self {
            Verdict::Met {
                version,
                max_prepared_statements,
            } => format!(
                "pooler: {version}, max_prepared_statements = {max_prepared_statements} \
                 (transaction mode needs 1.21+ and above 0)"
            ),
            Verdict::Unmet { reasons, .. } => format!(
                "pooler: NOT MET: {}; {REQUIREMENT}, or queries fail with \"prepared \
                 statement does not exist\"",
                reasons.join("; ")
            ),
            Verdict::Unknown(why) => format!(
                "warning: can't tell whether PgBouncer meets transaction mode's needs ({why}); \
                 {REQUIREMENT}. To let doctor check, add the url's user to PgBouncer's \
                 stats_users"
            ),
        }
    }
}

/// Ask PgBouncer's admin console behind `cfg.url`. Only meaningful with
/// `pooler = "transaction"`; with several hosts in `url`, every one is
/// asked and the first that isn't met (or can't be asked) is answered.
pub async fn check(cfg: &DbConfig) -> Verdict {
    if cfg.pooler != Pooler::Transaction {
        return Verdict::Unknown("pooler isn't \"transaction\"".to_string());
    }
    let hosts = match DbConfig::candidates_of(&cfg.url) {
        Ok((hosts, _)) => hosts,
        Err(e) => return Verdict::Unknown(format!("{e:#}")),
    };
    let mut met = None;
    for opts in hosts {
        let host = format!("{}:{}", opts.get_host(), opts.get_port());
        // The console speaks the simple protocol only, and takes no
        // startup parameter it doesn't know (sqlx sends
        // extra_float_digits by default).
        let opts = opts
            .database("pgbouncer")
            .statement_cache_capacity(0)
            .extra_float_digits(None);
        let v = match tokio::time::timeout(Duration::from_secs(3), ask(&opts)).await {
            Err(_) => Verdict::Unknown(format!("its admin console at {host} doesn't answer")),
            Ok(Err(e)) => Verdict::Unknown(format!("its admin console at {host}: {e}")),
            Ok(Ok((version, config))) => judge(&version, &config),
        };
        match v {
            Verdict::Met { .. } => met = met.or(Some(v)),
            other => return other,
        }
    }
    met.unwrap_or_else(|| Verdict::Unknown("url names no host".to_string()))
}

async fn ask(
    opts: &sqlx::postgres::PgConnectOptions,
) -> Result<(String, Vec<(String, String)>), sqlx::Error> {
    let mut c = sqlx::PgConnection::connect_with(opts).await?;
    let version = sqlx::raw_sql("SHOW VERSION")
        .fetch_all(&mut c)
        .await?
        .first()
        .map(|r| r.try_get::<String, _>(0))
        .transpose()?
        .unwrap_or_default();
    let config = sqlx::raw_sql("SHOW CONFIG")
        .fetch_all(&mut c)
        .await?
        .iter()
        .filter_map(|r| {
            Some((
                r.try_get::<String, _>(0).ok()?,
                r.try_get::<String, _>(1).ok()?,
            ))
        })
        .collect();
    let _ = c.close().await;
    Ok((version, config))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(rows: &[(&str, &str)]) -> Vec<(String, String)> {
        rows.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn versions_parse() {
        assert_eq!(parse_version("PgBouncer 1.22.1"), Some((1, 22, 1)));
        assert_eq!(
            parse_version("PgBouncer 1.21.0 (debian build)"),
            Some((1, 21, 0))
        );
        assert_eq!(parse_version("1.21"), Some((1, 21, 0)));
        assert_eq!(parse_version("PgBouncer 1.18.0-rc1"), Some((1, 18, 0)));
        assert_eq!(parse_version("PgBouncer"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn new_enough_with_the_setting_is_met() {
        let v = judge(
            "PgBouncer 1.23.1",
            &cfg(&[("max_prepared_statements", "200")]),
        );
        assert_eq!(
            v,
            Verdict::Met {
                version: "PgBouncer 1.23.1".into(),
                max_prepared_statements: 200
            }
        );
        assert!(v.doctor_line().starts_with("pooler: PgBouncer 1.23.1"));
    }

    #[test]
    fn the_setting_at_zero_is_named() {
        let v = judge(
            "PgBouncer 1.21.0",
            &cfg(&[("max_prepared_statements", "0")]),
        );
        let Verdict::Unmet { reasons, .. } = &v else {
            panic!("{v:?}")
        };
        assert_eq!(reasons, &["max_prepared_statements is 0"]);
        let line = v.doctor_line();
        assert!(line.starts_with("pooler: NOT MET"), "{line}");
        assert!(line.contains("PgBouncer 1.21 or later"), "{line}");
        assert!(line.contains("max_prepared_statements above 0"), "{line}");
    }

    #[test]
    fn too_old_is_named_without_the_setting() {
        let v = judge("PgBouncer 1.18.0", &cfg(&[("pool_mode", "transaction")]));
        let Verdict::Unmet { reasons, .. } = &v else {
            panic!("{v:?}")
        };
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("older than 1.21"), "{reasons:?}");
        // 1.9 is older than 1.21 (numbers, not text).
        assert!(matches!(
            judge("PgBouncer 1.9.0", &[]),
            Verdict::Unmet { .. }
        ));
        assert!(matches!(
            judge(
                "PgBouncer 2.0.0",
                &cfg(&[("max_prepared_statements", "100")])
            ),
            Verdict::Met { .. }
        ));
    }

    #[test]
    fn what_cant_be_read_is_a_warning() {
        for v in [
            judge("something else", &[]),
            judge("PgBouncer 1.22.0", &[]),
            judge(
                "PgBouncer 1.22.0",
                &cfg(&[("max_prepared_statements", "lots")]),
            ),
        ] {
            assert!(matches!(v, Verdict::Unknown(_)), "{v:?}");
            let line = v.doctor_line();
            assert!(line.starts_with("warning: can't tell"), "{line}");
            assert!(line.contains("PgBouncer 1.21 or later"), "{line}");
        }
    }

    #[tokio::test]
    async fn a_session_pooler_isnt_asked() {
        let c = DbConfig::new("postgres://u@127.0.0.1:1/site");
        assert!(matches!(check(&c).await, Verdict::Unknown(_)));
    }
}
