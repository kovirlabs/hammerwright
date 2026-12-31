//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::privacy::{Erase, Part, Personal};

pub const PART: Part = Part {
    personal: &[
        Personal {
            table: "engine_media",
            what: "Files uploaded",
            find: "t.uploaded_by = $1",
            export: "t.id, t.original_name, t.mime, t.bytes, t.title, t.alt, t.private, t.created_at",
            erase: Erase::Unlink("uploaded_by = NULL"),
            why: "The media library is the site's: the files stay, without the uploader. Files sent with a form go with the submission.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_media",
            what: "Files this person cleared",
            find: "t.cleared_by = $1",
            export: "",
            erase: Erase::Unlink("cleared_by = NULL"),
            why: "Not in the export: they are others' files.",
            ..Personal::SITE
        },
    ],
    none: &[
        ("engine_media_crops", "sizes of images"),
        ("engine_media_usage", "which item shows which file"),
        ("engine_media_usage_state", "when that was last counted"),
        ("engine_media_folders", "the library's folders"),
    ],
};
