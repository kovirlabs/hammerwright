-- migrate:target users
-- What a role asks of its accounts' sign-ins and sessions. It sits on the
-- role, which every signed-in request reads. NULL: the host's own limit
-- ([auth] session_hours, idle_minutes) or no limit on the number.
ALTER TABLE engine_roles
    ADD COLUMN second_factor boolean NOT NULL DEFAULT false,
    ADD COLUMN session_minutes integer CHECK (session_minutes BETWEEN 15 AND 43200),
    ADD COLUMN idle_minutes integer CHECK (idle_minutes BETWEEN 5 AND 43200),
    ADD COLUMN max_sessions integer CHECK (max_sessions BETWEEN 1 AND 50),
    -- Privileged roles have a stricter rule of their own (D056).
    ADD CONSTRAINT engine_roles_second_factor_content
        CHECK (NOT second_factor OR privilege IS NULL);
-- migrate:down
ALTER TABLE engine_roles
    DROP CONSTRAINT engine_roles_second_factor_content,
    DROP COLUMN second_factor,
    DROP COLUMN session_minutes,
    DROP COLUMN idle_minutes,
    DROP COLUMN max_sessions;
