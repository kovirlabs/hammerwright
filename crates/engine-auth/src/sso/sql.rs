//! Linked identities, of OpenID Connect and SAML providers alike (see
//! `engine_db::sql`). The table is named after the first protocol.

engine_db::statements! {
    IDENTITY_USER = "SELECT user_id FROM engine_oidc_identities
        WHERE issuer = $1 AND subject = $2";
    INSERT_IDENTITY = "INSERT INTO engine_oidc_identities
            (user_id, provider, issuer, subject, email, created_at, last_used_at)
        VALUES ($1, $2, $3, $4, $5, $6, $6)
        ON CONFLICT DO NOTHING RETURNING id";
    // No address: the one stored stays.
    TOUCH_IDENTITY = "UPDATE engine_oidc_identities
        SET last_used_at = $3, email = coalesce($4, email)
        WHERE issuer = $1 AND subject = $2";
    IDENTITIES_OF = "SELECT provider, issuer, subject, email, created_at, last_used_at
        FROM engine_oidc_identities WHERE user_id = $1 ORDER BY provider, issuer";
    ISSUER_LINKED = "SELECT count(*) FROM engine_oidc_identities
        WHERE user_id = $1 AND issuer = $2";
    DELETE_IDENTITY = "DELETE FROM engine_oidc_identities WHERE user_id = $1 AND issuer = $2";
    /// Takes the account's row lock (Postgres) so two unlinks of one
    /// account run one after the other.
    LOCK_USER = "UPDATE engine_users SET updated_at = updated_at WHERE id = $1";
    DELETE_USER = "DELETE FROM engine_users WHERE id = $1";
}
