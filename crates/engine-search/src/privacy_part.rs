//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::privacy::Part;

pub const PART: Part = Part {
    personal: &[],
    none: &[("engine_search", "the search index of published content")],
};
