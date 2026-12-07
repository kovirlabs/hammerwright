//! The mail feature's statements (checked by the query catalogue test).

engine_db::statements! {
    /// `$1` address (lower-case): whether sending to it is suppressed.
    SUPPRESSED = "SELECT reason FROM engine_mail_suppressions WHERE address = $1";
    /// `$1` address, `$2` reason, `$3` detail, `$4` source. A later report
    /// counts as a hit; a complaint is never downgraded to a bounce.
    SUPPRESS = "INSERT INTO engine_mail_suppressions (address, reason, detail, source) \
        VALUES ($1, $2, $3, $4) \
        ON CONFLICT (address) DO UPDATE SET \
            reason = CASE WHEN engine_mail_suppressions.reason = 'complaint' \
                THEN 'complaint' ELSE EXCLUDED.reason END, \
            detail = EXCLUDED.detail, source = EXCLUDED.source, \
            hits = engine_mail_suppressions.hits + 1, updated_at = now()";
    /// `$1` address.
    UNSUPPRESS = "DELETE FROM engine_mail_suppressions WHERE address = $1";
    /// `$1` limit, `$2` offset: newest first.
    LIST_SUPPRESSIONS = "SELECT address, reason, detail, source, hits, created_at, updated_at \
        FROM engine_mail_suppressions ORDER BY updated_at DESC, address LIMIT $1 OFFSET $2";
    COUNT_SUPPRESSIONS = "SELECT count(*) FROM engine_mail_suppressions";
    /// Store a received message; nothing when the same message (recipient
    /// and Message-ID) is already stored.
    INSERT_INBOUND = "INSERT INTO engine_mail_inbound \
        (source, envelope_from, recipient, from_header, subject, message_id, size, route, \
         job_kind, attachments, raw) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
        ON CONFLICT (recipient, message_id) WHERE message_id <> '' DO NOTHING \
        RETURNING id";
    /// `$1` id, `$2` job id.
    SET_INBOUND_JOB = "UPDATE engine_mail_inbound SET job_id = $2 WHERE id = $1";
    /// `$1` id: the stored message (for its handler).
    GET_INBOUND = "SELECT id, received_at, source, envelope_from, recipient, from_header, \
        subject, message_id, size, route, job_kind, job_id, attachments, raw \
        FROM engine_mail_inbound WHERE id = $1";
}
