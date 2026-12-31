//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::privacy::{Erase, Part, Personal};

pub const PART: Part = Part {
    personal: &[
        Personal {
            table: "engine_workflow",
            what: "Reviews this person asked for or has",
            find: "t.submitted_by = $1 OR t.assignee = $1",
            export: "t.item_type, t.item_id, t.state, t.note, t.submitted_at",
            erase: Erase::UnlinkWithAccount,
            why: "The review goes on without the name.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_workflow_log",
            what: "Review steps taken",
            find: "t.user_id = $1",
            export: "t.item_type, t.item_id, t.action, t.note, t.at",
            erase: Erase::UnlinkWithAccount,
            why: "The item's history stays, without the name.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_workflow_step",
            what: "Review steps assigned to this person",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::UnlinkWithAccount,
            why: "Not in the export: a setting of the site.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_workflow_approval",
            what: "Approvals given",
            find: "t.user_id = $1",
            export: "t.item_type, t.item_id, t.step, t.at",
            erase: Erase::WithAccount,
            ..Personal::SITE
        },
        Personal {
            table: "engine_workflow_comment",
            what: "Review comments",
            find: "t.user_id = $1",
            export: "t.item_type, t.item_id, t.body, t.at",
            erase: Erase::UnlinkWithAccount,
            why: "The conversation stays readable for the others, without the name.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_releases",
            what: "Releases made or scheduled",
            find: "t.created_by = $1 OR t.scheduled_by = $1",
            export: "t.name, t.state, t.created_at",
            erase: Erase::UnlinkWithAccount,
            why: "The content is the site's: it stays, without the name.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_release_items",
            what: "Items added to a release",
            find: "t.added_by = $1",
            export: "t.item_type, t.item_id, t.added_at",
            erase: Erase::UnlinkWithAccount,
            why: "The content is the site's: it stays, without the name.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_item_unpublish",
            what: "Planned unpublishing set",
            find: "t.set_by = $1",
            export: "t.item_type, t.item_id, t.unpublish_at",
            erase: Erase::UnlinkWithAccount,
            why: "The content is the site's: it stays, without the name.",
            ..Personal::SITE
        },
    ],
    none: &[("engine_workflow_def", "the review workflows")],
};
