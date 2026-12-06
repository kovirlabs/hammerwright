-- The separate admin origin's black-hole door (g2b; security notes 6.11).
-- A device is enrolled by a one-time link (the first administrator's setup
-- link, an administrator adding a device, or `engine door enrol` in the
-- host shell) and holds a door cookie naming its row. The engine keeps the
-- live rows' ids in memory and checks the cookie's MAC there: no query on
-- the request path. Revoking a device sets `revoked_at`.
CREATE TABLE engine_door_devices (
    id bytea PRIMARY KEY CHECK (length(id) = 16),
    label text NOT NULL,
    via text NOT NULL CHECK (via IN ('setup-link', 'admin', 'break-glass')),
    created_by bigint REFERENCES engine_users(id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL,
    revoked_at timestamptz,
    revoked_by bigint REFERENCES engine_users(id) ON DELETE SET NULL
);
CREATE TABLE engine_door_links (
    id bytea PRIMARY KEY CHECK (length(id) = 16),
    next text NOT NULL,
    via text NOT NULL CHECK (via IN ('setup-link', 'admin', 'break-glass')),
    created_by bigint REFERENCES engine_users(id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz
);
