-- The audit log (engine-lifecycle): one row per change to content items,
-- app models, revisions restored. Written in the transaction of the change
-- it records. Append-only: rows are never updated, and only the retention
-- prune (`engine audit prune`, the hourly cleanup job) deletes, inside a
-- transaction that sets `engine.audit_prune`.
CREATE TABLE engine_audit (
    id bigserial PRIMARY KEY,
    at timestamptz NOT NULL DEFAULT now(),
    -- admin, api, console, cli, app, job, system
    actor_kind text NOT NULL,
    -- an account's email, a token's owner, a job's kind...
    actor text,
    request_id text,
    -- create, update, delete, publish, unpublish
    action text NOT NULL,
    -- content, model
    source text NOT NULL,
    object_type text NOT NULL,
    object_id text NOT NULL,
    -- {"field": {"from": .., "to": ..}} of the fields that changed,
    -- secrets redacted.
    changes jsonb NOT NULL DEFAULT '{}'::jsonb,
    note text
);
CREATE INDEX engine_audit_object ON engine_audit (object_type, object_id, id DESC);
CREATE INDEX engine_audit_at ON engine_audit (at);
CREATE INDEX engine_audit_actor ON engine_audit (actor, id DESC);

CREATE FUNCTION engine_audit_append_only() RETURNS trigger AS $$
BEGIN
    IF TG_OP = 'DELETE' AND current_setting('engine.audit_prune', true) = 'on' THEN
        RETURN OLD;
    END IF;
    RAISE EXCEPTION 'engine_audit is append-only (% refused)', TG_OP;
END
$$ LANGUAGE plpgsql;

CREATE TRIGGER engine_audit_append_only
    BEFORE UPDATE OR DELETE ON engine_audit
    FOR EACH ROW EXECUTE FUNCTION engine_audit_append_only();
CREATE TRIGGER engine_audit_no_truncate
    BEFORE TRUNCATE ON engine_audit
    FOR EACH STATEMENT EXECUTE FUNCTION engine_audit_append_only();
