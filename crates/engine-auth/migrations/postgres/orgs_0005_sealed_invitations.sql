-- migrate:target users
-- Invited addresses, sealed like the accounts' (auth/0015): there may be no
-- account, so the index key's own sealing key seals them. `email` is empty
-- once the site's accounts are moved.
ALTER TABLE engine_org_invitations ALTER COLUMN email DROP NOT NULL;
ALTER TABLE engine_org_invitations ADD COLUMN email_sealed text;
ALTER TABLE engine_org_invitations ADD COLUMN email_index bytea;
ALTER TABLE engine_org_invitations ADD COLUMN index_key bigint REFERENCES engine_index_keys (id);
CREATE UNIQUE INDEX engine_org_invitations_open_index
    ON engine_org_invitations (org_id, email_index) WHERE accepted_at IS NULL;
CREATE INDEX engine_org_invitations_key ON engine_org_invitations (index_key);

CREATE FUNCTION engine_org_invitations_sealing() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
DECLARE
    moved boolean;
BEGIN
    IF NEW.email IS NULL THEN
        RETURN NEW;
    END IF;
    SELECT s.sealed INTO moved FROM engine_account_sealing s FOR SHARE;
    IF moved THEN
        IF NEW.email_sealed IS NULL THEN
            RAISE EXCEPTION 'account addresses are sealed: this engine is too old, or has no key'
                USING ERRCODE = 'HWA02';
        END IF;
        NEW.email := NULL;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER engine_org_invitations_sealing BEFORE INSERT OR UPDATE OF email
    ON engine_org_invitations
    FOR EACH ROW EXECUTE FUNCTION engine_org_invitations_sealing();
-- migrate:down
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM engine_org_invitations WHERE email IS NULL) THEN
        RAISE EXCEPTION 'account addresses are sealed: run `engine keys move-accounts --back` first';
    END IF;
END
$$;
DROP TRIGGER engine_org_invitations_sealing ON engine_org_invitations;
DROP FUNCTION engine_org_invitations_sealing();
DROP INDEX engine_org_invitations_key;
DROP INDEX engine_org_invitations_open_index;
ALTER TABLE engine_org_invitations DROP COLUMN index_key;
ALTER TABLE engine_org_invitations DROP COLUMN email_index;
ALTER TABLE engine_org_invitations DROP COLUMN email_sealed;
ALTER TABLE engine_org_invitations ALTER COLUMN email SET NOT NULL;
