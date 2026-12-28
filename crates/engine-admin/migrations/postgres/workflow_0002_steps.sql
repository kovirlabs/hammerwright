-- Wrought `workflow` feature, v1.2: configurable multi-step approvals.
--
-- Expand-only (the expand/contract rule, `engine migrate lint`): new tables,
-- new nullable or defaulted columns and a wider CHECK, so the previous
-- release keeps running against this schema during a rolling deploy.
--
-- Cell-local workflow state, not federated site data (D040).

-- A definition per content type and optional section: '' is the whole
-- type, 'path:<prefix>' items whose slug path starts with the prefix,
-- 'term:<slug>' items tagged with that term. The most specific match wins
-- (a section over the whole type); an item no definition matches keeps the
-- one-step draft -> review -> published.
CREATE TABLE engine_workflow_def (
    id bigserial PRIMARY KEY,
    item_type text NOT NULL CHECK (length(item_type) BETWEEN 1 AND 64),
    section text NOT NULL DEFAULT '' CHECK (length(section) <= 200),
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (item_type, section)
);

-- Its ordered steps. Each names a role that does content work (editor or a
-- role made in the admin; never developer, admin or super_admin, which hold
-- no content rights, D039) or one user, how many different people must
-- approve it (quorum) and how long it may take.
CREATE TABLE engine_workflow_step (
    def_id bigint NOT NULL REFERENCES engine_workflow_def (id) ON DELETE CASCADE,
    position int NOT NULL CHECK (position BETWEEN 1 AND 20),
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    role text CHECK (role ~ '^[a-z][a-z0-9_]{0,39}$'
        AND role NOT IN ('developer', 'admin', 'super_admin')),
    user_id bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    quorum int NOT NULL DEFAULT 1 CHECK (quorum BETWEEN 1 AND 20),
    due_hours int NOT NULL DEFAULT 72 CHECK (due_hours BETWEEN 1 AND 8760),
    PRIMARY KEY (def_id, position),
    CHECK (role IS NULL OR user_id IS NULL)
);

-- Per item in review: its definition and current step, who it is assigned
-- to, when the step is due, and whether the due-soon and overdue notices
-- for this step went out (reset on every step change). `title` is the
-- item's title when it entered the step, for notices sent by the job.
ALTER TABLE engine_workflow
    ADD COLUMN def_id bigint REFERENCES engine_workflow_def (id) ON DELETE SET NULL,
    ADD COLUMN step int,
    ADD COLUMN assignee bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    ADD COLUMN due_at timestamptz,
    ADD COLUMN title text NOT NULL DEFAULT '',
    ADD COLUMN due_soon_sent boolean NOT NULL DEFAULT false,
    ADD COLUMN overdue_sent boolean NOT NULL DEFAULT false;
CREATE INDEX engine_workflow_due ON engine_workflow (due_at) WHERE due_at IS NOT NULL;
CREATE INDEX engine_workflow_assignee ON engine_workflow (assignee) WHERE assignee IS NOT NULL;

-- The approvals given at the current step (cleared when it changes).
CREATE TABLE engine_workflow_approval (
    item_type text NOT NULL,
    item_id bigint NOT NULL,
    step int NOT NULL,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (item_type, item_id, step, user_id)
);

-- Threaded comments on an item; kept after it is published.
CREATE TABLE engine_workflow_comment (
    id bigserial PRIMARY KEY,
    item_type text NOT NULL,
    item_id bigint NOT NULL,
    parent_id bigint REFERENCES engine_workflow_comment (id) ON DELETE CASCADE,
    user_id bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    body text NOT NULL CHECK (length(body) BETWEEN 1 AND 4000),
    at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX engine_workflow_comment_item ON engine_workflow_comment (item_type, item_id, id);

-- The new actions in the history.
ALTER TABLE engine_workflow_log DROP CONSTRAINT engine_workflow_log_action_check;
ALTER TABLE engine_workflow_log ADD CONSTRAINT engine_workflow_log_action_check
    CHECK (action IN ('submit', 'approve', 'reject', 'withdraw',
        'approve-step', 'reassign', 'comment'));
-- migrate:down
-- The log keeps its rows: the narrower check holds for new ones only.
ALTER TABLE engine_workflow_log DROP CONSTRAINT engine_workflow_log_action_check;
ALTER TABLE engine_workflow_log ADD CONSTRAINT engine_workflow_log_action_check
    CHECK (action IN ('submit', 'approve', 'reject', 'withdraw')) NOT VALID;
DROP TABLE engine_workflow_comment;
DROP TABLE engine_workflow_approval;
ALTER TABLE engine_workflow
    DROP COLUMN overdue_sent,
    DROP COLUMN due_soon_sent,
    DROP COLUMN title,
    DROP COLUMN due_at,
    DROP COLUMN assignee,
    DROP COLUMN step,
    DROP COLUMN def_id;
DROP TABLE engine_workflow_step;
DROP TABLE engine_workflow_def;
