//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::privacy::{Erase, Part, Personal};
use engine_db::{by_actor, in_json};

pub const PART: Part = Part {
    personal: &[
        Personal {
            table: "engine_audit",
            what: "Audit log: what this person did",
            find: by_actor!("actor"),
            export: "t.at, t.action, t.object_type, t.object_id",
            erase: Erase::Keep,
            at: "at",
            why: "Kept: the audit log can't be changed. Its rows go when the log's retention removes them.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_audit",
            what: "Audit log: rows about this person",
            find: concat!(
                "(t.object_type = 'user' AND t.object_id = $1::text) OR ",
                in_json!("changes")
            ),
            export: "",
            erase: Erase::Keep,
            at: "at",
            why: "Kept: the audit log can't be changed. Its rows go when the log's retention removes them. Not in the export: they name who made the change.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_legal_holds",
            what: "Legal holds this person set or lifted",
            find: concat!(by_actor!("set_by"), " OR ", by_actor!("lifted_by")),
            export: "",
            erase: Erase::Keep,
            at: "set_at",
            why: "Kept: who held what, and why, stays on record. Not in the export: it can name others.",
            ..Personal::SITE
        },
    ],
    none: &[
        ("engine_flags", "feature switches"),
        ("engine_credentials", "sealed credentials of the site"),
        ("engine_audit_export", "how far the audit log was sent on"),
    ],
};
