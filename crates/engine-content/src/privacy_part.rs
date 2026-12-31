//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::by_actor;
use engine_db::privacy::{Erase, Part, Personal};

pub const PART: Part = Part {
    personal: &[
        Personal {
            table: "engine_revisions",
            what: "Versions of content written",
            find: by_actor!("author"),
            export: "t.content_type, t.item_id, t.version, t.op, t.created_at",
            erase: Erase::Unlink("author = 'erased account'"),
            at: "created_at",
            held: "engine_legal_held('item', t.content_type, t.item_id)",
            why: "The content is the site's: it stays, without the name.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_staged_drafts",
            what: "Drafts beside a published page",
            find: by_actor!("author"),
            export: "t.item_type, t.item_id, t.created_at, t.updated_at",
            erase: Erase::Unlink("author = 'erased account'"),
            at: "created_at",
            held: "engine_legal_held('item', t.item_type, t.item_id)",
            why: "The content is the site's: it stays, without the name.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_held_drafts",
            what: "Drafts kept by a legal hold",
            find: by_actor!("author"),
            export: "t.item_type, t.item_id, t.created_at, t.updated_at",
            erase: Erase::Unlink("author = 'erased account'"),
            at: "created_at",
            held: "engine_legal_held('item', t.item_type, t.item_id)",
            why: "The content is the site's: it stays, without the name.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_archived_items",
            what: "Items archived",
            find: by_actor!("archived_by"),
            export: "t.item_type, t.item_id, t.archived_at",
            erase: Erase::Unlink("archived_by = 'erased account'"),
            at: "archived_at",
            held: "engine_legal_held('item', t.item_type, t.item_id)",
            why: "The content is the site's: it stays, without the name.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_content_retention",
            what: "Retention rules this person set",
            find: by_actor!("set_by"),
            export: "",
            erase: Erase::Unlink("set_by = 'erased account'"),
            at: "set_at",
            why: "Not in the export: a setting of the site.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_share_offers",
            what: "Content this person offered to other sites",
            find: by_actor!("added_by"),
            export: "",
            erase: Erase::Unlink("added_by = 'erased account'"),
            at: "added_at",
            why: "Not in the export: a setting of the site.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_share_libraries",
            what: "Libraries this person subscribed to",
            find: by_actor!("subscribed_by"),
            export: "",
            erase: Erase::Unlink("subscribed_by = 'erased account'"),
            at: "subscribed_at",
            why: "Not in the export: a setting of the site.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_translation_imports",
            what: "Translation files being imported",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::Delete,
            why: "Not in the export: site content, kept for minutes.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_bundle_imports",
            what: "Bundles being imported",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::Delete,
            why: "Not in the export: site content, kept for minutes.",
            ..Personal::SITE
        },
    ],
    none: &[
        ("engine_terms", "vocabularies"),
        ("engine_item_terms", "which item has which term"),
        ("engine_redirects", "redirects"),
        ("engine_changes", "which items changed"),
        ("engine_publish_holds", "embargoes"),
        ("engine_share_site", "this site's sharing key"),
        ("engine_share_items", "shared content"),
    ],
};
