//! The `oauth` feature's statements (see `engine_db::sql`).

engine_db::statements! {
    APPS = "SELECT id, client_id, name, secret_hash, redirect_uris, scopes, created_at
        FROM engine_oauth_apps ORDER BY lower(name), id LIMIT $1";
    APP = "SELECT id, client_id, name, secret_hash, redirect_uris, scopes, created_at
        FROM engine_oauth_apps WHERE id = $1";
    APP_BY_CLIENT = "SELECT id, client_id, name, secret_hash, redirect_uris, scopes, created_at
        FROM engine_oauth_apps WHERE client_id = $1";
    INSERT_APP = "INSERT INTO engine_oauth_apps
            (client_id, name, secret_hash, redirect_uris, scopes, created_at)
        VALUES ($1, $2, $3, $4, $5, $6) RETURNING id";
    UPDATE_APP = "UPDATE engine_oauth_apps SET name = $2, redirect_uris = $3, scopes = $4
        WHERE id = $1";
    SET_SECRET = "UPDATE engine_oauth_apps SET secret_hash = $2
        WHERE id = $1 AND secret_hash IS NOT NULL";
    DELETE_APP = "DELETE FROM engine_oauth_apps WHERE id = $1 RETURNING name";
    // Holds the session it is given in: ending the session waits for this
    // and then revokes it, or comes first and leaves nothing to insert.
    INSERT_GRANT = "INSERT INTO engine_oauth_grants (app_id, user_id, scopes, resource,
            code_hash, code_expires_at, redirect_uri, challenge, created_at, expires_at)
        SELECT $2::bigint, s.user_id, $3::jsonb, $4::text, $5::bytea, $6::timestamptz,
            $7::text, $8::text, $9::timestamptz, $10::timestamptz
        FROM (SELECT user_id FROM engine_sessions WHERE token_hash = $1 FOR KEY SHARE) s
        RETURNING id";
    // Two uses of one code take turns on the grant's row.
    BY_CODE = "SELECT g.id, g.app_id, g.user_id, g.scopes, g.resource, g.redirect_uri,
            g.challenge, g.code_expires_at, g.code_used_at, g.expires_at, g.revoked_at,
            u.active
        FROM engine_oauth_grants g JOIN engine_users u ON u.id = g.user_id
        WHERE g.code_hash = $1 FOR UPDATE OF g";
    USE_CODE = "UPDATE engine_oauth_grants SET code_used_at = $2 WHERE id = $1";
    // Two uses of one refresh token take turns on the token's row, and the
    // second sees it ended.
    BY_REFRESH = "SELECT t.id AS token_id, t.expires_at AS token_expires_at, t.ended_at,
            g.id, g.app_id, g.user_id, g.scopes, g.resource, g.expires_at, g.revoked_at,
            u.active
        FROM engine_oauth_tokens t JOIN engine_oauth_grants g ON g.id = t.grant_id
        JOIN engine_users u ON u.id = g.user_id
        WHERE t.token_hash = $1 AND t.kind = 'refresh' FOR UPDATE OF t";
    INSERT_TOKEN = "INSERT INTO engine_oauth_tokens
            (grant_id, kind, token_hash, scopes, created_at, expires_at)
        VALUES ($1, $2, $3, $4, $5, $6)";
    END_TOKEN = "UPDATE engine_oauth_tokens SET ended_at = $2
        WHERE id = $1 AND ended_at IS NULL";
    REVOKE_GRANT = "UPDATE engine_oauth_grants SET revoked_at = $2
        WHERE id = $1 AND revoked_at IS NULL";
    REVOKE_ALL = "UPDATE engine_oauth_grants SET revoked_at = $1 WHERE revoked_at IS NULL";
    ANY_TOKEN = "SELECT t.id, t.kind, t.grant_id, g.app_id
        FROM engine_oauth_tokens t JOIN engine_oauth_grants g ON g.id = t.grant_id
        WHERE t.token_hash = $1";
    // Every request with an access token: one read by the token's hash.
    LIVE = "SELECT g.id AS grant_id, g.user_id, a.name, t.scopes, a.scopes AS allowed,
            t.created_at, t.expires_at, g.last_used_at
        FROM engine_oauth_tokens t JOIN engine_oauth_grants g ON g.id = t.grant_id
        JOIN engine_oauth_apps a ON a.id = g.app_id
        JOIN engine_users u ON u.id = g.user_id
        WHERE t.token_hash = $1 AND t.kind = 'access' AND t.ended_at IS NULL
          AND t.expires_at > $2 AND g.revoked_at IS NULL AND g.expires_at > $2
          AND g.resource = $3 AND u.active";
    TOUCH = "UPDATE engine_oauth_grants SET last_used_at = $2
        WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < $3)";
    PRUNE_TOKENS = "DELETE FROM engine_oauth_tokens WHERE expires_at < $1";
    PRUNE_GRANTS = "DELETE FROM engine_oauth_grants g WHERE g.code_expires_at < $1
        AND (g.revoked_at IS NOT NULL OR NOT EXISTS
            (SELECT 1 FROM engine_oauth_tokens t WHERE t.grant_id = g.id))";
}
