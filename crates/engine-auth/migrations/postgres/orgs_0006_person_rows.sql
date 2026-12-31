-- migrate:target users
-- Privacy tooling (docs: "Privacy"): the invitations sent to one person, in
-- whatever organisation, for the export and the erasure of what is held
-- about them. Like the organisation and the account, the person is a
-- setting of the transaction: their addresses and the hex hashes of them,
-- one per line. Without it these policies show nothing.
CREATE FUNCTION engine_person_keys() RETURNS text[]
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT string_to_array(
        nullif(current_setting('hammerwright.person', true), ''), E'\n') $$;
CREATE POLICY engine_org_invitations_person_read ON engine_org_invitations FOR SELECT
    USING (email = ANY (engine_person_keys())
        OR encode(email_index, 'hex') = ANY (engine_person_keys()));
CREATE POLICY engine_org_invitations_person_erase ON engine_org_invitations FOR DELETE
    USING (email = ANY (engine_person_keys())
        OR encode(email_index, 'hex') = ANY (engine_person_keys()));
-- migrate:down
DROP POLICY engine_org_invitations_person_erase ON engine_org_invitations;
DROP POLICY engine_org_invitations_person_read ON engine_org_invitations;
DROP FUNCTION engine_person_keys();
