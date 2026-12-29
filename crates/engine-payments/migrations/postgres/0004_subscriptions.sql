-- Subscriptions (spec "Payments and donations", "Organisations and
-- teams"): a recurring plan paid through the provider, belonging to a
-- person (`subscriber = 'person'`, `user_id`) or an organisation
-- (`subscriber = 'organisation'`, `org_id`; `user_id` is who started it).
-- The provider's webhooks move it: a renewal (`active`, `current_period_end`
-- moves on), a failed renewal (`past_due`), a pause, a resume, the end
-- (`cancelled`). With the `organisations` feature, payments/0005 puts the
-- table under row-level security.
CREATE TABLE engine_subscriptions (
    id bigserial PRIMARY KEY,
    public_id text NOT NULL UNIQUE CHECK (public_id ~ '^sub_[A-Za-z0-9_-]{8,40}$'),
    subscriber text NOT NULL CHECK (subscriber IN ('person', 'organisation')),
    user_id bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    org_id bigint,
    plan text NOT NULL CHECK (plan ~ '^[a-z0-9][a-z0-9_-]{0,62}$'),
    label text NOT NULL CHECK (length(label) BETWEEN 1 AND 200),
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'active', 'past_due', 'paused', 'cancelled', 'failed')),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    amount bigint NOT NULL CHECK (amount > 0),
    interval text NOT NULL CHECK (interval IN ('month', 'year')),
    provider text NOT NULL,
    provider_session text,
    provider_subscription text,
    checkout_url text,
    idempotency_key text NOT NULL CHECK (length(idempotency_key) BETWEEN 16 AND 100),
    -- What was last asked of the provider (`pause`, `resume`, `cancel`)
    -- and when; the status moves when its webhook arrives.
    requested text CHECK (requested IN ('pause', 'resume', 'cancel')),
    requested_at timestamptz,
    current_period_end timestamptz,
    renewals integer NOT NULL DEFAULT 0,
    note text,
    version integer NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    cancelled_at timestamptz,
    CHECK ((subscriber = 'person' AND org_id IS NULL)
        OR (subscriber = 'organisation' AND org_id IS NOT NULL)),
    UNIQUE (provider, provider_session),
    UNIQUE (provider, provider_subscription),
    UNIQUE (idempotency_key)
);

CREATE INDEX engine_subscriptions_user ON engine_subscriptions (user_id, id DESC)
    WHERE subscriber = 'person';
CREATE INDEX engine_subscriptions_org ON engine_subscriptions (org_id, id DESC)
    WHERE org_id IS NOT NULL;

-- Subscription events: the provider's subscription id, the period a
-- renewal paid for, the subscription it was applied to; two new kinds.
ALTER TABLE engine_payment_events
    ADD COLUMN subscription text,
    ADD COLUMN period_end timestamptz,
    ADD COLUMN subscription_id bigint REFERENCES engine_subscriptions (id) ON DELETE SET NULL;
ALTER TABLE engine_payment_events DROP CONSTRAINT engine_payment_events_kind_check;
ALTER TABLE engine_payment_events ADD CONSTRAINT engine_payment_events_kind_check
    CHECK (kind IN ('processing', 'paid', 'failed', 'expired', 'cancelled', 'refunded',
                    'returned', 'paused', 'resumed'));
CREATE INDEX engine_payment_events_subscription ON engine_payment_events (subscription_id, id)
    WHERE subscription_id IS NOT NULL;

-- The key of one subscription, found by what a verified webhook names
-- (the engine's id, the provider's subscription or checkout session;
-- PayPal's checkout is the subscription itself), so
-- the job that applies the event can open a transaction keyed to the
-- subscription's organisation or person. It returns the key only, never
-- the row. SECURITY DEFINER: the owner is not filtered by row-level
-- security; the request role is.
CREATE FUNCTION engine_subscription_key(p_provider text, p_public text, p_sub text, p_session text)
    RETURNS TABLE (org_id bigint, user_id bigint)
    LANGUAGE sql STABLE SECURITY DEFINER
    SET search_path = pg_catalog, public
    AS $$
        SELECT s.org_id, s.user_id FROM engine_subscriptions s
        WHERE s.provider = p_provider
          AND (s.public_id = p_public OR s.provider_subscription = p_sub
               OR s.provider_session IN (p_session, p_sub))
        ORDER BY (s.public_id = p_public) DESC NULLS LAST
        LIMIT 1
    $$;
