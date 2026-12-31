//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::privacy::{Erase, Part, Personal};
use engine_db::{by_actor, in_json};

pub const PART: Part = Part {
    personal: &[
        Personal {
            table: "engine_jobs",
            what: "Background jobs and queued mail",
            find: in_json!("payload"),
            export: "t.kind, t.status, t.created_at, t.finished_at",
            erase: Erase::Delete,
            at: "created_at",
            why: "The export leaves out what a job was given: a message can hold a sign-in link.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_job_once",
            what: "Who started a maintenance job",
            find: by_actor!("queued_by"),
            export: "",
            erase: Erase::Unlink("queued_by = 'erased account'"),
            at: "queued_at",
            why: "Not in the export: a record of the site's upkeep.",
            ..Personal::SITE
        },
    ],
    none: &[("engine_job_schedules", "the recurring jobs")],
};
