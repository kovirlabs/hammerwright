//! The `oidc` feature's statements (see `engine_db::sql`).

engine_db::statements! {
    // ----- sign-in attempts in progress ------------------------------------------
    INSERT_STATE = "INSERT INTO engine_oidc_states
            (token_hash, provider, state, nonce, verifier, purpose, user_id, next,
             created_at, expires_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)";
    PRUNE_STATES = "DELETE FROM engine_oidc_states WHERE expires_at < $1";
    /// Single use: the row is gone once read.
    CLAIM_STATE = "DELETE FROM engine_oidc_states WHERE token_hash = $1 AND expires_at > $2
        RETURNING provider, state, nonce, verifier, purpose, user_id, next";
}
