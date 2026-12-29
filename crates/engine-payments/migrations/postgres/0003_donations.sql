-- Donations: a second record type beside orders (spec "Payments and
-- donations"). The giver picks the amount; the optional compliance fields
-- (employer, occupation) are kept when given. A donation is made either
-- by the donation form (`pending`, then the provider's events move it) or
-- by a provider event with no record made first (a donate button): then
-- the event that made it is `source_event`, unique per provider, so a
-- repeated delivery makes no second donation.
CREATE TABLE engine_donations (
    id bigserial PRIMARY KEY,
    public_id text NOT NULL UNIQUE CHECK (public_id ~ '^don_[A-Za-z0-9_-]{8,40}$'),
    user_id bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'processing', 'paid', 'failed', 'expired', 'cancelled',
                          'refunded', 'returned', 'flagged')),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    -- Minor units, chosen by the giver.
    amount bigint NOT NULL CHECK (amount > 0),
    provider text NOT NULL,
    provider_session text,
    provider_payment text,
    source_event text,
    -- The form's idempotency key (none for webhook-made donations).
    idempotency_key text CHECK (length(idempotency_key) BETWEEN 16 AND 100),
    giver_name text CHECK (length(giver_name) <= 200),
    giver_email text CHECK (length(giver_email) <= 254),
    employer text CHECK (length(employer) <= 200),
    occupation text CHECK (length(occupation) <= 200),
    note text,
    version integer NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    paid_at timestamptz,
    UNIQUE (provider, source_event),
    UNIQUE (provider, provider_session),
    UNIQUE (idempotency_key)
);

CREATE INDEX engine_donations_status ON engine_donations (status, id DESC);
CREATE INDEX engine_donations_payment ON engine_donations (provider, provider_payment);

-- What the provider said of the giver (for an event that may make a
-- donation), and the donation an event was applied to.
ALTER TABLE engine_payment_events
    ADD COLUMN donation jsonb,
    ADD COLUMN donation_id bigint REFERENCES engine_donations (id) ON DELETE SET NULL;
CREATE INDEX engine_payment_events_donation ON engine_payment_events (donation_id, id)
    WHERE donation_id IS NOT NULL;
