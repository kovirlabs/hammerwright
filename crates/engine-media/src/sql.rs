//! The `media` feature's statements (see `engine_db::sql`).

engine_db::statements! {
    INSERT = "INSERT INTO engine_media
            (name, ext, mime, original_name, bytes, width, height, variants, sha256, alt,
             private, uploaded_by, created_at, updated_at, quarantine, scan_note, upload_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13, $14, $15, $16)
        ON CONFLICT (upload_id) WHERE upload_id IS NOT NULL DO NOTHING
        RETURNING id";
    BY_UPLOAD_ID = "SELECT id FROM engine_media WHERE upload_id = $1";
    PRESENT = "SELECT id FROM engine_media WHERE id = ANY($1)";
    GET = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note,
            title, caption, credit, rights_note, to_char(rights_expires, 'YYYY-MM-DD') AS rights_expires,
            keywords, focal_x, focal_y, withdrawn_at
        FROM engine_media WHERE id = $1";
    LIST = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note,
            title, caption, credit, rights_note, to_char(rights_expires, 'YYYY-MM-DD') AS rights_expires,
            keywords, focal_x, focal_y, withdrawn_at
        FROM engine_media WHERE private = $1 AND (CAST($2 AS TEXT) IS NULL OR mime LIKE $2)
        ORDER BY id DESC LIMIT $3 OFFSET $4";
    COUNT = "SELECT count(*) FROM engine_media WHERE private = $1 AND (CAST($2 AS TEXT) IS NULL OR mime LIKE $2)";
    GET_LOCKED = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note,
            title, caption, credit, rights_note, to_char(rights_expires, 'YYYY-MM-DD') AS rights_expires,
            keywords, focal_x, focal_y, withdrawn_at
        FROM engine_media WHERE id = $1 FOR UPDATE";
    // The picker's list and `?filter=expiring` read the partial index on
    // rights_expires; a date column compares with the bound day.
    EXPIRING = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note,
            title, caption, credit, rights_note, to_char(rights_expires, 'YYYY-MM-DD') AS rights_expires,
            keywords, focal_x, focal_y, withdrawn_at
        FROM engine_media WHERE NOT private AND engine_media.rights_expires <= CAST($1 AS text)::date
        ORDER BY engine_media.rights_expires, id LIMIT $2 OFFSET $3";
    EXPIRING_COUNT = "SELECT count(*) FROM engine_media
        WHERE NOT private AND rights_expires <= CAST($1 AS text)::date";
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
            focal_x = $10, focal_y = $11, version = version + 1, updated_at = $12
        WHERE id = $1 AND version = $2 RETURNING version";
    CROP = "SELECT sizes FROM engine_media_crops WHERE media_id = $1 AND ratio = $2 AND focal = $3";
    CROPS = "SELECT ratio, focal, sizes FROM engine_media_crops WHERE media_id = $1";
    CROP_COUNT = "SELECT count(DISTINCT ratio) FROM engine_media_crops WHERE media_id = $1 AND ratio <> $2";
    CROP_INSERT = "INSERT INTO engine_media_crops (media_id, ratio, focal, sizes, created_at)
        VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING";
    // Files changed since $1 are left for a later sweep.
    CROPS_OLD = "SELECT c.media_id, c.ratio, c.focal FROM engine_media_crops c
        JOIN engine_media m ON m.id = c.media_id
        WHERE m.updated_at < $1
          AND c.focal <> to_char(round(COALESCE(m.focal_x, 0.5) * 100), 'FM000')
                      || to_char(round(COALESCE(m.focal_y, 0.5) * 100), 'FM000')";
    CROP_DELETE = "DELETE FROM engine_media_crops WHERE media_id = $1 AND ratio = $2 AND focal = $3";
    USAGE_CLEAR = "DELETE FROM engine_media_usage WHERE content_type = $1 AND item_id = $2";
    USAGE_INSERT = "INSERT INTO engine_media_usage (content_type, item_id, media_id, field)
        SELECT $1, u.item, u.media, u.field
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
    USED_BY = "SELECT content_type, item_id, string_agg(field, ', ' ORDER BY field)
        FROM engine_media_usage WHERE media_id = $1
        GROUP BY content_type, item_id ORDER BY content_type, item_id DESC";
    VERSION = "SELECT version FROM engine_media WHERE id = $1";
    QUARANTINED = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note,
            title, caption, credit, rights_note, to_char(rights_expires, 'YYYY-MM-DD') AS rights_expires,
            keywords, focal_x, focal_y, withdrawn_at
        FROM engine_media WHERE quarantine IS NOT NULL ORDER BY id DESC LIMIT $1";
    QUARANTINED_COUNT = "SELECT count(*) FROM engine_media WHERE quarantine IS NOT NULL";
    RELEASE = "UPDATE engine_media SET quarantine = NULL, cleared_by = $2, cleared_at = $3,
            version = version + 1, updated_at = $3
        WHERE id = $1 AND quarantine IS NOT NULL RETURNING version";
    DELETE = "DELETE FROM engine_media WHERE id = $1 AND version = $2";
}
