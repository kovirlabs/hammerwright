//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::privacy::{Erase, Part, Personal};

const PART: Part = Part {
    personal: &[Personal {
        table: "engine_api_tokens",
        what: "API tokens",
        find: "t.user_id = $1",
        export: "t.name, t.prefix, t.scopes, t.created_at, t.expires_at, t.last_used_at, t.revoked_at",
        erase: Erase::WithAccount,
        ..Personal::USERS
    }],
    none: &[],
};

#[cfg(feature = "oauth")]
const OAUTH: Part = Part {
    personal: &[
        Personal {
            table: "engine_oauth_grants",
            what: "Apps given access",
            find: "t.user_id = $1",
            export: "(SELECT a.name FROM engine_oauth_apps a WHERE a.id = t.app_id) AS app, t.scopes, t.created_at, t.expires_at, t.last_used_at, t.revoked_at",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_oauth_tokens",
            what: "Apps' tokens",
            find: "t.grant_id IN (SELECT g.id FROM engine_oauth_grants g WHERE g.user_id = $1)",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_oauth_policy",
            what: "Who last changed the apps' policy",
            find: engine_db::by_actor!("changed_by"),
            export: "",
            erase: Erase::Unlink("changed_by = 'erased account'"),
            at: "changed_at",
            why: "Not in the export: a setting of the site.",
            ..Personal::USERS
        },
    ],
    none: &[("engine_oauth_apps", "the apps, not who uses them")],
};

/// The parts of the features in this build.
pub fn parts() -> Vec<Part> {
    vec![
        PART,
        #[cfg(feature = "oauth")]
        OAUTH,
    ]
}
