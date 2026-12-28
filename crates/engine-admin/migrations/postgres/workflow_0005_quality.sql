-- Wrought `workflow` feature, v1.2: quality checks before publish. A
-- definition sets each check's severity for its type and section:
-- `check=severity` pairs (`links=warn,headings=block`), only those that
-- differ from the defaults (broken internal links and missing alt text
-- block; headings, title, description and language warn). '' is all
-- defaults, so every existing definition keeps them.
--
-- Expand-only (`engine migrate lint`): one defaulted column, which the
-- previous release never reads.
ALTER TABLE engine_workflow_def
    ADD COLUMN quality text NOT NULL DEFAULT '' CHECK (length(quality) <= 400);

-- migrate:down
ALTER TABLE engine_workflow_def DROP COLUMN IF EXISTS quality;
