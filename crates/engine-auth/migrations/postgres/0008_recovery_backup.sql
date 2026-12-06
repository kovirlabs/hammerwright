-- A confirmed backup for administrators (DECISIONS.md D008): a recovery
-- code set counts once its owner typed one code back (`confirmed_at`).
-- A new set waits (`pending`) beside the old one, which keeps working
-- for sign-in, until one of its codes is typed back; only then does it
-- replace the old set. Existing sets are live and not yet confirmed.
ALTER TABLE engine_recovery_codes
    ADD COLUMN pending boolean NOT NULL DEFAULT false,
    ADD COLUMN confirmed_at timestamptz;
