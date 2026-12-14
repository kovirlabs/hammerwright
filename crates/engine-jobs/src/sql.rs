//! The `jobs` feature's statements: PostgreSQL only (the spec keeps jobs on
//! Postgres for `FOR UPDATE SKIP LOCKED` and `LISTEN/NOTIFY`).

engine_db::statements! {
    NEXT_DUE = "SELECT extract(epoch FROM least(
                (SELECT min(next_run_at) FROM engine_job_schedules WHERE kind = ANY($1)),
                (SELECT min(run_at) FROM engine_jobs
                  WHERE status = 'queued' AND kind = ANY($1))))::bigint";
    JOB = "SELECT id, kind, status, attempts, max_attempts, run_at, locked_by,
                last_error, created_at, finished_at, payload
            FROM engine_jobs WHERE id = $1";
    LIST = "SELECT id, kind, status, attempts, max_attempts, run_at, locked_by,
                last_error, created_at, finished_at, payload
            FROM engine_jobs WHERE ($1::text IS NULL OR status = $1)
            ORDER BY id DESC LIMIT $2 OFFSET $3";
    COUNTS = "SELECT status, count(*) FROM engine_jobs GROUP BY status ORDER BY status";
    RETRY = "UPDATE engine_jobs SET status = 'queued', attempts = 0, run_at = now(),
            finished_at = NULL
            WHERE status = 'dead' AND id = ANY($1)";
    DELETE = "DELETE FROM engine_jobs WHERE status <> 'running' AND id = ANY($1)";
    // Everything matching a status filter ($1, NULL: every job): per kind
    // and in total (the row whose kind is NULL), with a stamp of the ids.
    // The `APPLY_` statements lock the same set, and act only if its stamp
    // is still $2 (what the administrator confirmed).
    MATCH_RETRY = "SELECT kind, count(*),
                coalesce(md5(string_agg(id::text, ',' ORDER BY id)), '')
            FROM engine_jobs WHERE status = 'dead' AND ($1::text IS NULL OR status = $1)
            GROUP BY GROUPING SETS ((kind), ()) ORDER BY kind NULLS FIRST";
    MATCH_DELETE = "SELECT kind, count(*),
                coalesce(md5(string_agg(id::text, ',' ORDER BY id)), '')
            FROM engine_jobs WHERE status <> 'running' AND ($1::text IS NULL OR status = $1)
            GROUP BY GROUPING SETS ((kind), ()) ORDER BY kind NULLS FIRST";
    APPLY_RETRY = "WITH m AS (SELECT id FROM engine_jobs
                    WHERE status = 'dead' AND ($1::text IS NULL OR status = $1) FOR UPDATE),
                s AS (SELECT coalesce(md5(string_agg(id::text, ',' ORDER BY id)), '') = $2 AS ok
                    FROM m),
                u AS (UPDATE engine_jobs SET status = 'queued', attempts = 0, run_at = now(),
                        finished_at = NULL
                    WHERE id IN (SELECT id FROM m) AND (SELECT ok FROM s) RETURNING 1)
            SELECT (SELECT ok FROM s), (SELECT count(*) FROM u)";
    APPLY_DELETE = "WITH m AS (SELECT id FROM engine_jobs
                    WHERE status <> 'running' AND ($1::text IS NULL OR status = $1) FOR UPDATE),
                s AS (SELECT coalesce(md5(string_agg(id::text, ',' ORDER BY id)), '') = $2 AS ok
                    FROM m),
                d AS (DELETE FROM engine_jobs
                    WHERE id IN (SELECT id FROM m) AND (SELECT ok FROM s) RETURNING 1)
            SELECT (SELECT ok FROM s), (SELECT count(*) FROM d)";
    PRUNE = "DELETE FROM engine_jobs
            WHERE (status = 'done' AND finished_at < now() - make_interval(secs => $1))
               OR (status = 'dead' AND finished_at < now() - make_interval(secs => $2))";
    ENQUEUE = "INSERT INTO engine_jobs (kind, payload, max_attempts, run_at)
            VALUES ($1, $2, $3, now() + make_interval(secs => $4)) RETURNING id";
    // `Jobs::enqueue_once`: make the kind's row, lock it, read its job.
    ONCE_ENSURE = "INSERT INTO engine_job_once (kind) VALUES ($1) ON CONFLICT DO NOTHING";
    ONCE_LOCK = "SELECT j.status,
                extract(epoch FROM now() - o.queued_at)::float8
            FROM engine_job_once o LEFT JOIN engine_jobs j ON j.id = o.job_id
            WHERE o.kind = $1 FOR UPDATE OF o";
    // One kind's dead jobs (the Site maintenance page's retry, D039): how
    // many, a stamp of their ids and the newest id; then their ids up to it.
    DEAD_KIND = "SELECT count(*), coalesce(md5(string_agg(id::text, ',' ORDER BY id)), ''),
                coalesce(max(id), 0)
            FROM engine_jobs WHERE status = 'dead' AND kind = $1";
    DEAD_IDS = "SELECT id FROM engine_jobs WHERE status = 'dead' AND kind = $1 AND id <= $2
            ORDER BY id";
    ONCE_SUMMARY = "UPDATE engine_job_once SET ok_at = now(), ok_summary = $2 WHERE kind = $1";
    ONCE_SET = "UPDATE engine_job_once SET job_id = $2, queued_at = now(), queued_by = $3
            WHERE kind = $1";
    ONCE_STATES = "SELECT o.kind, o.job_id, o.queued_at, o.queued_by, j.status, j.last_error,
                j.finished_at, o.ok_at, o.ok_summary
            FROM engine_job_once o LEFT JOIN engine_jobs j ON j.id = o.job_id
            WHERE o.kind = ANY($1) AND o.job_id IS NOT NULL";
    MERGE_QUEUED = "WITH t AS (
                SELECT id FROM engine_jobs
                WHERE kind = $1 AND status = 'queued' AND attempts = 0
                ORDER BY id LIMIT 1
                FOR UPDATE SKIP LOCKED)
            UPDATE engine_jobs j SET payload = jsonb_set(j.payload, ARRAY[$2::text], (
                SELECT coalesce(jsonb_agg(DISTINCT e), '[]'::jsonb)
                FROM jsonb_array_elements(
                    CASE WHEN jsonb_typeof(j.payload -> $2::text) = 'array'
                         THEN j.payload -> $2::text ELSE '[]'::jsonb END || $3::jsonb) e))
            FROM t WHERE j.id = t.id
            RETURNING j.id";
    CLAIM = "UPDATE engine_jobs SET status = 'running', attempts = attempts + 1,
                locked_by = $1, locked_until = now() + make_interval(secs => $2),
                started_at = now()
            WHERE id = (
                SELECT id FROM engine_jobs
                WHERE status = 'queued' AND run_at <= now() AND kind = ANY($3)
                ORDER BY run_at, id
                LIMIT 1
                FOR UPDATE SKIP LOCKED)
            RETURNING id, kind, payload, attempts, max_attempts";
    HEARTBEAT = "UPDATE engine_jobs SET locked_until = now() + make_interval(secs => $3)
            WHERE id = $1 AND locked_by = $2 AND status = 'running'";
    FINISH = "UPDATE engine_jobs SET status = 'done', finished_at = now(), locked_by = NULL,
                locked_until = NULL, last_error = NULL,
                payload = CASE WHEN $3 THEN '{}'::jsonb ELSE payload END
            WHERE id = $1 AND locked_by = $2 AND status = 'running'";
    FAIL = "UPDATE engine_jobs SET
                status = CASE WHEN attempts >= max_attempts THEN 'dead' ELSE 'queued' END,
                finished_at = CASE WHEN attempts >= max_attempts THEN now() END,
                run_at = now() + make_interval(secs => $3),
                last_error = $4, locked_by = NULL, locked_until = NULL
            WHERE id = $1 AND locked_by = $2 AND status = 'running'";
    REAP = "UPDATE engine_jobs SET
                status = CASE WHEN attempts >= max_attempts THEN 'dead' ELSE 'queued' END,
                finished_at = CASE WHEN attempts >= max_attempts THEN now() END,
                run_at = now() + make_interval(secs => least($1 * power(2, greatest(attempts - 1, 0)), $2)),
                last_error = 'the worker running it stopped before finishing (lease expired; worker '
                             || coalesce(locked_by, '?') || ')',
                locked_by = NULL, locked_until = NULL
            WHERE status = 'running' AND locked_until < now()
            RETURNING id, status";
    RELEASE = "UPDATE engine_jobs SET status = 'queued', attempts = greatest(attempts - 1, 0),
                run_at = now(), locked_by = NULL, locked_until = NULL
            WHERE id = $1 AND locked_by = $2 AND status = 'running'";
    DROP_SCHEDULES = "DELETE FROM engine_job_schedules WHERE NOT (name = ANY($1))";
    UPSERT_SCHEDULE = "INSERT INTO engine_job_schedules (name, kind, payload, every_seconds, next_run_at)
            VALUES ($1, $2, $3, $4, now() + make_interval(secs => $4::int4::float8))
            ON CONFLICT (name) DO UPDATE SET kind = EXCLUDED.kind, payload = EXCLUDED.payload,
                every_seconds = EXCLUDED.every_seconds,
                next_run_at = CASE WHEN engine_job_schedules.every_seconds = EXCLUDED.every_seconds
                                   THEN engine_job_schedules.next_run_at
                                   ELSE EXCLUDED.next_run_at END";
    DUE_SCHEDULES = "UPDATE engine_job_schedules s SET last_run_at = now(),
                next_run_at = now() + make_interval(secs => s.every_seconds::float8)
            WHERE s.name IN (SELECT name FROM engine_job_schedules
                             WHERE next_run_at <= now() FOR UPDATE SKIP LOCKED)
            RETURNING s.name, s.kind, s.payload";
}
