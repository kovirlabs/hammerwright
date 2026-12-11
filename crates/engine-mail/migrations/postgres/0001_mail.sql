-- Hammerwright `mail` feature (v0.9): the suppression list and inbound mail.
--
-- Both are per site (one database per site) and carry no organisation, so
-- they have no row-level security; the request role gets its row rights
-- from `engine migrate`'s grants (DECISIONS.md, "Mail: inbound, DKIM,
-- suppression").

-- Addresses the engine no longer sends to: a permanent bounce or a
-- complaint reported by the mail provider, or an administrator's entry.
-- `address` is stored lower-cased; sending looks it up first.
CREATE TABLE engine_mail_suppressions (
    address text PRIMARY KEY CHECK (address = lower(address) AND length(address) <= 320),
    reason text NOT NULL CHECK (reason IN ('bounce', 'complaint', 'manual')),
    detail text NOT NULL DEFAULT '' CHECK (length(detail) <= 1000),
    source text NOT NULL DEFAULT '' CHECK (length(source) <= 64),
    hits integer NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX engine_mail_suppressions_recent ON engine_mail_suppressions (updated_at DESC);

-- Received mail: one row per message, routed to a job (`job_kind`) or
-- kept unrouted. `raw` is the message as received (capped by
-- `[mail.inbound] max_bytes`); attachments that failed the uploads'
-- content checks are listed in `attachments` as refused and never handed
-- to a handler.
CREATE TABLE engine_mail_inbound (
    id bigserial PRIMARY KEY,
    received_at timestamptz NOT NULL DEFAULT now(),
    source text NOT NULL,
    envelope_from text NOT NULL DEFAULT '',
    recipient text NOT NULL,
    from_header text NOT NULL DEFAULT '',
    subject text NOT NULL DEFAULT '',
    message_id text NOT NULL DEFAULT '',
    size integer NOT NULL,
    route text NOT NULL DEFAULT '',
    job_kind text NOT NULL DEFAULT '',
    job_id bigint,
    attachments jsonb NOT NULL DEFAULT '[]',
    raw bytea NOT NULL
);
CREATE INDEX engine_mail_inbound_recent ON engine_mail_inbound (received_at DESC);
-- A provider's retry of the same message is stored once.
CREATE UNIQUE INDEX engine_mail_inbound_once
    ON engine_mail_inbound (recipient, message_id) WHERE message_id <> '';
