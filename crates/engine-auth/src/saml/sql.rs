//! The `saml` feature's statements (see `engine_db::sql`).

engine_db::statements! {
    // ----- sign-ins in progress -----------------------------------------------------
    INSERT_ATTEMPT = "INSERT INTO engine_saml_attempts
            (token_hash, request_id, provider, purpose, user_id, next, created_at, expires_at,
             entity_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";
    PRUNE_ATTEMPTS = "DELETE FROM engine_saml_attempts WHERE expires_at < $1";
    /// The provider a request went to.
    ASKED = "SELECT provider FROM engine_saml_attempts WHERE request_id = $1";
    /// One answer to a request, of the entity it went to: a second finds
    /// `ticket_hash` set.
    ANSWER_ATTEMPT = "UPDATE engine_saml_attempts SET ticket_hash = $4, answer = $5
        WHERE request_id = $1 AND provider = $2 AND expires_at > $3 AND ticket_hash IS NULL
          AND entity_id = $6
        RETURNING 1::bigint";
    /// Single use: the row is gone once read.
    CLAIM_ATTEMPT = "DELETE FROM engine_saml_attempts
        WHERE token_hash = $1 AND ticket_hash = $2 AND expires_at > $3
        RETURNING request_id, provider, purpose, user_id, next, answer";

    // ----- used assertions ------------------------------------------------------------
    PRUNE_ASSERTIONS = "DELETE FROM engine_saml_assertions WHERE expires_at < $1";
    USE_ASSERTION = "INSERT INTO engine_saml_assertions (issuer, assertion_id, expires_at)
        VALUES ($1, $2, $3) ON CONFLICT DO NOTHING RETURNING 1::bigint";

    // ----- federations' identity providers ----------------------------------------------
    ENTITY = "SELECT feed, settings, entity_id, name, sso_url, keys, scopes, expires_at, fetched_at
        FROM engine_saml_entities WHERE feed = $1 AND entity_id = $2";
    /// In whichever federation has it, the one asked first.
    ENTITY_ANYWHERE = "SELECT feed, settings, entity_id, name, sso_url, keys, scopes, expires_at,
            fetched_at
        FROM engine_saml_entities WHERE entity_id = $1 ORDER BY feed = $2 DESC, feed LIMIT 1";
    /// The chooser: every word must be in `search`.
    CHOOSE = "SELECT entity_id, name, sso_url FROM engine_saml_entities
        WHERE feed = $1 AND settings = $2 AND expires_at > $3 AND listed
          AND NOT EXISTS (SELECT 1 FROM unnest($4::text[]) AS w (word)
                          WHERE position(w.word IN search) = 0)
        ORDER BY lower(name), entity_id LIMIT $5";
    /// Usable entities, and when the newest copy was fetched and ends.
    FEED_STATE = "SELECT count(*) FILTER (WHERE settings = $2 AND expires_at > $3),
            max(fetched_at), max(expires_at)
        FROM engine_saml_entities WHERE feed = $1";
    /// Of these issuers, how many are entities still usable. $1: `saml:`
    /// and an entity id each; $2: the feeds in the settings.
    USABLE_ISSUERS = "SELECT count(DISTINCT entity_id) FROM engine_saml_entities
        WHERE 'saml:' || entity_id = ANY($1) AND feed = ANY($2) AND expires_at > $3";
    ENTITY_NAMES = "SELECT DISTINCT ON (entity_id) entity_id, name FROM engine_saml_entities
        WHERE entity_id = ANY($1) AND feed = ANY($2)";
    /// $4: an array of objects.
    STORE_ENTITIES = "INSERT INTO engine_saml_entities
            (feed, settings, fetched_at, entity_id, name, search, listed, sso_url, keys, scopes,
             expires_at)
        SELECT $1, $2, $3, e.entity_id, e.name, e.search, e.listed, e.sso_url, e.keys, e.scopes,
               to_timestamp(e.expires)
        FROM jsonb_to_recordset($4) AS e (entity_id text, name text, search text, listed boolean,
             sso_url text, keys text[], scopes text[], expires bigint)
        ON CONFLICT (feed, entity_id) DO UPDATE SET
            settings = excluded.settings, fetched_at = excluded.fetched_at, name = excluded.name,
            search = excluded.search, listed = excluded.listed, sso_url = excluded.sso_url,
            keys = excluded.keys, scopes = excluded.scopes, expires_at = excluded.expires_at";
    /// What the federation's newest document no longer has.
    DROP_GONE = "DELETE FROM engine_saml_entities WHERE feed = $1 AND fetched_at < $2";
    /// Under other settings, or long expired.
    DROP_STALE = "DELETE FROM engine_saml_entities
        WHERE feed = $1 AND (settings <> $2 OR expires_at < $3)";
    DROP_FEEDS = "DELETE FROM engine_saml_entities WHERE feed <> ALL($1)";
}
