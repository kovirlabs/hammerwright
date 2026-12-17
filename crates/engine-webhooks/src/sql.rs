//! The delivery log's statements.

engine_db::statements! {
    // Seconds until an embargo on a content item ends (content/0005_holds);
    // null when it is not held.
    HELD_FOR = "SELECT ceil(extract(epoch FROM max(until) - now()))::bigint
        FROM engine_publish_holds WHERE item_type = $1 AND item_id = $2 AND until > now()";
    INSERT_DELIVERY = "INSERT INTO engine_webhook_deliveries (endpoint, event, event_id, body)
        VALUES ($1, $2, $3, $4) RETURNING id";
    DELIVERY = "SELECT endpoint, event, body, status FROM engine_webhook_deliveries WHERE id = $1";
    DELIVERED = "UPDATE engine_webhook_deliveries SET status = 'delivered',
            attempts = attempts + 1, last_status = $2, last_error = NULL,
            last_attempt_at = now(), delivered_at = now()
        WHERE id = $1";
    ATTEMPT_FAILED = "UPDATE engine_webhook_deliveries SET attempts = attempts + 1,
            last_status = $2, last_error = $3, last_attempt_at = now(),
            status = CASE WHEN $4 THEN 'failed' ELSE status END
        WHERE id = $1";
    COUNT_DELIVERIES = "SELECT count(*) FROM engine_webhook_deliveries
        WHERE ($1::text IS NULL OR endpoint = $1) AND ($2::text IS NULL OR status = $2)";
    DELIVERIES = "SELECT id, endpoint, event, event_id, status, attempts, last_status, last_error,
            created_at, last_attempt_at, delivered_at
        FROM engine_webhook_deliveries
        WHERE ($1::text IS NULL OR endpoint = $1) AND ($2::text IS NULL OR status = $2)
        ORDER BY id DESC LIMIT $3 OFFSET $4";
    // The deliveries of dead delivery jobs ($1: their ids), open again.
    REOPEN = "UPDATE engine_webhook_deliveries SET status = 'pending'
        WHERE status = 'failed' AND id IN (
            SELECT (payload->>'delivery')::bigint FROM engine_jobs
            WHERE id = ANY($1) AND kind = 'engine.webhook' AND status = 'dead')";
    PRUNE = "DELETE FROM engine_webhook_deliveries
        WHERE created_at < now() - make_interval(days => $1::int) AND status <> 'pending'";
}
