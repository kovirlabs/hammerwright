//! Row-level security keys: what a transaction may see of rows owned by an
//! organisation (DECISIONS.md, "Row-level security by organisation").
//!
//! Tables with organisation-owned rows enable PostgreSQL row-level security
//! with policies on `engine_org_id()` (and, for the engine's membership and
//! invitation tables, `engine_user_id()` and `engine_link_token()`), which
//! read the settings below. The engine sets them per transaction only
//! ([`crate::Db::begin_scoped`]): `SET LOCAL`, sent with the `BEGIN` in one
//! round trip, so a pooled connection never carries one request's
//! organisation into the next. A transaction with no setting, or another
//! organisation's, sees none of an organisation's rows.
//!
//! The policies bind the request role (`NOBYPASSRLS`, not the tables'
//! owner); the owner, which runs the migrations, is not filtered.

/// The setting `engine_org_id()` reads.
pub const ORG: &str = "hammerwright.org_id";
/// The setting `engine_user_id()` reads.
pub const USER: &str = "hammerwright.user_id";
/// The setting `engine_link_token()` reads (hex).
pub const TOKEN: &str = "hammerwright.link_token";

/// The keys a transaction is opened with. Values are numbers or a fixed
/// size hash, written into the `SET LOCAL` as digits and hex only, so the
/// statement can't carry anything else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// The organisation whose rows the transaction reads and writes.
    pub org: Option<i64>,
    /// The signed-in account: its own memberships in any organisation.
    pub user: Option<i64>,
    /// The SHA-256 of a bearer link (an invitation) the request holds.
    pub token: Option<[u8; 32]>,
}

impl Scope {
    pub fn org(id: i64) -> Scope {
        Scope {
            org: Some(id),
            ..Scope::default()
        }
    }

    pub fn user(id: i64) -> Scope {
        Scope {
            user: Some(id),
            ..Scope::default()
        }
    }

    pub fn token(hash: [u8; 32]) -> Scope {
        Scope {
            token: Some(hash),
            ..Scope::default()
        }
    }

    /// `BEGIN` and a `SET LOCAL` per key.
    pub(crate) fn begin_sql(&self) -> String {
        use std::fmt::Write;
        let mut s = String::from("BEGIN");
        if let Some(id) = self.org {
            let _ = write!(s, "; SET LOCAL {ORG} = '{id}'");
        }
        if let Some(id) = self.user {
            let _ = write!(s, "; SET LOCAL {USER} = '{id}'");
        }
        if let Some(h) = self.token {
            let _ = write!(s, "; SET LOCAL {TOKEN} = '");
            for b in h {
                let _ = write!(s, "{b:02x}");
            }
            s.push('\'');
        }
        s
    }
}

pub mod sql {
    crate::statements! {
        /// Change the organisation inside a transaction (after an insert
        /// returned its id, or a claimed link named it).
        SET_ORG = "SELECT set_config('hammerwright.org_id', $1, true)";
        /// Change the account key inside a transaction (a job that learnt
        /// whose row an event is about).
        SET_USER = "SELECT set_config('hammerwright.user_id', $1, true)";
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_carries_only_digits_and_hex() {
        assert_eq!(Scope::default().begin_sql(), "BEGIN");
        assert_eq!(
            Scope::org(-7).begin_sql(),
            "BEGIN; SET LOCAL hammerwright.org_id = '-7'"
        );
        let s = Scope {
            org: Some(1),
            user: Some(2),
            token: Some([0xab; 32]),
        }
        .begin_sql();
        assert!(s.starts_with(
            "BEGIN; SET LOCAL hammerwright.org_id = '1'; SET LOCAL hammerwright.user_id = '2'; \
             SET LOCAL hammerwright.link_token = 'abab"
        ));
        assert!(s.ends_with("ab'"));
    }
}
