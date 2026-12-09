-- Object-level permissions (the contrib set): rights on one content item
-- for a role or one account, on top of what roles give on the whole type.
-- A grant only adds: it never takes away what a role allows. Every right
-- needs `view`. Items are not foreign keys (each type has its own table):
-- a deleted item's grants are removed by the content delete in the admin
-- and are harmless meanwhile (ids are never reused).
CREATE TABLE engine_object_grants (
    id bigserial PRIMARY KEY,
    content_type text NOT NULL,
    item_id bigint NOT NULL,
    role text REFERENCES engine_roles (name) ON DELETE CASCADE ON UPDATE CASCADE,
    user_id bigint REFERENCES engine_users (id) ON DELETE CASCADE,
    can_view boolean NOT NULL DEFAULT true,
    can_edit boolean NOT NULL DEFAULT false,
    can_publish boolean NOT NULL DEFAULT false,
    can_delete boolean NOT NULL DEFAULT false,
    created_by text,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((role IS NULL) <> (user_id IS NULL)),
    CHECK (can_view OR NOT (can_edit OR can_publish OR can_delete))
);
CREATE UNIQUE INDEX engine_object_grants_role_item
    ON engine_object_grants (content_type, item_id, role) WHERE role IS NOT NULL;
CREATE UNIQUE INDEX engine_object_grants_user_item
    ON engine_object_grants (content_type, item_id, user_id) WHERE user_id IS NOT NULL;
-- A list filtered to what an account may see: by type, then account or
-- role, giving the item ids.
CREATE INDEX engine_object_grants_user
    ON engine_object_grants (user_id, content_type, item_id) WHERE user_id IS NOT NULL;
CREATE INDEX engine_object_grants_role
    ON engine_object_grants (role, content_type, item_id) WHERE role IS NOT NULL;
