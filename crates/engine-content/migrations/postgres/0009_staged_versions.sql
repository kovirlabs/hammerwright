-- One version number says which draft a save is about (spec v1.2, D053):
-- the versions of staged drafts start above every version a live row can
-- reach, so a version read from one never matches the other, and a save
-- based on the live page cannot replace a draft staged since (nor the
-- other way round).
--
-- Drafts staged before this get a new version: an approval of one asks
-- again, as after any other change.
ALTER SEQUENCE engine_staged_drafts_version_seq START WITH 1000000001 RESTART;
UPDATE engine_staged_drafts
    SET version = nextval('engine_staged_drafts_version_seq');

-- migrate:down
ALTER SEQUENCE engine_staged_drafts_version_seq START WITH 1;
