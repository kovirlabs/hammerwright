//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::in_json;
use engine_db::privacy::{Erase, Part, Personal};

pub const PART: Part = Part {
    personal: &[Personal {
        table: "engine_webhook_deliveries",
        what: "Webhook deliveries naming the address",
        find: in_json!("body"),
        export: "t.event, t.status, t.created_at, t.delivered_at",
        erase: Erase::Delete,
        at: "created_at",
        why: "What was sent on to another service has to be erased there.",
        ..Personal::SITE
    }],
    none: &[],
};
