-- Outbound webhook deliveries (engine-webhooks): one row per event and
-- endpoint, written in the transaction of the change; the job that sends it
-- (engine.webhook) updates it after each attempt. The admin's delivery log.
CREATE TABLE engine_webhook_deliveries (
    id bigserial PRIMARY KEY,
    endpoint text NOT NULL,
    event text NOT NULL,
    event_id text NOT NULL,
    -- The exact body sent (and signed) on every attempt.
    body text NOT NULL,
    -- pending, delivered, failed (no attempts left)
    status text NOT NULL DEFAULT 'pending',
    attempts integer NOT NULL DEFAULT 0,
    last_status integer,
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_attempt_at timestamptz,
    delivered_at timestamptz
);
CREATE INDEX engine_webhook_deliveries_recent ON engine_webhook_deliveries (id DESC);
CREATE INDEX engine_webhook_deliveries_endpoint ON engine_webhook_deliveries (endpoint, id DESC);
CREATE INDEX engine_webhook_deliveries_old ON engine_webhook_deliveries (created_at);
