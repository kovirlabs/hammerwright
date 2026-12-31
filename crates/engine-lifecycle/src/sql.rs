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
    // The export to a SIEM (export.rs, "The horizon").
    AUDIT_LAST_ID = "SELECT CASE WHEN is_called THEN last_value ELSE 0 END
        FROM engine_audit_id_seq";
    AUDIT_WRITERS = "SELECT DISTINCT virtualtransaction FROM pg_locks
        WHERE locktype = 'relation' AND relation = 'engine_audit'::regclass
          AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
          AND mode = 'RowExclusiveLock' AND granted";
    // The last id of the unbroken run after $1 (NULL: $1 + 1 is missing).
    AUDIT_CONTIGUOUS = "SELECT max(id) FROM (
            SELECT id, row_number() OVER (ORDER BY id) AS n FROM (
                SELECT id FROM engine_audit WHERE id > $1 AND id <= $2
                ORDER BY id LIMIT 10000) p) t
        WHERE id = $1 + n";
    EXPORT_AUDIT = "SELECT id, at, actor_kind, actor, request_id, action, source, object_type,
            object_id, changes, note, batch, locale, translation_group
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
          AND id > $10 AND id <= $11
        ORDER BY id LIMIT $12";
    EXPORT_ENSURE = "INSERT INTO engine_audit_export (one)
        SELECT true WHERE NOT EXISTS (SELECT 1 FROM engine_audit_export)
        ON CONFLICT DO NOTHING";
    EXPORT_CLAIM = "UPDATE engine_audit_export
        SET lease = $1, lease_until = now() + make_interval(secs => $2)
        WHERE (lease_until IS NULL OR lease_until < now())
          AND (retry_at IS NULL OR retry_at <= now())
        RETURNING cursor, failures";
    EXPORT_CONFIRM = "UPDATE engine_audit_export
        SET cursor = $3, sent_at = now(), failures = 0, retry_at = NULL,
            last_error = NULL, last_error_at = NULL,
            lease_until = now() + make_interval(secs => $4)
        WHERE lease = $1 AND cursor = $2";
    EXPORT_FAILED = "UPDATE engine_audit_export
        SET failures = failures + 1, last_error = $2, last_error_at = now(),
            retry_at = now() + make_interval(secs => $3), lease = NULL, lease_until = NULL
        WHERE lease = $1";
    EXPORT_RELEASE = "UPDATE engine_audit_export SET lease = NULL, lease_until = NULL
        WHERE lease = $1";
    EXPORT_LOCK = "SELECT cursor FROM engine_audit_export FOR UPDATE";
    EXPORT_GAP = "UPDATE engine_audit_export
        SET gap_from = $1, gap_to = $2, gap_at = now(), gap_entries = gap_entries + $3";
    EXPORT_STATUS = "SELECT coalesce(e.cursor, 0) AS cursor,
            (SELECT count(*) FROM (SELECT 1 FROM engine_audit a WHERE a.id > coalesce(e.cursor, 0)
                LIMIT $1) w) AS waiting,
            (SELECT greatest(extract(epoch FROM now() - a.at), 0)::bigint FROM engine_audit a
                WHERE a.id > coalesce(e.cursor, 0) ORDER BY a.id LIMIT 1) AS lag_s,
            extract(epoch FROM now() - e.sent_at)::bigint AS sent_s_ago,
            coalesce(e.failures, 0) AS failures, e.last_error,
            extract(epoch FROM now() - e.last_error_at)::bigint AS last_error_s_ago,
            CASE WHEN e.retry_at > now()
                THEN extract(epoch FROM e.retry_at - now())::bigint END AS retry_in_s,
            coalesce(e.gap_entries, 0) AS gap_entries, e.gap_from, e.gap_to
        FROM (SELECT 1) one LEFT JOIN engine_audit_export e ON true";
    PRUNE_AUDIT_SENT = "DELETE FROM engine_audit
        WHERE at < now() - make_interval(days => $1::int)
          AND id <= (SELECT cursor FROM engine_audit_export)";
    PRUNE_AUDIT_UNSENT = "WITH gone AS (DELETE FROM engine_audit
            WHERE at < now() - make_interval(days => $1::int) AND id > $2 RETURNING id)
        SELECT count(*), min(id), max(id) FROM gone";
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
