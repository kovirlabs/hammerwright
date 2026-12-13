-- Federation-ready records (D004): form entries become records, never
-- published. Entries are not edited, so their clock starts at their
-- submission.
SELECT engine_records_adopt('engine_form_submissions', 'created_at', 'created_at', NULL, false);

-- migrate:down
SELECT engine_records_drop('engine_form_submissions');
