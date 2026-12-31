//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::privacy::{Erase, Part, Personal};

pub const PART: Part = Part {
    personal: &[
        Personal {
            table: "engine_mail_inbound",
            what: "Mail received from the address",
            find: "lower(t.envelope_from) = ANY($2) OR lower(btrim(t.from_header)) = ANY($2) OR lower(substring(t.from_header from '<([^<>]*)>')) = ANY($2)",
            export: "t.received_at, t.recipient, t.from_header, t.subject, t.size, encode(t.raw, 'base64') AS message_base64",
            erase: Erase::Delete,
            at: "received_at",
            addresses: "t.envelope_from",
            ..Personal::SITE
        },
        Personal {
            table: "engine_mail_suppressions",
            what: "Mail stopped after a bounce",
            find: "t.address = ANY($2) AND t.reason = 'bounce'",
            export: "t.address, t.reason, t.created_at, t.updated_at",
            erase: Erase::Delete,
            at: "created_at",
            addresses: "t.address",
            ..Personal::SITE
        },
        Personal {
            table: "engine_mail_suppressions",
            what: "Mail stopped by a complaint or by hand",
            find: "t.address = ANY($2) AND t.reason <> 'bounce'",
            export: "t.address, t.reason, t.created_at, t.updated_at",
            erase: Erase::Keep,
            at: "created_at",
            why: "Kept: without it the address would be written to again against the person's wish.",
            ..Personal::SITE
        },
    ],
    none: &[],
};
