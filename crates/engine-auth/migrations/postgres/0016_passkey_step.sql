-- migrate:target users
-- A provider sign-in to a privileged account also needs its passkey (D056).
-- `passkey`: the provider signed the account in, its passkey is still owed.
ALTER TABLE engine_sessions
    DROP CONSTRAINT engine_sessions_stage_check;
ALTER TABLE engine_sessions
    ADD CONSTRAINT engine_sessions_stage_check
    CHECK (stage IN ('full', 'totp', 'passkey'));
-- Whether a passkey, recovery code or setup link was used in this session.
-- A session without one never carries a privileged role, also when the role
-- is given later. False for the sessions there are now: how they began was
-- not recorded, so administrators and developers sign in once more.
ALTER TABLE engine_sessions
    ADD COLUMN proved boolean NOT NULL DEFAULT false;
-- `step`: the challenge of that step, answered nowhere else.
ALTER TABLE engine_passkey_challenges
    DROP CONSTRAINT engine_passkey_challenges_purpose_check;
ALTER TABLE engine_passkey_challenges
    ADD CONSTRAINT engine_passkey_challenges_purpose_check
    CHECK (purpose IN ('register', 'login', 'control', 'confirm', 'step'));
-- migrate:down
-- Half sessions end; so do full ones of a sign-in without a passkey, which
-- the release before would let carry a role given since.
DELETE FROM engine_sessions WHERE stage = 'passkey' OR (stage = 'full' AND NOT proved);
ALTER TABLE engine_sessions DROP COLUMN proved;
ALTER TABLE engine_sessions
    DROP CONSTRAINT engine_sessions_stage_check;
ALTER TABLE engine_sessions
    ADD CONSTRAINT engine_sessions_stage_check CHECK (stage IN ('full', 'totp'));
DELETE FROM engine_passkey_challenges WHERE purpose = 'step';
ALTER TABLE engine_passkey_challenges
    DROP CONSTRAINT engine_passkey_challenges_purpose_check;
ALTER TABLE engine_passkey_challenges
    ADD CONSTRAINT engine_passkey_challenges_purpose_check
    CHECK (purpose IN ('register', 'login', 'control', 'confirm'));
