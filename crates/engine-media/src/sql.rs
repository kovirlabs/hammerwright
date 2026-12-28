//! The `media` feature's statements (see `engine_db::sql`).

engine_db::statements! {
    INSERT = "INSERT INTO engine_media
            (name, ext, mime, original_name, bytes, width, height, variants, sha256, alt,
             private, uploaded_by, created_at, updated_at, quarantine, scan_note, upload_id,
             title, caption, credit, rights_note, rights_expires, keywords, focal_x, focal_y,
             folder_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13, $14, $15, $16,
             $17, $18, $19, $20, CAST($21 AS text)::date, $22, $23, $24, $25)
        ON CONFLICT (upload_id) WHERE upload_id IS NOT NULL DO NOTHING
        RETURNING id";
    BY_UPLOAD_ID = "SELECT id FROM engine_media WHERE upload_id = $1";
    PRESENT = "SELECT id FROM engine_media WHERE id = ANY($1)";
    GET = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note,
            title, caption, credit, rights_note, to_char(rights_expires, 'YYYY-MM-DD') AS rights_expires,
            keywords, focal_x, focal_y, withdrawn_at, folder_id
        FROM engine_media WHERE id = $1";
    // The library's list, counted and picked by one set of conditions (keep
    // the three alike). A condition whose value is null (or an empty list) folds away when the
    // statement is planned with its values, so the indexes on tsv, tags,
    // folder_id and rights_expires are used where they help.
    LIST = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note,
            title, caption, credit, rights_note, to_char(rights_expires, 'YYYY-MM-DD') AS rights_expires,
            keywords, focal_x, focal_y, withdrawn_at, folder_id
        FROM engine_media WHERE private = $1
          AND (CAST($2 AS text) IS NULL OR mime LIKE $2)
          AND (CAST($3 AS text) IS NULL OR tsv @@ to_tsquery('simple'::regconfig, $3))
          AND (CAST($4 AS text) IS NULL OR tags @> ARRAY[lower(CAST($4 AS text))])
          AND (cardinality(CAST($5 AS bigint[])) = 0 OR folder_id = ANY($5))
          AND (NOT CAST($6 AS boolean) OR folder_id IS NULL)
          AND (CAST($7 AS text) IS NULL OR engine_media.rights_expires >= CAST($7 AS text)::date)
          AND (CAST($8 AS text) IS NULL OR engine_media.rights_expires <= CAST($8 AS text)::date)
          AND (NOT CAST($9 AS boolean) OR engine_media.rights_expires IS NULL)
        ORDER BY CASE WHEN CAST($10 AS boolean) THEN engine_media.rights_expires END, id DESC
        LIMIT $11 OFFSET $12";
    COUNT = "SELECT count(*) FROM engine_media WHERE private = $1
          AND (CAST($2 AS text) IS NULL OR mime LIKE $2)
          AND (CAST($3 AS text) IS NULL OR tsv @@ to_tsquery('simple'::regconfig, $3))
          AND (CAST($4 AS text) IS NULL OR tags @> ARRAY[lower(CAST($4 AS text))])
          AND (cardinality(CAST($5 AS bigint[])) = 0 OR folder_id = ANY($5))
          AND (NOT CAST($6 AS boolean) OR folder_id IS NULL)
          AND (CAST($7 AS text) IS NULL OR engine_media.rights_expires >= CAST($7 AS text)::date)
          AND (CAST($8 AS text) IS NULL OR engine_media.rights_expires <= CAST($8 AS text)::date)
          AND (NOT CAST($9 AS boolean) OR engine_media.rights_expires IS NULL)";
    MATCHING = "SELECT id FROM engine_media WHERE private = $1
          AND (CAST($2 AS text) IS NULL OR mime LIKE $2)
          AND (CAST($3 AS text) IS NULL OR tsv @@ to_tsquery('simple'::regconfig, $3))
          AND (CAST($4 AS text) IS NULL OR tags @> ARRAY[lower(CAST($4 AS text))])
          AND (cardinality(CAST($5 AS bigint[])) = 0 OR folder_id = ANY($5))
          AND (NOT CAST($6 AS boolean) OR folder_id IS NULL)
          AND (CAST($7 AS text) IS NULL OR engine_media.rights_expires >= CAST($7 AS text)::date)
          AND (CAST($8 AS text) IS NULL OR engine_media.rights_expires <= CAST($8 AS text)::date)
          AND (NOT CAST($9 AS boolean) OR engine_media.rights_expires IS NULL)
        ORDER BY id LIMIT $10 FOR UPDATE";
    // Files picked one by one, locked in the order MATCHING takes.
    PICKED = "SELECT id FROM engine_media WHERE id = ANY($1) AND NOT private ORDER BY id FOR UPDATE";
    BULK_MOVE = "UPDATE engine_media SET folder_id = $2, version = version + 1, updated_at = $3
        WHERE id = ANY($1) AND folder_id IS DISTINCT FROM $2";
    // Files that have the tag, or no room for it, stay as they are.
    BULK_TAG = "UPDATE engine_media
        SET keywords = CASE WHEN tags = '{}' THEN $2 ELSE keywords || ', ' || $2 END,
            version = version + 1, updated_at = $3
        WHERE id = ANY($1) AND NOT tags @> ARRAY[lower(CAST($2 AS text))]
          AND length(keywords) + length($2) + 2 <= 500";
    BULK_UNTAG = "UPDATE engine_media
        SET keywords = COALESCE((SELECT string_agg(btrim(k), ', ' ORDER BY n)
                FROM regexp_split_to_table(keywords, ',') WITH ORDINALITY AS t (k, n)
                WHERE lower(btrim(k)) <> lower(CAST($2 AS text)) AND btrim(k) <> ''), ''),
            version = version + 1, updated_at = $3
        WHERE id = ANY($1) AND tags @> ARRAY[lower(CAST($2 AS text))]";
    // $2: whether the day changes, to $3 (null: no end); a null text stays.
    BULK_RIGHTS = "UPDATE engine_media
        SET rights_expires = CASE WHEN $2 THEN CAST($3 AS text)::date ELSE rights_expires END,
            rights_note = COALESCE($4, rights_note), credit = COALESCE($5, credit),
            version = version + 1, updated_at = $6
        WHERE id = ANY($1)";
    FOLDERS = "SELECT id, parent_id, name FROM engine_media_folders ORDER BY lower(name), id";
    FOLDER_FILES = "SELECT folder_id, count(*) FROM engine_media
        WHERE folder_id IS NOT NULL GROUP BY folder_id";
    // One change of the tree at a time, so no two moves can make a circle.
    FOLDERS_LOCK = "SELECT pg_advisory_xact_lock(hashtextextended('engine_media_folders', 0))";
    FOLDER_ADD = "INSERT INTO engine_media_folders (parent_id, name, created_at, updated_at)
        VALUES ($1, $2, $3, $3) RETURNING id";
    FOLDER_SET = "UPDATE engine_media_folders SET parent_id = $2, name = $3, updated_at = $4 WHERE id = $1";
    FOLDER_EXISTS = "SELECT EXISTS (SELECT 1 FROM engine_media_folders WHERE id = $1)";
    FOLDER_HAS_FILES = "SELECT EXISTS (SELECT 1 FROM engine_media WHERE folder_id = $1)";
    FOLDER_DELETE = "DELETE FROM engine_media_folders WHERE id = $1";
    GET_LOCKED = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note,
            title, caption, credit, rights_note, to_char(rights_expires, 'YYYY-MM-DD') AS rights_expires,
            keywords, focal_x, focal_y, withdrawn_at, folder_id
        FROM engine_media WHERE id = $1 FOR UPDATE";
    // $1: [media] withdraw_expired, $2: today.
    RIGHTS_DUE = "SELECT id FROM engine_media
            WHERE $1 AND NOT private AND withdrawn_at IS NULL AND rights_expires < CAST($2 AS text)::date
        UNION ALL
        SELECT id FROM engine_media
            WHERE withdrawn_at IS NOT NULL
              AND NOT ($1 AND COALESCE(rights_expires < CAST($2 AS text)::date, false))";
    SET_WITHDRAWN = "UPDATE engine_media SET withdrawn_at = $2, updated_at = $3 WHERE id = $1";
    SET_DETAILS = "UPDATE engine_media SET alt = $3, title = $4, caption = $5, credit = $6,
            rights_note = $7, rights_expires = CAST($8 AS text)::date, keywords = $9,
            focal_x = $10, focal_y = $11, folder_id = $12, version = version + 1,
            updated_at = $13
        WHERE id = $1 AND version = $2 RETURNING version";
    CROP = "SELECT sizes FROM engine_media_crops WHERE media_id = $1 AND key = $2";
    CROPS = "SELECT ratio, key, sizes FROM engine_media_crops WHERE media_id = $1";
    // Shapes asked for by templates; the site's named ones have a max_width
    // or are few.
    CROP_COUNT = "SELECT count(DISTINCT ratio) FROM engine_media_crops
        WHERE media_id = $1 AND max_width = 0 AND ratio <> $2";
    CROP_INSERT = "INSERT INTO engine_media_crops
            (media_id, key, ratio, max_width, focal, sizes, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING";
    // Files changed since $1 are left for a later sweep.
    CROPS_OLD = "SELECT c.media_id, c.ratio, c.key, c.focal, c.sizes FROM engine_media_crops c
        JOIN engine_media m ON m.id = c.media_id
        WHERE m.updated_at < $1 AND c.ratio <> 'full'
          AND c.focal <> to_char(round(COALESCE(m.focal_x, 0.5) * 100), 'FM000')
                      || to_char(round(COALESCE(m.focal_y, 0.5) * 100), 'FM000')";
    CROP_DELETE = "DELETE FROM engine_media_crops WHERE media_id = $1 AND key = $2";
    USAGE_CLEAR = "DELETE FROM engine_media_usage
        WHERE content_type = $1 AND item_id = $2 AND staged = $3";
    USAGE_INSERT = "INSERT INTO engine_media_usage (content_type, item_id, media_id, field, staged)
        SELECT $1, u.item, u.media, u.field, $5
        FROM unnest($2::bigint[], $3::bigint[], $4::text[]) AS u (item, media, field)
        ON CONFLICT DO NOTHING";
    USAGE_STATE = "SELECT layout FROM engine_media_usage_state";
    // A rebuild holds the lock alone; saves that change uses share it. Both
    // until their transaction ends.
    USAGE_LOCK = "SELECT pg_advisory_xact_lock(hashtextextended('engine_media_usage', 0))";
    USAGE_SHARE = "SELECT pg_advisory_xact_lock_shared(hashtextextended('engine_media_usage', 0))";
    USAGE_EMPTY = "DELETE FROM engine_media_usage";
    USAGE_BUILT = "INSERT INTO engine_media_usage_state (layout) VALUES ($1)
        ON CONFLICT (one) DO UPDATE SET layout = EXCLUDED.layout, built_at = now()";
    USED_BY = "SELECT content_type, item_id, string_agg(DISTINCT field, ', ' ORDER BY field),
            bool_and(staged)
        FROM engine_media_usage WHERE media_id = $1
        GROUP BY content_type, item_id ORDER BY content_type, item_id DESC";
    VERSION = "SELECT version FROM engine_media WHERE id = $1";
    QUARANTINED = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note,
            title, caption, credit, rights_note, to_char(rights_expires, 'YYYY-MM-DD') AS rights_expires,
            keywords, focal_x, focal_y, withdrawn_at, folder_id
        FROM engine_media WHERE quarantine IS NOT NULL ORDER BY id DESC LIMIT $1";
    QUARANTINED_COUNT = "SELECT count(*) FROM engine_media WHERE quarantine IS NOT NULL";
    RELEASE = "UPDATE engine_media SET quarantine = NULL, cleared_by = $2, cleared_at = $3,
            version = version + 1, updated_at = $3
        WHERE id = $1 AND quarantine IS NOT NULL RETURNING version";
    DELETE = "DELETE FROM engine_media WHERE id = $1 AND version = $2";
}
