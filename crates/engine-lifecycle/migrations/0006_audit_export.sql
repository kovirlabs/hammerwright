-- The audit log's push to a collector (`[audit.export]`): one row, how far
-- the collector has confirmed, the sender's lease, the backoff, and the
-- entries retention removed before they were sent (a gap).
CREATE TABLE engine_audit_export (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    -- Every entry up to this id was answered with a 2xx (or is a recorded
    -- gap).
    cursor bigint NOT NULL DEFAULT 0,
    sent_at timestamptz,
    -- One sender at a time, so deliveries stay in order.
    lease text,
    lease_until timestamptz,
    failures integer NOT NULL DEFAULT 0,
    retry_at timestamptz,
    last_error text,
    last_error_at timestamptz,
    -- The last gap, and how many entries were ever lost to one.
    gap_from bigint,
    gap_to bigint,
    gap_at timestamptz,
    gap_entries bigint NOT NULL DEFAULT 0
);
-- migrate:down
DROP TABLE engine_audit_export;
