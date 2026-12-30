//! Groups and the roles they give (see `engine_db::sql`).

engine_db::statements! {
    // Whoever gives or takes a role by a group holds it shared, a change of
    // the mapping alone: neither works from what the other is changing. Taken
    // before any account's row.
    HOLD_MAPPING = "SELECT pg_advisory_xact_lock_shared(hashtext('engine_group_roles'))::text";
    CHANGE_MAPPING = "SELECT pg_advisory_xact_lock(hashtext('engine_group_roles'))::text";
    MAPPINGS = "SELECT id, source, group_name, role, priority FROM engine_group_roles
        ORDER BY priority";
    INSERT_MAPPING = "INSERT INTO engine_group_roles (source, group_name, role, priority)
        VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING RETURNING id";
    DELETE_MAPPING = "DELETE FROM engine_group_roles WHERE id = $1
        RETURNING source, group_name, role, priority";
    MAPPED_NAMES = "SELECT group_name FROM engine_group_roles
        WHERE source = $1 AND group_name = ANY($2) ORDER BY group_name";
    NAMES_OF = "SELECT g.name FROM engine_group_members m
        JOIN engine_groups g ON g.id = m.group_id
        WHERE m.user_id = $1 AND g.source = $2 ORDER BY g.name";
    MEMBERS_NAMED = "SELECT m.user_id FROM engine_group_members m
        JOIN engine_groups g ON g.id = m.group_id
        WHERE g.source = $1 AND g.name = $2 ORDER BY m.user_id";
    ADD_GROUPS = "INSERT INTO engine_groups (source, name)
        SELECT $1, n FROM unnest($2::text[]) n ORDER BY n
        ON CONFLICT (source, name) DO NOTHING";
    LEAVE_OTHERS = "DELETE FROM engine_group_members m USING engine_groups g
        WHERE g.id = m.group_id AND m.user_id = $1 AND g.source = $2 AND g.name <> ALL($3)";
    JOIN_NAMED = "INSERT INTO engine_group_members (group_id, user_id)
        SELECT id, $1 FROM engine_groups WHERE source = $2 AND name = ANY($3)
        ON CONFLICT DO NOTHING";
    // What each account has and what its groups give: one row an account.
    DUE = "SELECT u.id,
            ARRAY(SELECT ur.role FROM engine_user_roles ur WHERE ur.user_id = u.id
                ORDER BY ur.role) AS roles,
            EXISTS (SELECT 1 FROM engine_user_roles ur JOIN engine_roles r ON r.name = ur.role
                WHERE ur.user_id = u.id AND (r.privilege IS NOT NULL OR r.is_admin)) AS protected,
            m.role AS was, w.role AS gives, w.group_name, w.source
        FROM engine_users u
        LEFT JOIN engine_mapped_roles m ON m.user_id = u.id
        LEFT JOIN LATERAL (
            SELECT gr.role, gr.group_name, gr.source
            FROM engine_group_members gm
            JOIN engine_groups g ON g.id = gm.group_id
            JOIN engine_group_roles gr ON gr.source = g.source AND gr.group_name = g.name
            JOIN engine_roles r ON r.name = gr.role
            WHERE gm.user_id = u.id AND r.privilege IS NULL AND NOT r.is_admin
            ORDER BY gr.priority LIMIT 1
        ) w ON true
        WHERE u.id = ANY($1) ORDER BY u.id";
    PROTECTED = "SELECT EXISTS (SELECT 1 FROM engine_user_roles ur
        JOIN engine_roles r ON r.name = ur.role
        WHERE ur.user_id = $1 AND (r.privilege IS NOT NULL OR r.is_admin))";
    CLEAR_ROLES = "DELETE FROM engine_user_roles WHERE user_id = ANY($1)";
    GIVE_ROLES = "INSERT INTO engine_user_roles (user_id, role)
        SELECT * FROM unnest($1::bigint[], $2::text[])";
    FORGET_MAPPED = "DELETE FROM engine_mapped_roles WHERE user_id = ANY($1)";
    REMEMBER_MAPPED = "INSERT INTO engine_mapped_roles (user_id, role)
        SELECT * FROM unnest($1::bigint[], $2::text[])
        ON CONFLICT (user_id) DO UPDATE SET role = EXCLUDED.role";
    AUDIT_MANY = "INSERT INTO engine_outbox (kind, body)
        SELECT 'audit', b::jsonb FROM unnest($1::text[]) b";
}
