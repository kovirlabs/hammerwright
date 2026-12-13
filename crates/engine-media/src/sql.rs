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
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note
        FROM engine_media WHERE id = $1";
    LIST = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note
        FROM engine_media WHERE private = $1 AND (CAST($2 AS TEXT) IS NULL OR mime LIKE $2)
        ORDER BY id DESC LIMIT $3 OFFSET $4";
    COUNT = "SELECT count(*) FROM engine_media WHERE private = $1 AND (CAST($2 AS TEXT) IS NULL OR mime LIKE $2)";
    SET_ALT = "UPDATE engine_media SET alt = $3, version = version + 1, updated_at = $4
        WHERE id = $1 AND version = $2 RETURNING version";
    VERSION = "SELECT version FROM engine_media WHERE id = $1";
    QUARANTINED = "SELECT id, name, ext, mime, original_name, bytes, width, height, variants, sha256,
            alt, private, uploaded_by, version, created_at, updated_at, quarantine, scan_note
        FROM engine_media WHERE quarantine IS NOT NULL ORDER BY id DESC LIMIT $1";
    QUARANTINED_COUNT = "SELECT count(*) FROM engine_media WHERE quarantine IS NOT NULL";
    RELEASE = "UPDATE engine_media SET quarantine = NULL, cleared_by = $2, cleared_at = $3,
            version = version + 1, updated_at = $3
        WHERE id = $1 AND quarantine IS NOT NULL RETURNING version";
    DELETE = "DELETE FROM engine_media WHERE id = $1 AND version = $2";
}
