//! The SCIM client's accounts, groups and tokens (see `engine_db::sql`).

engine_db::statements! {
    // ----- tokens --------------------------------------------------------------
    TOKENS = "SELECT id, name, prefix, created_at, last_used_at, revoked_at
        FROM engine_scim_tokens ORDER BY revoked_at IS NOT NULL, id DESC LIMIT 50";
    LIVE_TOKENS = "SELECT count(*) FROM engine_scim_tokens WHERE revoked_at IS NULL";
    INSERT_TOKEN = "INSERT INTO engine_scim_tokens (name, token_hash, prefix, created_by, created_at)
        VALUES ($1, $2, $3, $4, $5) RETURNING id";
    TOKEN = "SELECT id, name FROM engine_scim_tokens WHERE token_hash = $1 AND revoked_at IS NULL";
    TOUCH_TOKEN = "UPDATE engine_scim_tokens SET last_used_at = $2
        WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < $3)";
    REVOKE_TOKEN = "UPDATE engine_scim_tokens SET revoked_at = $2
        WHERE id = $1 AND revoked_at IS NULL RETURNING name";
    REVOKE_TOKENS = "UPDATE engine_scim_tokens SET revoked_at = $1 WHERE revoked_at IS NULL";
    // ----- accounts ------------------------------------------------------------
    USER_COUNT = "SELECT count(*) FROM engine_scim_users WHERE deleted_at IS NULL";
    USER_PAGE = "SELECT user_id FROM engine_scim_users WHERE deleted_at IS NULL
        ORDER BY user_id OFFSET $1 LIMIT $2";
    USERS = "SELECT s.user_id, s.external_id, s.blocked, k.key_id, k.wrapped
        FROM engine_scim_users s LEFT JOIN engine_user_keys k ON k.user_id = s.user_id
        WHERE s.user_id = ANY($1) AND s.deleted_at IS NULL ORDER BY s.user_id";
    BY_EXTERNAL_ID = "SELECT user_id, deleted_at IS NOT NULL FROM engine_scim_users
        WHERE external_hash = $1";
    INSERT_USER = "INSERT INTO engine_scim_users (user_id, external_id, external_hash, blocked)
        VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING";
    BLOCK_NEW = "UPDATE engine_users SET active = false WHERE id = $1";
    // Nothing when the account isn't the client's (any more).
    SET_USER = "UPDATE engine_scim_users
        SET external_id = CASE WHEN $2 THEN $3 ELSE external_id END,
            external_hash = CASE WHEN $2 THEN $4 ELSE external_hash END,
            blocked = coalesce($5, blocked), deleted_at = $6
        WHERE user_id = $1 AND (deleted_at IS NOT NULL) = $7";
    FORGET_BLOCK = "UPDATE engine_scim_users SET blocked = false WHERE user_id = $1 AND blocked";
    // API tokens are another crate's table, and not in every build.
    HAS_API_TOKENS = "SELECT to_regclass('engine_api_tokens') IS NOT NULL";
    REVOKE_API_TOKENS = "UPDATE engine_api_tokens SET revoked_at = $2
        WHERE user_id = $1 AND revoked_at IS NULL";
    // ----- groups --------------------------------------------------------------
    GROUPS_OF = "SELECT m.user_id, g.id, g.name FROM engine_group_members m
        JOIN engine_groups g ON g.id = m.group_id
        WHERE m.user_id = ANY($1) AND g.source = 'scim' ORDER BY m.user_id, g.id";
    GROUP_COUNT = "SELECT count(*) FROM engine_groups WHERE source = 'scim'";
    GROUP_PAGE = "SELECT id, name, external_id FROM engine_groups WHERE source = 'scim'
        ORDER BY id OFFSET $1 LIMIT $2";
    GROUP = "SELECT id, name, external_id FROM engine_groups WHERE source = 'scim' AND id = $1";
    GROUP_BY_EXTERNAL_ID = "SELECT id, name, external_id FROM engine_groups
        WHERE source = 'scim' AND external_id = $1";
    LOCK_GROUP = "SELECT id, name, external_id FROM engine_groups
        WHERE source = 'scim' AND id = $1 FOR UPDATE";
    INSERT_GROUP = "INSERT INTO engine_groups (source, name, external_id)
        VALUES ('scim', $1, $2) ON CONFLICT DO NOTHING RETURNING id";
    GROUP_TAKEN = "SELECT EXISTS (SELECT 1 FROM engine_groups
        WHERE source = 'scim' AND id <> $1 AND (name = $2 OR external_id = $3))";
    SET_GROUP = "UPDATE engine_groups SET name = $2, external_id = $3 WHERE id = $1";
    DELETE_GROUP = "DELETE FROM engine_groups WHERE id = $1";
    MEMBERS = "SELECT m.user_id FROM engine_group_members m
        JOIN engine_scim_users s ON s.user_id = m.user_id
        WHERE m.group_id = $1 AND s.deleted_at IS NULL ORDER BY m.user_id";
    KNOWN = "SELECT user_id FROM engine_scim_users
        WHERE user_id = ANY($1) AND deleted_at IS NULL";
    JOIN_GROUP = "INSERT INTO engine_group_members (group_id, user_id)
        SELECT $1, u FROM unnest($2::bigint[]) u ON CONFLICT DO NOTHING";
    LEAVE_GROUP = "DELETE FROM engine_group_members WHERE group_id = $1 AND user_id = ANY($2)";
}
