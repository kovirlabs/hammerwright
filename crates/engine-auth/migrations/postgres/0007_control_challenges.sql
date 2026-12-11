-- Passkey challenges of the control room (DECISIONS.md, "The control
-- room"): `control` for its own door (no account until the passkey names
-- one) and `confirm` for a lever's re-check (bound to the operator's
-- account). Neither can be answered at the site's sign-in, nor the other
-- way round.
ALTER TABLE engine_passkey_challenges
    DROP CONSTRAINT engine_passkey_challenges_purpose_check;
ALTER TABLE engine_passkey_challenges
    ADD CONSTRAINT engine_passkey_challenges_purpose_check
    CHECK (purpose IN ('register', 'login', 'control', 'confirm'));
