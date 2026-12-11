-- Hammerwright `auth` v0.9 (h2): one notification layer, new-device
-- sign-in alerts and the operator alert stream.

-- Per-user notification preferences, one row per category the user
-- changed (`engine_auth::notify::Category`); no row means both channels
-- on. Security notices are always emailed whatever `email` says.
CREATE TABLE engine_notify_prefs (
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    category text NOT NULL,
    email boolean NOT NULL DEFAULT true,
    admin boolean NOT NULL DEFAULT true,
    PRIMARY KEY (user_id, category)
);

-- Every notice the layer handled: the in-admin channel (`shown`) and the
-- record the rate limits count (`emailed`). `data` never holds a link or
-- a code (the layer drops `*link` keys before storing).
CREATE TABLE engine_notices (
    id bigserial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    category text NOT NULL,
    kind text NOT NULL,
    key text NOT NULL DEFAULT '',
    emailed boolean NOT NULL,
    shown boolean NOT NULL,
    data jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    read_at timestamptz
);
CREATE INDEX engine_notices_kind ON engine_notices (user_id, kind, created_at);
CREATE INDEX engine_notices_shown ON engine_notices (user_id, created_at DESC) WHERE shown;
CREATE INDEX engine_notices_age ON engine_notices (created_at);

-- Browsers an account signed in from: the SHA-256 of the long-lived
-- device cookie, and a coarse name ("Firefox on Android"). A sign-in from
-- a browser not listed here, on an account that has one listed, alerts.
CREATE TABLE engine_known_devices (
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    device_hash bytea NOT NULL,
    name text NOT NULL,
    created_at timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    PRIMARY KEY (user_id, device_hash)
);

-- "Not me" links from new-device alerts. Only the hash is stored; a link
-- is used once (`DELETE ... RETURNING`), signs nobody in and is not a
-- credential.
CREATE TABLE engine_not_me (
    token_hash bytea PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL
);
CREATE INDEX engine_not_me_expiry ON engine_not_me (expires_at);

-- The operator alert stream (`engine_auth::alerts`): failed jobs,
-- certificates near expiry, break-glass use, the password policy turned
-- on, accounts reported by their owner. `id` is the subscribers' cursor.
CREATE TABLE engine_alerts (
    id bigserial PRIMARY KEY,
    at timestamptz NOT NULL,
    kind text NOT NULL,
    severity text NOT NULL,
    subject text NOT NULL,
    detail jsonb NOT NULL,
    key text NOT NULL
);
CREATE INDEX engine_alerts_at ON engine_alerts (at);
CREATE INDEX engine_alerts_key ON engine_alerts (key, at);
