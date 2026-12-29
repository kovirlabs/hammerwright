//! The `organisations` feature's statements (see `engine_db::sql`). Times
//! are bound by the caller.

engine_db::statements! {
    INSERT_ORG = "INSERT INTO engine_organisations (name, created_by, created_at, updated_at)
        VALUES ($1, $2, $3, $3) RETURNING id";
    ORG = "SELECT id, name, handover_to, handover_until, created_at
        FROM engine_organisations WHERE id = $1";
    LOCK_ORG = "SELECT id, name, handover_to, handover_until, created_at
        FROM engine_organisations WHERE id = $1 FOR UPDATE";
    RENAME_ORG = "UPDATE engine_organisations SET name = $2, updated_at = $3 WHERE id = $1";
    ORGS_CREATED_BY = "SELECT count(*) FROM engine_organisations WHERE created_by = $1";
    ORGS_OF = "SELECT o.id, o.name, o.handover_to, o.handover_until, o.created_at, m.role
        FROM engine_org_members m JOIN engine_organisations o ON o.id = m.org_id
        WHERE m.user_id = $1 ORDER BY lower(o.name), o.id";
    SET_HANDOVER = "UPDATE engine_organisations SET handover_to = $2, handover_until = $3,
            updated_at = $4
        WHERE id = $1";

    // ----- members ---------------------------------------------------------------
    INSERT_MEMBER = "INSERT INTO engine_org_members (org_id, user_id, role, joined_at)
        VALUES ($1, $2, $3, $4) ON CONFLICT (org_id, user_id) DO NOTHING";
    MEMBER_ROLE = "SELECT role FROM engine_org_members WHERE org_id = $1 AND user_id = $2";
    MEMBERS = "SELECT m.user_id, m.role, m.joined_at FROM engine_org_members m
        WHERE m.org_id = $1 ORDER BY m.user_id";
    SET_MEMBER_ROLE = "UPDATE engine_org_members SET role = $3 WHERE org_id = $1 AND user_id = $2";
    DELETE_MEMBER = "DELETE FROM engine_org_members WHERE org_id = $1 AND user_id = $2";

    // ----- invitations -----------------------------------------------------------
    // An address: its hashes, and the plain one while there are any.
    DROP_OPEN_INVITATION = "DELETE FROM engine_org_invitations
        WHERE org_id = $1 AND (email_index = ANY($2) OR email = $3) AND accepted_at IS NULL";
    INSERT_INVITATION = "INSERT INTO engine_org_invitations
            (token_hash, org_id, email, role, invited_by, created_at, expires_at,
             email_sealed, email_index, index_key)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING id";
    OPEN_INVITATIONS = "SELECT id, token_hash, email, email_sealed, index_key, role, created_at,
            expires_at
        FROM engine_org_invitations
        WHERE org_id = $1 AND accepted_at IS NULL ORDER BY created_at DESC, id DESC";
    DELETE_INVITATION = "DELETE FROM engine_org_invitations
        WHERE org_id = $1 AND id = $2 AND accepted_at IS NULL";
    INVITATION_BY_TOKEN = "SELECT i.org_id, o.name, i.token_hash, i.email, i.email_sealed,
            i.index_key, i.role
        FROM engine_org_invitations i JOIN engine_organisations o ON o.id = i.org_id
        WHERE i.token_hash = $1 AND i.accepted_at IS NULL AND i.expires_at > $2";
    CLAIM_INVITATION = "UPDATE engine_org_invitations SET accepted_at = $2, accepted_by = $3
        WHERE token_hash = $1 AND accepted_at IS NULL AND expires_at > $2
            AND (email_index = ANY($4) OR email = $5)
        RETURNING org_id, role";
    PRUNE_INVITATIONS = "DELETE FROM engine_org_invitations
        WHERE org_id = $1 AND expires_at < $2 AND accepted_at IS NULL";

    // ----- moving (crate::sealing): one organisation's, under its key --------------
    ORGS_AFTER = "SELECT id FROM engine_organisations WHERE id > $1 ORDER BY id LIMIT $2";
    // Not sealed by the index key $2 yet, or ($3) still plain beside it.
    INVITATIONS_TO_SEAL = "SELECT id, token_hash, email, email_sealed, index_key
        FROM engine_org_invitations
        WHERE org_id = $1 AND (index_key IS DISTINCT FROM $2 OR ($3 AND email IS NOT NULL))
        ORDER BY id LIMIT $4 FOR UPDATE";
    STORE_INVITATION = "UPDATE engine_org_invitations SET email = $2, email_sealed = $3,
            email_index = $4, index_key = $5
        WHERE id = $1";
    SEALED_INVITATIONS = "SELECT id, token_hash, email, email_sealed, index_key
        FROM engine_org_invitations
        WHERE org_id = $1 AND email_sealed IS NOT NULL ORDER BY id LIMIT $2 FOR UPDATE";
}
