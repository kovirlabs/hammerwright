-- A one-time code from the host shell (`engine user role-code`) as a
-- single administrator's second credential (R15). It lives on the waiting
-- request, so it is bound to who asked, the account changed and the exact
-- roles: a newer request clears it, and applying or withdrawing the change
-- deletes it. Only its SHA-256 is kept. The request role needs no new
-- grant (it has row rights on the table).
ALTER TABLE engine_role_requests
    ADD COLUMN host_code_hash bytea,
    ADD COLUMN host_code_expires_at timestamptz,
    ADD CONSTRAINT engine_role_requests_host_code
        CHECK ((host_code_hash IS NULL) = (host_code_expires_at IS NULL));
