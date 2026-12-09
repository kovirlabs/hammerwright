//! The `payments` feature's statements: PostgreSQL only (payments needs
//! `jobs`, which needs Postgres).

engine_db::statements! {
    CART_LINES = "SELECT product, quantity FROM engine_cart_lines
            WHERE user_id = $1 ORDER BY added_at, product";
    CART_ADD = "INSERT INTO engine_cart_lines (user_id, product, quantity) VALUES ($1, $2, $3)
            ON CONFLICT (user_id, product)
            DO UPDATE SET quantity = least(engine_cart_lines.quantity + EXCLUDED.quantity, 99)";
    CART_SET = "INSERT INTO engine_cart_lines (user_id, product, quantity) VALUES ($1, $2, $3)
            ON CONFLICT (user_id, product) DO UPDATE SET quantity = EXCLUDED.quantity";
    CART_REMOVE = "DELETE FROM engine_cart_lines WHERE user_id = $1 AND product = $2";
    CART_CLEAR = "DELETE FROM engine_cart_lines WHERE user_id = $1";
    CART_SIZE = "SELECT count(*) FROM engine_cart_lines WHERE user_id = $1";

    ORDER_INSERT = "INSERT INTO engine_orders
                (public_id, user_id, currency, total, provider, idempotency_key)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (user_id, idempotency_key) DO NOTHING RETURNING id";
    LINE_INSERT = "INSERT INTO engine_order_lines
                (order_id, position, product, name, unit_amount, quantity, amount)
            VALUES ($1, $2, $3, $4, $5, $6, $7)";
    ORDER_BY_KEY = "SELECT id, public_id, user_id, status, currency, total, provider,
                provider_session, provider_payment, checkout_url, note, version, created_at,
                updated_at, paid_at
            FROM engine_orders WHERE user_id = $1 AND idempotency_key = $2";
    ORDER_BY_ID = "SELECT id, public_id, user_id, status, currency, total, provider,
                provider_session, provider_payment, checkout_url, note, version, created_at,
                updated_at, paid_at
            FROM engine_orders WHERE id = $1";
    ORDER_BY_PUBLIC = "SELECT id, public_id, user_id, status, currency, total, provider,
                provider_session, provider_payment, checkout_url, note, version, created_at,
                updated_at, paid_at
            FROM engine_orders WHERE public_id = $1";
    ORDER_BY_SESSION = "SELECT id, public_id, user_id, status, currency, total, provider,
                provider_session, provider_payment, checkout_url, note, version, created_at,
                updated_at, paid_at
            FROM engine_orders WHERE provider = $1 AND provider_session = $2";
    ORDER_BY_PAYMENT = "SELECT id, public_id, user_id, status, currency, total, provider,
                provider_session, provider_payment, checkout_url, note, version, created_at,
                updated_at, paid_at
            FROM engine_orders WHERE provider = $1 AND provider_payment = $2
            ORDER BY id DESC LIMIT 1";
    ORDERS_OF_USER = "SELECT id, public_id, user_id, status, currency, total, provider,
                provider_session, provider_payment, checkout_url, note, version, created_at,
                updated_at, paid_at
            FROM engine_orders WHERE user_id = $1 ORDER BY id DESC LIMIT $2";
    ORDERS_PAGE = "SELECT id, public_id, user_id, status, currency, total, provider,
                provider_session, provider_payment, checkout_url, note, version, created_at,
                updated_at, paid_at
            FROM engine_orders WHERE (CAST($1 AS TEXT) IS NULL OR status = $1)
            ORDER BY id DESC LIMIT $2 OFFSET $3";
    ORDER_COUNTS = "SELECT status, count(*) FROM engine_orders GROUP BY status ORDER BY status";
    LINES_OF = "SELECT order_id, position, product, name, unit_amount, quantity, amount
            FROM engine_order_lines WHERE order_id = ANY($1) ORDER BY order_id, position";
    ORDER_SET_SESSION = "UPDATE engine_orders SET provider_session = $2, checkout_url = $3,
                version = version + 1, updated_at = now()
            WHERE id = $1 AND status = 'pending'";
    ORDER_TRANSITION = "UPDATE engine_orders SET status = $3, note = $4,
                provider_payment = coalesce($5, provider_payment),
                paid_at = CASE WHEN $3 = 'paid' THEN now() ELSE paid_at END,
                version = version + 1, updated_at = now()
            WHERE id = $1 AND version = $2";
    ORDER_NOTE = "UPDATE engine_orders SET note = $3, version = version + 1, updated_at = now()
            WHERE id = $1 AND version = $2";
    USER_EMAIL = "SELECT email FROM engine_users WHERE id = $1";

    EVENT_INSERT = "INSERT INTO engine_payment_events
                (provider, event_id, kind, provider_type, order_ref, session, payment, amount,
                 currency, payload, donation, subscription, period_end)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, to_timestamp($13))
            ON CONFLICT (provider, event_id) DO NOTHING RETURNING id";
    EVENT_LOCK = "SELECT id, provider, event_id, kind, provider_type, order_ref, session,
                payment, amount, currency, status, note, order_id, received_at, donation,
                subscription, period_end
            FROM engine_payment_events WHERE id = $1 FOR UPDATE";
    EVENT_DONE = "UPDATE engine_payment_events SET status = $2, note = $3, order_id = $4,
                applied_at = now()
            WHERE id = $1";
    EVENTS_OF_ORDER = "SELECT id, provider, event_id, kind, provider_type, order_ref, session,
                payment, amount, currency, status, note, order_id, received_at, donation,
                subscription, period_end
            FROM engine_payment_events WHERE order_id = $1 ORDER BY id";
    EVENTS_OF_DONATION = "SELECT id, provider, event_id, kind, provider_type, order_ref, session,
                payment, amount, currency, status, note, order_id, received_at, donation,
                subscription, period_end
            FROM engine_payment_events WHERE donation_id = $1 ORDER BY id";
    EVENT_DONE_DONATION = "UPDATE engine_payment_events SET status = $2, note = $3,
                donation_id = $4, applied_at = now()
            WHERE id = $1";

    DONATION_INSERT = "INSERT INTO engine_donations
                (public_id, user_id, status, currency, amount, provider, provider_session,
                 provider_payment, source_event, idempotency_key, giver_name, giver_email,
                 employer, occupation, paid_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                    CASE WHEN $3 = 'paid' THEN now() END)
            ON CONFLICT DO NOTHING RETURNING id";
    DONATION_BY_ID = "SELECT id, public_id, user_id, status, currency, amount, provider,
                provider_session, provider_payment, source_event, giver_name, giver_email,
                employer, occupation, note, version, created_at, updated_at, paid_at
            FROM engine_donations WHERE id = $1";
    DONATION_BY_KEY = "SELECT id, public_id, user_id, status, currency, amount, provider,
                provider_session, provider_payment, source_event, giver_name, giver_email,
                employer, occupation, note, version, created_at, updated_at, paid_at
            FROM engine_donations WHERE idempotency_key = $1";
    DONATION_BY_PUBLIC = "SELECT id, public_id, user_id, status, currency, amount, provider,
                provider_session, provider_payment, source_event, giver_name, giver_email,
                employer, occupation, note, version, created_at, updated_at, paid_at
            FROM engine_donations WHERE public_id = $1 AND provider = $2";
    DONATION_BY_SESSION = "SELECT id, public_id, user_id, status, currency, amount, provider,
                provider_session, provider_payment, source_event, giver_name, giver_email,
                employer, occupation, note, version, created_at, updated_at, paid_at
            FROM engine_donations WHERE provider = $1 AND provider_session = $2";
    DONATION_BY_PAYMENT = "SELECT id, public_id, user_id, status, currency, amount, provider,
                provider_session, provider_payment, source_event, giver_name, giver_email,
                employer, occupation, note, version, created_at, updated_at, paid_at
            FROM engine_donations WHERE provider = $1 AND provider_payment = $2
            ORDER BY id DESC LIMIT 1";
    DONATION_BY_SOURCE = "SELECT id, public_id, user_id, status, currency, amount, provider,
                provider_session, provider_payment, source_event, giver_name, giver_email,
                employer, occupation, note, version, created_at, updated_at, paid_at
            FROM engine_donations WHERE provider = $1 AND source_event = $2";
    DONATIONS_PAGE = "SELECT id, public_id, user_id, status, currency, amount, provider,
                provider_session, provider_payment, source_event, giver_name, giver_email,
                employer, occupation, note, version, created_at, updated_at, paid_at
            FROM engine_donations WHERE (CAST($1 AS TEXT) IS NULL OR status = $1)
            ORDER BY id DESC LIMIT $2 OFFSET $3";
    DONATION_COUNTS = "SELECT status, count(*) FROM engine_donations GROUP BY status
            ORDER BY status";
    DONATION_SET_SESSION = "UPDATE engine_donations SET provider_session = $2,
                version = version + 1, updated_at = now()
            WHERE id = $1 AND status = 'pending'";
    DONATION_TRANSITION = "UPDATE engine_donations SET status = $3, note = $4,
                provider_payment = coalesce($5, provider_payment),
                paid_at = CASE WHEN $3 = 'paid' THEN now() ELSE paid_at END,
                version = version + 1, updated_at = now()
            WHERE id = $1 AND version = $2";
    DONATION_NOTE = "UPDATE engine_donations SET note = $2, version = version + 1,
                updated_at = now()
            WHERE id = $1";
    ORDER_NOTE_ANY = "UPDATE engine_orders SET note = $2, version = version + 1,
                updated_at = now()
            WHERE id = $1";

    SUB_INSERT = "INSERT INTO engine_subscriptions
                (public_id, subscriber, user_id, org_id, plan, label, currency, amount, interval,
                 provider, idempotency_key)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
            ON CONFLICT (idempotency_key) DO NOTHING RETURNING id";
    SUB_BY_KEY = "SELECT id, public_id, subscriber, user_id, org_id, plan, label, status, currency,
                amount, interval, provider, provider_session, provider_subscription, checkout_url,
                requested, current_period_end, renewals, note, version, created_at, cancelled_at
            FROM engine_subscriptions WHERE idempotency_key = $1";
    SUB_BY_PUBLIC = "SELECT id, public_id, subscriber, user_id, org_id, plan, label, status,
                currency, amount, interval, provider, provider_session, provider_subscription,
                checkout_url, requested, current_period_end, renewals, note, version, created_at,
                cancelled_at
            FROM engine_subscriptions WHERE public_id = $1";
    SUB_OF_PERSON = "SELECT id, public_id, subscriber, user_id, org_id, plan, label, status,
                currency, amount, interval, provider, provider_session, provider_subscription,
                checkout_url, requested, current_period_end, renewals, note, version, created_at,
                cancelled_at
            FROM engine_subscriptions WHERE subscriber = 'person' AND user_id = $1
            ORDER BY id DESC LIMIT $2";
    SUB_OF_ORG = "SELECT id, public_id, subscriber, user_id, org_id, plan, label, status,
                currency, amount, interval, provider, provider_session, provider_subscription,
                checkout_url, requested, current_period_end, renewals, note, version, created_at,
                cancelled_at
            FROM engine_subscriptions WHERE org_id = $1 ORDER BY id DESC LIMIT $2";
    SUB_FOR_EVENT = "SELECT id, public_id, subscriber, user_id, org_id, plan, label, status,
                currency, amount, interval, provider, provider_session, provider_subscription,
                checkout_url, requested, current_period_end, renewals, note, version, created_at,
                cancelled_at
            FROM engine_subscriptions
            WHERE provider = $1
              AND (public_id = $2 OR provider_subscription = $3 OR provider_session IN ($4, $3))
            ORDER BY (public_id = $2) DESC NULLS LAST LIMIT 1 FOR UPDATE";
    SUB_KEY = "SELECT org_id, user_id FROM engine_subscription_key($1, $2, $3, $4)";
    SUB_SET_SESSION = "UPDATE engine_subscriptions SET provider_session = $2, checkout_url = $3,
                updated_at = now()
            WHERE id = $1 AND status = 'pending'";
    SUB_FAIL_UNSTARTED = "UPDATE engine_subscriptions SET status = 'failed', note = $2,
                version = version + 1, updated_at = now()
            WHERE id = $1 AND status = 'pending' AND provider_session IS NULL";
    SUB_REQUEST = "UPDATE engine_subscriptions SET requested = $2, requested_at = now(),
                note = $3, updated_at = now()
            WHERE id = $1";
    SUB_APPLY = "UPDATE engine_subscriptions SET status = $3,
                provider_subscription = coalesce(provider_subscription, $4),
                current_period_end = coalesce(to_timestamp($5), current_period_end),
                renewals = renewals + $6,
                cancelled_at = CASE WHEN $3 = 'cancelled' THEN coalesce(cancelled_at, now())
                                    ELSE cancelled_at END,
                requested = CASE WHEN $7 THEN NULL ELSE requested END,
                note = coalesce($8, note),
                version = version + 1, updated_at = now()
            WHERE id = $1 AND version = $2";
    EVENT_DONE_SUB = "UPDATE engine_payment_events SET status = $2, note = $3,
                subscription_id = $4, applied_at = now()
            WHERE id = $1";
    DONATIONS_OF_USER = "SELECT id, public_id, user_id, status, currency, amount, provider,
                provider_session, provider_payment, source_event, giver_name, giver_email,
                employer, occupation, note, version, created_at, updated_at, paid_at
            FROM engine_donations WHERE user_id = $1 ORDER BY id DESC LIMIT $2";
}
