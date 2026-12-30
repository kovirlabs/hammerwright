//! This crate's statements on its own tables (see `engine_db::sql`).

engine_db::statements! {
    // Legal holds (crate::holds).
    SET_HOLD = "INSERT INTO engine_legal_holds (name, reason, kind, target_type, target_id, set_by)
        VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING
        RETURNING id, name, reason, kind, target_type, target_id, set_by, set_at,
            lifted_by, lifted_at";
    LIFT_HOLD = "UPDATE engine_legal_holds SET lifted_by = $2, lifted_at = now()
        WHERE id = $1 AND lifted_at IS NULL
        RETURNING id, name, reason, kind, target_type, target_id, set_by, set_at,
            lifted_by, lifted_at";
    STANDING_HOLDS = "SELECT id, name, reason, kind, target_type, target_id, set_by, set_at,
            lifted_by, lifted_at
        FROM engine_legal_holds WHERE lifted_at IS NULL ORDER BY id";
    LIFTED_HOLDS = "SELECT id, name, reason, kind, target_type, target_id, set_by, set_at,
            lifted_by, lifted_at
        FROM engine_legal_holds WHERE lifted_at IS NOT NULL ORDER BY lifted_at DESC, id DESC LIMIT $1";
    HOLDS_ON = "SELECT id, name, reason, kind, target_type, target_id, set_by, set_at,
            lifted_by, lifted_at
        FROM engine_legal_holds
        WHERE lifted_at IS NULL AND target_type = $2
          AND ((kind = $1 AND target_id IS NOT DISTINCT FROM $3::bigint)
               OR ($1 = 'submission' AND kind = 'form'))
        ORDER BY id";
    INSERT_AUDIT = "INSERT INTO engine_audit
            (actor_kind, actor, request_id, action, source, object_type, object_id, changes, note,
             batch, locale, translation_group)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)";
    INSERT_AUDIT_AT = "INSERT INTO engine_audit
            (actor_kind, actor, request_id, action, source, object_type, object_id, changes, note, at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)";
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
    DELETE_CREDENTIAL = "DELETE FROM engine_credentials WHERE name = $1";
    LIST_FLAGS = "SELECT name, enabled, updated_at FROM engine_flags ORDER BY name";
    SET_FLAG = "INSERT INTO engine_flags (name, enabled) VALUES ($1, $2)
        ON CONFLICT (name) DO UPDATE SET enabled = EXCLUDED.enabled, updated_at = now()
        RETURNING (xmax = 0) AS created";
    DELETE_FLAG = "DELETE FROM engine_flags WHERE name = $1";
    COLUMNS = "SELECT column_name::text FROM information_schema.columns
        WHERE table_schema = current_schema() AND table_name = $1 ORDER BY ordinal_position";
}
