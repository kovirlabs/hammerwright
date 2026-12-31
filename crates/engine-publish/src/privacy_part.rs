//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::privacy::Part;

pub const PART: Part = Part {
    personal: &[],
    none: &[
        ("engine_pages", "published pages"),
        ("engine_page_tags", "what each page was made from"),
        ("engine_publish_state", "the last publish"),
    ],
};
