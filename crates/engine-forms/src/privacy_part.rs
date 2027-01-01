//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::by_actor;
use engine_db::privacy::{Erase, Part, Personal};

pub const PART: Part = Part {
    personal: &[
        // Before the submissions, which find some of them.
        Personal {
            table: "engine_consents",
            what: "Consent records",
            find: "t.user_id = $1 OR t.subject = ANY($2) OR EXISTS (SELECT 1 FROM engine_form_submissions s
                WHERE s.id = t.submission_id AND (s.user_id = $1 OR EXISTS (SELECT 1
                    FROM jsonb_each_text(s.data) f WHERE lower(btrim(f.value)) = ANY($2))))",
            export: "t.id, t.subject, t.purpose, t.state, t.wording, t.lang, t.form, t.submission_id, t.at, t.recorded_at, t.recorded_by = 'self' AS withdrawn_by_yourself",
            erase: Erase::Delete,
            at: "at",
            held: "engine_legal_held('submission', t.form, t.submission_id)",
            addresses: "t.subject",
            audit_count: "consents",
            ..Personal::SITE
        },
        Personal {
            table: "engine_consents",
            what: "Withdrawals this person recorded for others",
            find: by_actor!("recorded_by"),
            export: "",
            erase: Erase::Unlink("recorded_by = 'erased account'"),
            at: "at",
            why: "Not in the export: they are others' consents.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_form_submissions",
            what: "Form submissions",
            find: "t.user_id = $1 OR EXISTS (SELECT 1 FROM jsonb_each_text(t.data) f WHERE lower(btrim(f.value)) = ANY($2))",
            export: "t.id, t.form, t.data, t.ip, t.user_agent, t.created_at",
            erase: Erase::Delete,
            at: "created_at",
            held: "engine_legal_held('submission', t.form, t.id)",
            addresses: "lower(btrim((jsonb_each_text(t.data)).value))",
            ..Personal::SITE
        },
        Personal {
            table: "engine_form_submissions",
            what: "Submissions this person moderated",
            find: "t.decided_by = $1",
            export: "",
            erase: Erase::Unlink("decided_by = NULL"),
            why: "Not in the export: they are others' submissions.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_form_retention",
            what: "Retention rules this person set",
            find: by_actor!("set_by"),
            export: "",
            erase: Erase::Unlink("set_by = 'erased account'"),
            at: "set_at",
            why: "Not in the export: a setting of the site.",
            ..Personal::SITE
        },
    ],
    none: &[
        ("engine_forms", "the forms' definitions"),
        (
            "engine_form_events",
            "counters for the forms' limits, kept for a day at most",
        ),
        ("engine_form_replays", "keys of posts already stored"),
        (
            "engine_form_files",
            "which file belongs to which submission: the files go with it",
        ),
        ("engine_keys", "the site's own random keys"),
    ],
};
