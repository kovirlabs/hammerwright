-- Content shared between the sites of one install (spec v1.2, D055;
-- DECISIONS.md, "Content shared between sites"). Each site keeps its own
-- half in its own database: what it offers as a library, which libraries
-- it subscribed to, and, for each copy it holds, the library's values and
-- the fields overridden here. No site reads another's tables: signed
-- bundles come and go over the site's own control socket.
--
-- Cell-local, never synced (D040). Expand-only: new tables.

-- This site in the control room's eyes, and the bundle it offers.
CREATE TABLE engine_share_site (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    -- The organisation the host's operator recorded for this site
    -- (the control room says so); NULL: none, and nothing is shared.
    organisation text,
    -- This cell's public signing key, hex (D017: the private one never
    -- leaves the control room).
    public_key text,
    -- The site is a library: its admins offer the items below.
    offering boolean NOT NULL DEFAULT false,
    -- What the bundle was made from, to tell cheaply that nothing changed.
    seen text NOT NULL DEFAULT '',
    digest text NOT NULL DEFAULT '',
    bundle bytea,
    bundle_sha256 text,
    bundle_at timestamptz
);
INSERT INTO engine_share_site DEFAULT VALUES;

-- What a library offers: a whole type (slug '') or one item.
CREATE TABLE engine_share_offers (
    item_type text NOT NULL,
    slug text NOT NULL DEFAULT '',
    added_by text,
    added_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (item_type, slug)
);

-- The libraries of this site's organisation, as the control room
-- announces them, and this site's subscriptions.
CREATE TABLE engine_share_libraries (
    cell uuid PRIMARY KEY,
    name text NOT NULL,
    -- Still offered (the last announcement named it).
    offered boolean NOT NULL DEFAULT true,
    offered_key text NOT NULL,
    -- Pinned when an admin subscribed: a changed key is refused until an
    -- admin subscribes again.
    public_key text,
    organisation text,
    subscribed_at timestamptz,
    subscribed_by text,
    -- The last bundle imported, and the last one that could not be.
    seq bigint NOT NULL DEFAULT 0,
    failed_seq bigint NOT NULL DEFAULT 0,
    -- An admin asked for the current bundle again.
    again boolean NOT NULL DEFAULT false,
    imported_at timestamptz,
    error text,
    notes jsonb NOT NULL DEFAULT '[]',
    CHECK (subscribed_at IS NULL OR (public_key IS NOT NULL AND organisation IS NOT NULL))
);

-- The origin marker of a local copy: a row of `content_<type>` that came
-- from a library. `fields` are the library's values as last received
-- (relations by slug, media by hash); a field in `overrides` is this
-- site's own; one in `conflicts` is overridden and changed in the library
-- since.
CREATE TABLE engine_share_items (
    library uuid NOT NULL REFERENCES engine_share_libraries (cell) ON DELETE CASCADE,
    item_type text NOT NULL,
    slug text NOT NULL,
    locale text NOT NULL DEFAULT '',
    item_id bigint NOT NULL,
    fields jsonb NOT NULL,
    overrides text[] NOT NULL DEFAULT '{}',
    conflicts text[] NOT NULL DEFAULT '{}',
    -- The library no longer shares it; the copy stays.
    withdrawn boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (library, item_type, slug, locale)
);
CREATE UNIQUE INDEX engine_share_items_item ON engine_share_items (item_type, item_id);

-- migrate:down
DROP TABLE engine_share_items;
DROP TABLE engine_share_libraries;
DROP TABLE engine_share_offers;
DROP TABLE engine_share_site;
