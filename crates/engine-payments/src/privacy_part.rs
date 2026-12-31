//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::in_json;
use engine_db::privacy::{Erase, Part, Personal};

pub const PART: Part = Part {
    personal: &[
        Personal {
            table: "engine_cart_lines",
            what: "Shopping cart",
            find: "t.user_id = $1",
            export: "t.product, t.quantity, t.added_at",
            erase: Erase::WithAccount,
            ..Personal::SITE
        },
        Personal {
            table: "engine_orders",
            what: "Orders",
            find: "t.user_id = $1",
            export: "t.public_id, t.status, t.currency, t.total, t.provider, t.note, t.created_at, t.paid_at",
            erase: Erase::UnlinkWithAccount,
            why: "Kept: payment records are needed for accounting, tax and refunds. They no longer name the account.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_order_lines",
            what: "Lines of the orders",
            find: "t.order_id IN (SELECT o.id FROM engine_orders o WHERE o.user_id = $1)",
            export: "(SELECT o.public_id FROM engine_orders o WHERE o.id = t.order_id) AS order_id, t.position, t.name, t.unit_amount, t.quantity, t.amount",
            erase: Erase::Keep,
            why: "Kept with their orders.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_donations",
            what: "Donations",
            find: "t.user_id = $1",
            export: "t.public_id, t.status, t.currency, t.amount, t.provider, t.giver_name, t.giver_email, t.employer, t.occupation, t.note, t.created_at, t.paid_at",
            erase: Erase::UnlinkWithAccount,
            why: "Kept: payment records are needed for accounting, tax and refunds. They no longer name the account.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_donations",
            what: "Donations given with the address",
            find: "lower(t.giver_email) = ANY($2) AND t.user_id IS DISTINCT FROM $1",
            export: "t.public_id, t.status, t.currency, t.amount, t.provider, t.giver_name, t.giver_email, t.employer, t.occupation, t.note, t.created_at, t.paid_at",
            erase: Erase::Keep,
            at: "created_at",
            why: "Kept: donation records, with the giver's details, are needed for accounting and disclosure rules.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_subscriptions",
            what: "Subscriptions",
            find: "t.user_id = $1",
            export: "t.public_id, t.plan, t.label, t.status, t.currency, t.amount, t.interval, t.provider, t.current_period_end, t.created_at",
            erase: Erase::UnlinkWithAccount,
            why: "Kept: payment records are needed for accounting, tax and refunds. They no longer name the account.",
            stop: Some((
                "t.user_id = $1 AND t.status IN ('active', 'past_due', 'paused')",
                "A subscription is still running: cancel it first, or the provider goes on charging.",
            )),
            ..Personal::SITE
        },
        Personal {
            table: "engine_payment_events",
            what: "Messages from the payment provider",
            find: concat!(
                "t.order_id IN (SELECT o.id FROM engine_orders o WHERE o.user_id = $1) OR t.donation_id IN (SELECT d.id FROM engine_donations d WHERE d.user_id = $1) OR t.subscription_id IN (SELECT s.id FROM engine_subscriptions s WHERE s.user_id = $1) OR ",
                in_json!("payload")
            ),
            export: "",
            erase: Erase::Keep,
            at: "received_at",
            why: "Kept: they prove what was paid. Not in the export: they are in the provider's own format; ask the provider.",
            ..Personal::SITE
        },
    ],
    none: &[],
};
