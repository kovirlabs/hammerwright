//! The `saml` feature's statements (see `engine_db::sql`).

engine_db::statements! {
    // ----- sign-ins in progress -----------------------------------------------------
    INSERT_ATTEMPT = "INSERT INTO engine_saml_attempts
            (token_hash, request_id, provider, purpose, user_id, next, created_at, expires_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
    PRUNE_ATTEMPTS = "DELETE FROM engine_saml_attempts WHERE expires_at < $1";
    /// One answer to a request: a second finds `ticket_hash` set.
    ANSWER_ATTEMPT = "UPDATE engine_saml_attempts SET ticket_hash = $4, answer = $5
        WHERE request_id = $1 AND provider = $2 AND expires_at > $3 AND ticket_hash IS NULL
        RETURNING 1::bigint";
    /// Single use: the row is gone once read.
    CLAIM_ATTEMPT = "DELETE FROM engine_saml_attempts
        WHERE token_hash = $1 AND ticket_hash = $2 AND expires_at > $3
        RETURNING request_id, provider, purpose, user_id, next, answer";

    // ----- used assertions ------------------------------------------------------------
    PRUNE_ASSERTIONS = "DELETE FROM engine_saml_assertions WHERE expires_at < $1";
    USE_ASSERTION = "INSERT INTO engine_saml_assertions (issuer, assertion_id, expires_at)
        VALUES ($1, $2, $3) ON CONFLICT DO NOTHING RETURNING 1::bigint";
}
