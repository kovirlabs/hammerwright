//! The `content` feature's statements on its own tables (see
//! `engine_db::sql`). Times are bound by the caller (`$n` = now).

engine_db::statements! {
    // Embargoes (content/0005_holds): the latest hold on an item that has
    // not ended (by the transaction's clock), read by every save that
    // publishes it; ended holds are removed when it is published.
    HELD_UNTIL = "SELECT max(until) FROM engine_publish_holds
        WHERE item_type = $1 AND item_id = $2 AND until > now()";
    HOLDS_ENDED = "DELETE FROM engine_publish_holds
        WHERE item_type = $1 AND item_id = $2 AND until <= now()";
    HOLD_SET = "INSERT INTO engine_publish_holds (item_type, item_id, source, until)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (item_type, item_id, source) DO UPDATE SET until = EXCLUDED.until";
    HOLD_CLEAR = "DELETE FROM engine_publish_holds
        WHERE item_type = $1 AND item_id = $2 AND source = $3";
    HOLDS_OF_SOURCE_CLEAR = "DELETE FROM engine_publish_holds WHERE source = $1";
    // Drafts staged over a live version (content/0008_staged_drafts). Every
    // writer locks the item's row first, so these need no lock of their own.
    STAGED = "SELECT item_id, version, base_version, slug, fields, source_version, author,
            created_at, updated_at
        FROM engine_staged_drafts WHERE item_type = $1 AND item_id = ANY($2)";
    STAGED_VERSIONS = "SELECT item_id, version FROM engine_staged_drafts
        WHERE item_type = $1 AND item_id = ANY($2)";
    STAGED_SAVE = "INSERT INTO engine_staged_drafts
            (item_type, item_id, base_version, slug, fields, source_version, author)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        ON CONFLICT (item_type, item_id) DO UPDATE
        SET version = EXCLUDED.version, base_version = EXCLUDED.base_version,
            slug = EXCLUDED.slug, fields = EXCLUDED.fields,
            source_version = EXCLUDED.source_version, author = EXCLUDED.author,
            updated_at = now()";
    STAGED_DELETE = "DELETE FROM engine_staged_drafts WHERE item_type = $1 AND item_id = $2";
    HELD_DRAFTS = "SELECT count(*) FROM engine_held_drafts WHERE item_type = $1 AND item_id = $2";
    HELD_DRAFT_LIST = "SELECT item_id, version, base_version, slug, fields, source_version, author,
            created_at, updated_at, kept_at
        FROM engine_held_drafts WHERE item_type = $1 AND item_id = $2
        ORDER BY version DESC LIMIT 500";
    HELD_DRAFT = "SELECT item_id, version, base_version, slug, fields, source_version, author,
            created_at, updated_at, kept_at
        FROM engine_held_drafts WHERE item_type = $1 AND item_id = $2 AND version = $3";
    // The archive (content/0012_archive). An item's row is locked before
    // its mark is made or taken away; the triggers refuse every save of a
    // marked one.
    ARCHIVED = "SELECT item_id, archived_at, archived_by FROM engine_archived_items
        WHERE item_type = $1 AND item_id = ANY($2)";
    ARCHIVE_BLOCKED = "SELECT engine_archive_blocked($1, $2)";
    ARCHIVE_UNSCHEDULE = "SELECT engine_archive_unschedule($1, $2)";
    ARCHIVE_MARK = "INSERT INTO engine_archived_items (item_type, item_id, archived_by)
        VALUES ($1, $2, $3)";
    ARCHIVE_UNMARK = "DELETE FROM engine_archived_items WHERE item_type = $1 AND item_id = $2";
    // ----- retention (crate::retention) -----
    RETENTION_RULES = "SELECT item_type, archive_days, delete_days, set_by, set_at
        FROM engine_content_retention ORDER BY item_type";
    RETENTION_RULE = "SELECT item_type, archive_days, delete_days, set_by, set_at
        FROM engine_content_retention WHERE item_type = $1";
    RETENTION_LOCK = "SELECT pg_advisory_xact_lock(hashtextextended('engine_content_retention:' || $1, 0))";
    RETENTION_SET = "INSERT INTO engine_content_retention (item_type, archive_days, delete_days, set_by)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (item_type) DO UPDATE SET archive_days = EXCLUDED.archive_days,
            delete_days = EXCLUDED.delete_days, set_by = EXCLUDED.set_by, set_at = now()";
    RETENTION_CLEAR = "DELETE FROM engine_content_retention WHERE item_type = $1";
    RETENTION_ARCHIVED = "SELECT count(*) FROM engine_archived_items WHERE item_type = $1";
    // Old enough in the archive, and kept there by a legal hold or not.
    RETENTION_DELETE_DUE = "SELECT count(*) FILTER (WHERE NOT held), count(*) FILTER (WHERE held)
        FROM (SELECT EXISTS (SELECT 1 FROM engine_legal_holds h WHERE h.lifted_at IS NULL
                AND h.kind = 'item' AND h.target_type = a.item_type
                AND h.target_id = a.item_id) AS held
            FROM engine_archived_items a
            WHERE a.item_type = $1 AND a.archived_at < now() - make_interval(days => $2::int)) d";
    STAGED_TERMS = "SELECT slug, id, name FROM engine_terms
        WHERE vocabulary = $1 AND slug = ANY($2)";
    REVISION_DATA = "SELECT op, data FROM engine_revisions
        WHERE content_type = $1 AND item_id = $2 AND version = $3";
    HOLD_OF = "SELECT until FROM engine_publish_holds
        WHERE item_type = $1 AND item_id = $2 AND source = $3";
    ITEM_TERMS = "SELECT it.item_id, t.id, t.vocabulary, t.slug, t.name
                   FROM engine_item_terms it JOIN engine_terms t ON t.id = it.term_id
                   WHERE it.content_type = $1 AND it.item_id = ANY($2)
                   ORDER BY t.name, t.id";
    CLEAR_ITEM_TERMS = "DELETE FROM engine_item_terms
        WHERE content_type = $1 AND item_id = $2
          AND term_id IN (SELECT id FROM engine_terms WHERE vocabulary = $3)";
    INSERT_TERM = "INSERT INTO engine_terms (vocabulary, slug, name) VALUES ($1, $2, $3)
        ON CONFLICT (vocabulary, slug) DO NOTHING";
    TERM_ID = "SELECT id FROM engine_terms WHERE vocabulary = $1 AND slug = $2";
    INSERT_ITEM_TERM = "INSERT INTO engine_item_terms (content_type, item_id, term_id)
        VALUES ($1, $2, $3) ON CONFLICT DO NOTHING";
    DELETE_ITEM_TERMS = "DELETE FROM engine_item_terms WHERE content_type = $1 AND item_id = $2";
    INSERT_REVISION = "INSERT INTO engine_revisions (content_type, item_id, version, op, data, author)
        VALUES ($1, $2, $3, $4, $5, $6)";
    REVISIONS = "SELECT id, version, op, author, data, created_at
        FROM engine_revisions WHERE content_type = $1 AND item_id = $2
        ORDER BY version DESC";
    RENAME_TERM = "UPDATE engine_terms SET name = $4, version = version + 1, updated_at = $5
        WHERE vocabulary = $1 AND id = $2 AND version = $3
        RETURNING id, vocabulary, slug, name, version";
    DELETE_TERM = "DELETE FROM engine_terms WHERE vocabulary = $1 AND id = $2 AND version = $3";
    TERM_VERSION = "SELECT version FROM engine_terms WHERE vocabulary = $1 AND id = $2";
    TERMS = "SELECT id, vocabulary, slug, name, version FROM engine_terms
        WHERE vocabulary = $1 ORDER BY name, id";
    ITEM_TERM_IDS = "SELECT term_id FROM engine_item_terms WHERE content_type = $1 AND item_id = $2";
    // Items sharing the most of the given terms (drafts are filtered by the
    // caller, which reads each candidate anyway).
    SHARING_TERMS = "SELECT item_id, count(*) AS shared FROM engine_item_terms
            WHERE term_id = ANY($1) AND content_type = $2 AND item_id <> $3
            GROUP BY item_id ORDER BY shared DESC, item_id DESC LIMIT $4";

    // The accounts (or commands) that created items of a type: the admin
    // list's author filter.
    CREATORS = "SELECT DISTINCT author FROM engine_revisions
        WHERE content_type = $1 AND version = 1 AND author IS NOT NULL
        ORDER BY author LIMIT 200";
    // ----- redirects (crate::redirects) -----
    LOCK_REDIRECTS = "SELECT pg_advisory_xact_lock(hashtext('engine_redirects'))::text";
    REDIRECT_PAIRS = "SELECT from_path, to_url FROM engine_redirects";
    COUNT_REDIRECTS = "SELECT count(*) FROM engine_redirects
        WHERE $1::text IS NULL OR lower(from_path) LIKE $1 ESCAPE '\\'
           OR lower(to_url) LIKE $1 ESCAPE '\\'";
    LIST_REDIRECTS = "SELECT id, from_path, to_url, status, note, auto, version, updated_at
        FROM engine_redirects
        WHERE $1::text IS NULL OR lower(from_path) LIKE $1 ESCAPE '\\'
           OR lower(to_url) LIKE $1 ESCAPE '\\'
        ORDER BY updated_at DESC, id DESC LIMIT $2 OFFSET $3";
    ALL_REDIRECTS = "SELECT id, from_path, to_url, status, note, auto, version, updated_at
        FROM engine_redirects ORDER BY from_path";
    GET_REDIRECT = "SELECT id, from_path, to_url, status, note, auto, version, updated_at
        FROM engine_redirects WHERE id = $1";
    LOCK_REDIRECT = "SELECT id, from_path, to_url, status, note, auto, version, updated_at
        FROM engine_redirects WHERE id = $1 FOR UPDATE";
    REDIRECT_LEADS_ON = "SELECT EXISTS (SELECT 1 FROM engine_redirects
        WHERE from_path = ANY($1) AND status <> 410)";
    REDIRECT_ID_OF = "SELECT id FROM engine_redirects WHERE from_path = $1";
    INSERT_REDIRECT = "INSERT INTO engine_redirects
            (from_path, to_url, status, note, auto, created_at, updated_at)
        VALUES ($1, $2, $3::integer, $4, $5, $6, $6)
        RETURNING id, from_path, to_url, status, note, auto, version, updated_at";
    UPDATE_REDIRECT = "UPDATE engine_redirects
        SET from_path = $2, to_url = $3, status = $4::integer, note = $5, auto = false,
            version = version + 1, updated_at = $6
        WHERE id = $1
        RETURNING id, from_path, to_url, status, note, auto, version, updated_at";
    DELETE_REDIRECT = "DELETE FROM engine_redirects WHERE id = $1";
    DELETE_REDIRECT_FROM = "DELETE FROM engine_redirects WHERE from_path = ANY($1)";
    REPOINT_REDIRECTS = "UPDATE engine_redirects
        SET to_url = $2, version = version + 1, updated_at = $3
        WHERE to_url = $1 AND from_path <> $2";
    UPSERT_AUTO_REDIRECT = "INSERT INTO engine_redirects
            (from_path, to_url, status, note, auto, created_at, updated_at)
        VALUES ($1, $2, 301, 'the item moved', true, $3, $3)
        ON CONFLICT (from_path) DO UPDATE
        SET to_url = EXCLUDED.to_url, status = 301, version = engine_redirects.version + 1,
            updated_at = EXCLUDED.updated_at";
    SAVEPOINT = "SAVEPOINT engine_row";
    RELEASE_SAVEPOINT = "RELEASE SAVEPOINT engine_row";
    ROLLBACK_SAVEPOINT = "ROLLBACK TO SAVEPOINT engine_row";
}
