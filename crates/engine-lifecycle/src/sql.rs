//! This crate's statements on its own tables (see `engine_db::sql`).

engine_db::statements! {
    INSERT_AUDIT = "INSERT INTO engine_audit
            (actor_kind, actor, request_id, action, source, object_type, object_id, changes, note,
             batch, locale, translation_group)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)";
    INSERT_AUDIT_AT = "INSERT INTO engine_audit
            (actor_kind, actor, request_id, action, source, object_type, object_id, changes, note, at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)";
    INSERT_AUDIT_ONCE = "INSERT INTO engine_audit
            (actor_kind, actor, request_id, action, source, object_type, object_id, changes, note,
             batch, at, outbox_key)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12::text::uuid)
        ON CONFLICT (outbox_key) WHERE outbox_key IS NOT NULL DO NOTHING";
    COUNT_AUDIT = "SELECT count(*) FROM engine_audit
        WHERE ($1::text IS NULL OR actor_kind = $1)
          AND ($2::text IS NULL OR lower(actor) LIKE $2 ESCAPE '\\')
          AND ($3::text IS NULL OR action = $3)
          AND ($4::text IS NULL OR object_type = $4)
          AND ($5::text IS NULL OR object_id = $5)
          AND ($6::text IS NULL OR request_id = $6)
          AND ($7::text IS NULL OR at >= ($7::text)::date)
          AND ($8::text IS NULL OR at < ($8::text)::date + 1)
          AND ($9::text IS NULL OR batch = $9)";
    LIST_AUDIT = "SELECT id, at, actor_kind, actor, request_id, action, source, object_type,
            object_id, changes, note, batch
        FROM engine_audit
        WHERE ($1::text IS NULL OR actor_kind = $1)
          AND ($2::text IS NULL OR lower(actor) LIKE $2 ESCAPE '\\')
          AND ($3::text IS NULL OR action = $3)
          AND ($4::text IS NULL OR object_type = $4)
          AND ($5::text IS NULL OR object_id = $5)
          AND ($6::text IS NULL OR request_id = $6)
          AND ($7::text IS NULL OR at >= ($7::text)::date)
          AND ($8::text IS NULL OR at < ($8::text)::date + 1)
          AND ($9::text IS NULL OR batch = $9)
        ORDER BY id DESC LIMIT $10 OFFSET $11";
    PRUNE_AUDIT = "DELETE FROM engine_audit WHERE at < now() - make_interval(days => $1::int)";
    LIST_CREDENTIALS = "SELECT name, sealed, updated_at FROM engine_credentials ORDER BY name";
    PUT_CREDENTIAL = "INSERT INTO engine_credentials (name, sealed) VALUES ($1, $2)
        ON CONFLICT (name) DO UPDATE SET sealed = EXCLUDED.sealed, updated_at = now()";
    RESEAL_CREDENTIAL = "UPDATE engine_credentials SET sealed = $2 WHERE name = $1 AND sealed = $3";
    DELETE_CREDENTIAL = "DELETE FROM engine_credentials WHERE name = $1";
    LIST_FLAGS = "SELECT name, enabled, updated_at FROM engine_flags ORDER BY name";
    SET_FLAG = "INSERT INTO engine_flags (name, enabled) VALUES ($1, $2)
        ON CONFLICT (name) DO UPDATE SET enabled = EXCLUDED.enabled, updated_at = now()
        RETURNING (xmax = 0) AS created";
    DELETE_FLAG = "DELETE FROM engine_flags WHERE name = $1";
    COLUMNS = "SELECT column_name::text FROM information_schema.columns
        WHERE table_schema = current_schema() AND table_name = $1 ORDER BY ordinal_position";
}
