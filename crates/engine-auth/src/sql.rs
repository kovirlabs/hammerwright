//! The `auth` and `roles` features' statements (see `engine_db::sql`).
//! Times are bound by the caller: `now` and cut-offs are computed in Rust.

engine_db::statements! {
    // ----- preferences (i18n) --------------------------------------------------
    PREFERENCES = "SELECT locale, time_zone FROM engine_users WHERE id = $1";
    SET_PREFERENCES = "UPDATE engine_users SET locale = $2, time_zone = $3 WHERE id = $1";
    // ----- accounts ------------------------------------------------------------
    // An address and a name are read plain or sealed, with the data key that
    // opens them (accounts::StoredPerson). Nothing sorts or searches by
    // them; an account is found by USER_ID_BY_EMAIL only.
    USER_BY_ID = "SELECT u.id, coalesce(u.email, u.email_sealed) AS email,
            CASE WHEN u.email IS NULL THEN coalesce(u.name_sealed, '') ELSE u.name END AS name,
            k.key_id, k.wrapped, u.active, u.totp_secret, u.version, u.created_at,
            u.last_login_at, u.email_verified_at,
            (SELECT count(*) FROM engine_passkeys p WHERE p.user_id = u.id) AS passkeys,
            (SELECT count(*) FROM engine_recovery_codes r WHERE r.user_id = u.id
                AND NOT r.pending AND r.confirmed_at IS NOT NULL AND r.used_at IS NULL)
                AS backup_codes
        FROM engine_users u LEFT JOIN engine_user_keys k ON k.user_id = u.id WHERE u.id = $1";
    PEOPLE = "SELECT u.id, coalesce(u.email, u.email_sealed) AS email,
            CASE WHEN u.email IS NULL THEN coalesce(u.name_sealed, '') ELSE u.name END AS name,
            k.key_id, k.wrapped
        FROM engine_users u LEFT JOIN engine_user_keys k ON k.user_id = u.id
        WHERE u.id = ANY($1)";
    // $1: the address's hashes, $2: the plain address while there are any.
    USER_ID_BY_EMAIL = "SELECT user_id FROM engine_user_index WHERE hash = ANY($1)
        UNION ALL SELECT id FROM engine_users WHERE email = $2 LIMIT 1";
    // A page of accounts in the order they were made.
    USERS_AFTER = "SELECT u.id, coalesce(u.email, u.email_sealed) AS email,
            CASE WHEN u.email IS NULL THEN coalesce(u.name_sealed, '') ELSE u.name END AS name,
            k.key_id, k.wrapped, u.active, u.totp_secret, u.version, u.created_at,
            u.last_login_at, u.email_verified_at,
            (SELECT count(*) FROM engine_passkeys p WHERE p.user_id = u.id) AS passkeys,
            (SELECT count(*) FROM engine_recovery_codes r WHERE r.user_id = u.id
                AND NOT r.pending AND r.confirmed_at IS NOT NULL AND r.used_at IS NULL)
                AS backup_codes
        FROM engine_users u LEFT JOIN engine_user_keys k ON k.user_id = u.id
        WHERE u.id > $1 ORDER BY u.id LIMIT $2";
    USERS_OF = "SELECT u.id, coalesce(u.email, u.email_sealed) AS email,
            CASE WHEN u.email IS NULL THEN coalesce(u.name_sealed, '') ELSE u.name END AS name,
            k.key_id, k.wrapped, u.active, u.totp_secret, u.version, u.created_at,
            u.last_login_at, u.email_verified_at,
            (SELECT count(*) FROM engine_passkeys p WHERE p.user_id = u.id) AS passkeys,
            (SELECT count(*) FROM engine_recovery_codes r WHERE r.user_id = u.id
                AND NOT r.pending AND r.confirmed_at IS NOT NULL AND r.used_at IS NULL)
                AS backup_codes
        FROM engine_users u LEFT JOIN engine_user_keys k ON k.user_id = u.id
        WHERE u.id = ANY($1) ORDER BY u.id";
    USER_COUNT = "SELECT count(*) FROM engine_users";
    ACTIVE_COUNT = "SELECT count(*) FROM engine_users WHERE active";
    NEXT_USER_ID = "SELECT nextval(pg_get_serial_sequence('engine_users', 'id'))";
    // The plain values are bound while the site isn't moved only.
    INSERT_USER = "INSERT INTO engine_users
            (id, email, name, email_sealed, name_sealed, password_hash, email_verified_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        ON CONFLICT DO NOTHING RETURNING id";
    INSERT_USER_KEY = "INSERT INTO engine_user_keys (user_id, key_id, wrapped, wrapped_at)
        VALUES ($1, $2, $3, $4)";
    // The index keys whose row was stored: not the current one means the
    // address is another account's. A key retired meanwhile is left out.
    INSERT_USER_INDEX = "INSERT INTO engine_user_index (hash, user_id, index_key)
        SELECT n.hash, $1, n.index_key
        FROM unnest($2::bytea[], $3::bigint[]) AS n(hash, index_key)
        JOIN engine_index_keys k ON k.id = n.index_key ORDER BY n.index_key
        ON CONFLICT DO NOTHING RETURNING index_key";
    DELETE_USER_INDEX = "DELETE FROM engine_user_index WHERE user_id = $1";
    // Returns whether it was active before.
    UPDATE_USER = "UPDATE engine_users SET active = COALESCE($3, active),
            version = version + 1, updated_at = $4
        WHERE id = $1 AND version = $2
        RETURNING (SELECT was.active FROM engine_users was WHERE was.id = $1)";
    SET_PERSON = "UPDATE engine_users SET email = $2, name = $3, email_sealed = $4,
            name_sealed = $5
        WHERE id = $1";
    USER_VERSION = "SELECT version FROM engine_users WHERE id = $1";
    DELETE_SESSIONS_OF = "DELETE FROM engine_sessions WHERE user_id = $1";
    DELETE_ALL_SESSIONS = "DELETE FROM engine_sessions";
    // What programs hold for an account: another crate's tables, and not in
    // every build (`crate::tokens`).
    TOKEN_TABLES = "SELECT to_regclass('engine_api_tokens') IS NOT NULL,
        to_regclass('engine_oauth_grants') IS NOT NULL";
    REVOKE_API_TOKENS = "UPDATE engine_api_tokens SET revoked_at = $2
        WHERE user_id = $1 AND revoked_at IS NULL";
    REVOKE_APP_GRANTS = "UPDATE engine_oauth_grants SET revoked_at = $2
        WHERE user_id = $1 AND revoked_at IS NULL";
    SET_PASSWORD = "UPDATE engine_users SET password_hash = $2, updated_at = $3 WHERE id = $1";
    DELETE_OTHER_SESSIONS = "DELETE FROM engine_sessions WHERE user_id = $1 AND token_hash <> $2";
    VOID_RESETS = "UPDATE engine_password_resets SET used_at = $2
        WHERE user_id = $1 AND used_at IS NULL";
    PASSWORD_HASH = "SELECT password_hash FROM engine_users WHERE id = $1";
    // ----- the outbox (outbox.rs) ----------------------------------------------
    INSERT_OUTBOX_AUDIT = "INSERT INTO engine_outbox (kind, body) VALUES ('audit', $1)";
    OUTBOX = "SELECT id, key::text, at, kind, body FROM engine_outbox
        WHERE id > $1 ORDER BY id LIMIT $2";
    DELETE_OUTBOX = "DELETE FROM engine_outbox WHERE id = ANY($1)";
    // In the site's database, like every statement on engine_object_grants.
    DELETE_ROLE_GRANTS = "DELETE FROM engine_object_grants WHERE role = $1 AND created_at <= $2";
    // ----- password policy -----------------------------------------------------
    PASSWORD_POLICY = "SELECT passwords, disclosure, changed_by, changed_at
        FROM engine_auth_policy WHERE id";
    SET_PASSWORD_POLICY = "UPDATE engine_auth_policy SET passwords = $1, disclosure = $2,
            changed_by = $3, changed_at = $4 WHERE id";

    // ----- rate limits -----------------------------------------------------------
    // Keys: signin::LimitKey (an address's are hashes).
    RECENT_EVENTS = "SELECT count(*) FROM engine_auth_events
        WHERE kind = $1 AND key = ANY($2) AND at > $3";
    INSERT_EVENT = "INSERT INTO engine_auth_events (kind, key, at) VALUES ($1, $2, $3)";
    PRUNE_EVENTS = "DELETE FROM engine_auth_events WHERE at < $1";
    CLEAR_EVENTS = "DELETE FROM engine_auth_events WHERE kind = $1 AND key = ANY($2)";

    // ----- sign-in -----------------------------------------------------------------
    LOGIN_ROW = "SELECT password_hash, active FROM engine_users WHERE id = $1";
    TOTP_ROW = "SELECT totp_secret, totp_last_step FROM engine_users WHERE id = $1";
    CLAIM_TOTP_STEP = "UPDATE engine_users SET totp_last_step = $2
        WHERE id = $1 AND (totp_last_step IS NULL OR totp_last_step < $2)";
    ENABLE_TOTP = "UPDATE engine_users SET totp_secret = $2, totp_last_step = $3,
            version = version + 1, updated_at = $4 WHERE id = $1";
    TOTP_SECRETS = "SELECT id, totp_secret FROM engine_users WHERE totp_secret IS NOT NULL";
    SEAL_TOTP = "UPDATE engine_users SET totp_secret = $2 WHERE id = $1 AND totp_secret = $3";
    DISABLE_TOTP = "UPDATE engine_users SET totp_secret = NULL, totp_last_step = NULL,
            version = version + 1, updated_at = $2
        WHERE id = $1 AND totp_secret IS NOT NULL";

    // ----- sessions ------------------------------------------------------------------
    INSERT_SESSION = "INSERT INTO engine_sessions
            (token_hash, user_id, csrf_token, stage, created_at, last_seen_at, expires_at, ip, user_agent,
             checked_at, proved, method, totp)
        VALUES ($1, $2, $3, $4, $5, $5, $6, $7, $8, $5, $9, $10, $11)";
    // The account's sessions past the newest $4 that count towards the limit.
    TRIM_SESSIONS = "DELETE FROM engine_sessions WHERE token_hash IN (
        SELECT token_hash FROM engine_sessions WHERE user_id = $1 AND stage = 'full'
            AND expires_at > $2 AND last_seen_at > $3
        ORDER BY created_at DESC, token_hash DESC OFFSET $4)";
    SESSION_TOTP = "UPDATE engine_sessions SET totp = true WHERE token_hash = $1";
    SESSIONS_OF = "SELECT token_hash, created_at, last_seen_at, ip, user_agent
        FROM engine_sessions WHERE user_id = $1 AND expires_at > $2 AND last_seen_at > $3
            AND stage = 'full'
        ORDER BY created_at DESC, token_hash DESC LIMIT 200";
    // $2: sessions::session_id.
    DELETE_SESSION_OF = "DELETE FROM engine_sessions
        WHERE user_id = $1 AND encode(substr(token_hash, 1, 8), 'hex') = $2";
    TOUCH_LOGIN = "UPDATE engine_users SET last_login_at = $2 WHERE id = $1";
    PRUNE_SESSIONS = "DELETE FROM engine_sessions WHERE expires_at < $1";
    // With the site's password switch, and when the account's newer sessions
    // were last seen: what a role's policy asks (sessions.rs), in one query.
    SESSION = "SELECT s.user_id, s.csrf_token, s.stage, (s.last_seen_at < $4) AS stale,
            s.checked_at, s.checked_with, s.proved, s.method, s.totp, s.created_at,
            s.last_seen_at, coalesce((SELECT passwords FROM engine_auth_policy WHERE id), false)
                AS passwords,
            ARRAY(SELECT extract(epoch FROM n.last_seen_at)::bigint FROM engine_sessions n
                WHERE n.user_id = s.user_id AND n.stage = 'full' AND n.expires_at > $2
                    AND n.last_seen_at > $3
                    AND (n.created_at, n.token_hash) > (s.created_at, s.token_hash)
                ORDER BY n.last_seen_at DESC LIMIT 50) AS newer
        FROM engine_sessions s JOIN engine_users u ON u.id = s.user_id
        WHERE s.token_hash = $1 AND s.expires_at > $2 AND u.active
          AND s.last_seen_at > $3";
    TOUCH_SESSION = "UPDATE engine_sessions SET last_seen_at = $2 WHERE token_hash = $1";
    // $4: the hash of the recovery code used, if it was one. A credential
    // made since the session began leaves `proved` as it was.
    RECHECK_SESSION = "UPDATE engine_sessions s SET checked_at = $2, checked_with = $3,
            proved = s.proved
                OR EXISTS (SELECT 1 FROM engine_passkeys p WHERE p.user_id = s.user_id
                    AND 'passkey:' || p.id = $3 AND p.created_at < s.created_at)
                OR EXISTS (SELECT 1 FROM engine_recovery_codes c WHERE c.user_id = s.user_id
                    AND c.code_hash = $4 AND c.created_at < s.created_at)
        WHERE s.token_hash = $1";
    RECHECK_MINUTES = "SELECT recheck_minutes FROM engine_auth_policy";
    SET_RECHECK_MINUTES = "UPDATE engine_auth_policy SET recheck_minutes = $1, changed_by = $2,
        changed_at = $3";
    USE_RECOVERY_CODE_OF = "UPDATE engine_recovery_codes SET used_at = $3
        WHERE code_hash = $1 AND user_id = $2 AND used_at IS NULL AND NOT pending
        RETURNING user_id";
    DELETE_SESSION = "DELETE FROM engine_sessions WHERE token_hash = $1";

    // ----- password reset ------------------------------------------------------------
    INSERT_RESET = "INSERT INTO engine_password_resets (token_hash, user_id, created_at, expires_at)
        VALUES ($1, $2, $3, $4)";
    RESET_USER = "SELECT r.user_id FROM engine_password_resets r
        JOIN engine_users u ON u.id = r.user_id
        WHERE r.token_hash = $1 AND r.used_at IS NULL AND r.expires_at > $2 AND u.active";
    CLAIM_RESET = "UPDATE engine_password_resets SET used_at = $2
        WHERE token_hash = $1 AND used_at IS NULL AND expires_at > $2";

    // ----- email verification ----------------------------------------------------------
    INSERT_VERIFICATION = "INSERT INTO engine_email_verifications
            (token_hash, user_id, created_at, expires_at) VALUES ($1, $2, $3, $4)";
    CLAIM_VERIFICATION = "UPDATE engine_email_verifications SET used_at = $2
        WHERE token_hash = $1 AND used_at IS NULL AND expires_at > $2
        RETURNING user_id";
    MARK_VERIFIED = "UPDATE engine_users SET email_verified_at = $2, version = version + 1,
            updated_at = $2
        WHERE id = $1 AND email_verified_at IS NULL";
    RECENT_VERIFICATIONS = "SELECT count(*) FROM engine_email_verifications
        WHERE user_id = $1 AND created_at > $2";

    // ----- roles -------------------------------------------------------------------------
    // In the order of the ids, so that two changes of several accounts never
    // wait for each other. Every change of a role takes it first.
    LOCK_ACCOUNTS = "SELECT id FROM engine_users WHERE id = ANY($1) ORDER BY id FOR UPDATE";
    USER_ROLES = "SELECT role FROM engine_user_roles WHERE user_id = $1 ORDER BY role";
    ROLES_OF_USERS = "SELECT user_id, role FROM engine_user_roles WHERE user_id = ANY($1)
        ORDER BY user_id, role";
    KNOWN_ROLES = "SELECT name, privilege FROM engine_roles WHERE name = ANY($1)";
    ROLE_PRIVILEGES = "SELECT privilege FROM engine_roles WHERE name = ANY($1) AND privilege IS NOT NULL";
    // Active accounts holding one of the privileges in $1, apart from $2 and $3.
    OTHER_AUTHORITIES = "SELECT count(DISTINCT u.id) FROM engine_users u
        JOIN engine_user_roles ur ON ur.user_id = u.id
        JOIN engine_roles r ON r.name = ur.role
        WHERE u.active AND r.privilege = ANY($1) AND u.id <> $2 AND u.id <> $3";
    ACTIVE_SUPER_ADMINS = "SELECT count(DISTINCT u.id) FROM engine_users u
        JOIN engine_user_roles ur ON ur.user_id = u.id
        WHERE u.active AND ur.role = 'super_admin'";
    UPSERT_ROLE_REQUEST = "INSERT INTO engine_role_requests
            (user_id, roles, requested_by, created_at, expires_at) VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (user_id) DO UPDATE SET roles = $2, requested_by = $3, created_at = $4,
            expires_at = $5, host_code_hash = NULL, host_code_expires_at = NULL";
    // The host-shell code of a waiting change: only while it is still the
    // same request (who asked, the account, the exact roles).
    SET_HOST_CODE = "UPDATE engine_role_requests
        SET host_code_hash = $5, host_code_expires_at = $6
        WHERE user_id = $1 AND requested_by = $2 AND roles = $3 AND expires_at > $4";
    USE_HOST_CODE = "UPDATE engine_role_requests
        SET host_code_hash = NULL, host_code_expires_at = NULL
        WHERE user_id = $1 AND requested_by = $2 AND roles = $3 AND expires_at > $4
            AND host_code_hash = $5 AND host_code_expires_at > $4";
    ROLE_REQUEST = "SELECT roles, requested_by FROM engine_role_requests
        WHERE user_id = $1 AND expires_at > $2";
    ROLE_REQUESTS = "SELECT q.user_id, q.roles, q.requested_by, q.created_at
        FROM engine_role_requests q
        WHERE q.expires_at > $1 ORDER BY q.created_at";
    DELETE_ROLE_REQUEST = "DELETE FROM engine_role_requests WHERE user_id = $1";
    CLEAR_ROLE_CHOICE = "UPDATE engine_user_roles SET choose = false WHERE user_id = $1";
    CLEAR_USER_ROLES = "DELETE FROM engine_user_roles WHERE user_id = $1";
    INSERT_USER_ROLES = "INSERT INTO engine_user_roles (user_id, role) SELECT $1, unnest($2::text[])";
    ACTIVE_ADMINS = "SELECT count(DISTINCT u.id) FROM engine_users u
        JOIN engine_user_roles ur ON ur.user_id = u.id
        JOIN engine_roles r ON r.name = ur.role
        WHERE u.active AND r.is_admin";
    // With what each role asks of sessions. An account without a role gets the
    // `member` row for that alone (`held` false).
    ROLES_OF_USER = "SELECT r.name, r.privilege, r.grants, ur.choose, true AS held,
            r.second_factor, r.session_minutes, r.idle_minutes, r.max_sessions
        FROM engine_roles r JOIN engine_user_roles ur ON ur.role = r.name
        WHERE ur.user_id = $1
        UNION ALL SELECT r.name, NULL, '{}'::jsonb, false, false,
            r.second_factor, r.session_minutes, r.idle_minutes, r.max_sessions
        FROM engine_roles r WHERE r.name = 'member'
            AND NOT EXISTS (SELECT 1 FROM engine_user_roles WHERE user_id = $1)
        ORDER BY 1";
    LOCK_SESSION_POLICY = "SELECT privilege, second_factor, session_minutes, idle_minutes,
            max_sessions
        FROM engine_roles WHERE name = $1 FOR NO KEY UPDATE";
    SET_SESSION_POLICY = "UPDATE engine_roles SET second_factor = $2, session_minutes = $3,
        idle_minutes = $4, max_sessions = $5 WHERE name = $1";
    // $1: passwords are on. The accounts of each role, and those with neither a
    // passkey nor a password and TOTP.
    ENROLMENT = "WITH held AS (
            SELECT user_id, role FROM engine_user_roles
            UNION ALL SELECT id, 'member' FROM engine_users u
                WHERE NOT EXISTS (SELECT 1 FROM engine_user_roles r WHERE r.user_id = u.id))
        SELECT h.role, count(*), count(*) FILTER (WHERE
            NOT EXISTS (SELECT 1 FROM engine_passkeys p WHERE p.user_id = u.id)
            AND NOT ($1 AND u.totp_secret IS NOT NULL
                AND u.password_hash NOT LIKE '!unusable!%'))
        FROM held h JOIN engine_users u ON u.id = h.user_id
        WHERE u.active GROUP BY h.role";
    ROLES = "SELECT r.name, r.label, r.privilege, r.grants, r.version,
            (SELECT count(*) FROM engine_user_roles ur WHERE ur.role = r.name) AS users,
            r.second_factor, r.session_minutes, r.idle_minutes, r.max_sessions
        FROM engine_roles r ORDER BY r.privilege IS NULL, r.privilege DESC, r.name";
    INSERT_ROLE = "INSERT INTO engine_roles (name, label, grants) VALUES ($1, $2, $3)
        ON CONFLICT (name) DO NOTHING";
    UPDATE_ROLE = "UPDATE engine_roles SET label = $3, grants = $4, version = version + 1,
            updated_at = $5
        WHERE name = $1 AND version = $2 AND privilege IS NULL RETURNING version";
    DELETE_ROLE = "DELETE FROM engine_roles WHERE name = $1 AND version = $2 AND privilege IS NULL";
    // ----- object grants (roles: crate::objects) -----
    USER_IS_ACTIVE = "SELECT active FROM engine_users WHERE id = $1";
    OBJECT_SUMMARY = "SELECT content_type, bool_or(can_view), bool_or(can_edit),
            bool_or(can_publish), bool_or(can_delete)
        FROM engine_object_grants
        WHERE user_id = $1 OR role = ANY($2::text[])
        GROUP BY content_type";
    OBJECT_ACTIONS = "SELECT item_id, bool_or(can_view), bool_or(can_edit),
            bool_or(can_publish), bool_or(can_delete)
        FROM engine_object_grants
        WHERE content_type = $1 AND item_id = ANY($2::bigint[])
          AND (user_id = $3 OR role = ANY($4::text[]))
        GROUP BY item_id";
    OBJECT_GRANTS_ON = "SELECT g.id, g.role, g.user_id, g.can_view, g.can_edit,
            g.can_publish, g.can_delete, g.created_by, g.created_at
        FROM engine_object_grants g
        WHERE g.content_type = $1 AND g.item_id = $2
        ORDER BY g.role NULLS LAST, g.id";
    // Of the accounts in $1, those with a role that does content work (D052).
    ACTIVE_BY_ROLE = "SELECT ur.role, count(*)
        FROM engine_user_roles ur JOIN engine_users u ON u.id = ur.user_id
        WHERE u.active GROUP BY ur.role";
    CONTENT_USERS = "SELECT DISTINCT ON (ur.user_id) ur.user_id, ur.role
        FROM engine_user_roles ur JOIN engine_roles r ON r.name = ur.role
        WHERE ur.user_id = ANY($1) AND NOT r.is_admin AND r.privilege IS NULL";
    ROLE_EXISTS = "SELECT EXISTS (SELECT 1 FROM engine_roles WHERE name = $1)";
    UPSERT_ROLE_GRANT = "INSERT INTO engine_object_grants
            (content_type, item_id, role, can_view, can_edit, can_publish, can_delete, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        ON CONFLICT (content_type, item_id, role) WHERE role IS NOT NULL DO UPDATE
        SET can_view = EXCLUDED.can_view, can_edit = EXCLUDED.can_edit,
            can_publish = EXCLUDED.can_publish, can_delete = EXCLUDED.can_delete,
            created_by = EXCLUDED.created_by
        RETURNING id";
    UPSERT_USER_GRANT = "INSERT INTO engine_object_grants
            (content_type, item_id, user_id, can_view, can_edit, can_publish, can_delete, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        ON CONFLICT (content_type, item_id, user_id) WHERE user_id IS NOT NULL DO UPDATE
        SET can_view = EXCLUDED.can_view, can_edit = EXCLUDED.can_edit,
            can_publish = EXCLUDED.can_publish, can_delete = EXCLUDED.can_delete,
            created_by = EXCLUDED.created_by
        RETURNING id";
    DELETE_OBJECT_GRANT = "DELETE FROM engine_object_grants
        WHERE id = $1 AND content_type = $2 AND item_id = $3";
    DELETE_ITEM_GRANTS = "DELETE FROM engine_object_grants WHERE content_type = $1 AND item_id = $2";

    // ----- passkeys, recovery codes, setup links -------------------------------------
    PRUNE_CHALLENGES = "DELETE FROM engine_passkey_challenges WHERE expires_at < $1";
    INSERT_CHALLENGE = "INSERT INTO engine_passkey_challenges
            (challenge_hash, purpose, user_id, expires_at) VALUES ($1, $2, $3, $4)";
    TAKE_CHALLENGE = "DELETE FROM engine_passkey_challenges
        WHERE challenge_hash = $1 AND purpose = $2 AND user_id IS NOT DISTINCT FROM $3
          AND expires_at > $4";
    PASSKEY_HANDLE = "SELECT passkey_handle FROM engine_users WHERE id = $1";
    CREDENTIAL_IDS = "SELECT credential_id FROM engine_passkeys WHERE user_id = $1";
    INSERT_PASSKEY = "INSERT INTO engine_passkeys (user_id, credential_id, public_key, alg,
            sign_count, backup_eligible, aaguid, name, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        ON CONFLICT (credential_id) DO NOTHING RETURNING id";
    PASSKEYS = "SELECT id, name, backup_eligible, created_at, last_used_at
        FROM engine_passkeys WHERE user_id = $1 ORDER BY id";
    DELETE_PASSKEY = "DELETE FROM engine_passkeys
        WHERE id = $1 AND user_id = $2
          AND (SELECT count(*) FROM engine_passkeys WHERE user_id = $2) > $3";
    PASSKEY_FOR_LOGIN = "SELECT p.id, p.user_id, p.public_key, p.sign_count, u.passkey_handle
        FROM engine_passkeys p JOIN engine_users u ON u.id = p.user_id
        WHERE p.credential_id = $1";
    USE_PASSKEY = "UPDATE engine_passkeys SET sign_count = $3, last_used_at = $4
        WHERE id = $1 AND sign_count = $2";
    DELETE_PENDING_CODES = "DELETE FROM engine_recovery_codes WHERE user_id = $1 AND pending";
    // A new set goes live at once only when no live code is left.
    INSERT_RECOVERY_CODE = "INSERT INTO engine_recovery_codes (code_hash, user_id, created_at, pending)
        VALUES ($1, $2, $3, $4)";
    RECOVERY_CODES_LEFT = "SELECT count(*) FROM engine_recovery_codes
        WHERE user_id = $1 AND NOT pending AND used_at IS NULL";
    PENDING_CODES = "SELECT count(*) FROM engine_recovery_codes
        WHERE user_id = $1 AND pending";
    // Typing one code back: does not use it. `pending` of the matched code.
    MATCH_RECOVERY_CODE = "SELECT pending FROM engine_recovery_codes
        WHERE code_hash = $1 AND user_id = $2 AND used_at IS NULL";
    DELETE_LIVE_CODES = "DELETE FROM engine_recovery_codes WHERE user_id = $1 AND NOT pending";
    PROMOTE_PENDING_CODES = "UPDATE engine_recovery_codes SET pending = false
        WHERE user_id = $1 AND pending";
    CONFIRM_RECOVERY_CODES = "UPDATE engine_recovery_codes SET confirmed_at = $2
        WHERE user_id = $1 AND NOT pending AND confirmed_at IS NULL";
    INSERT_SETUP_LINK = "INSERT INTO engine_setup_links (token_hash, user_id, created_at, expires_at)
        VALUES ($1, $2, $3, $4)";
    SETUP_USER = "SELECT l.user_id FROM engine_setup_links l
        JOIN engine_users u ON u.id = l.user_id
        WHERE l.token_hash = $1 AND l.used_at IS NULL AND l.expires_at > $2 AND u.active";
    USE_SETUP_LINK = "UPDATE engine_setup_links SET used_at = $2
        WHERE token_hash = $1 AND used_at IS NULL";

    // ----- the black-hole door (door.rs) ------------------------------------------
    INSERT_DOOR_LINK = "INSERT INTO engine_door_links
            (id, next, via, created_by, created_at, expires_at)
        VALUES ($1, $2, $3, $4, $5, $6)";
    USE_DOOR_LINK = "UPDATE engine_door_links SET used_at = $2
        WHERE id = $1 AND used_at IS NULL AND expires_at > $2
        RETURNING next, via, created_by";
    INSERT_DOOR_DEVICE = "INSERT INTO engine_door_devices (id, label, via, created_by, created_at)
        VALUES ($1, $2, $3, $4, $5)";
    LIVE_DOOR_DEVICES = "SELECT id FROM engine_door_devices WHERE revoked_at IS NULL";
    DOOR_DEVICES = "SELECT id, label, via, created_by, created_at, revoked_at
        FROM engine_door_devices ORDER BY created_at DESC";
    REVOKE_DOOR_DEVICE = "UPDATE engine_door_devices SET revoked_at = $2, revoked_by = $3
        WHERE id = $1 AND revoked_at IS NULL";

    // ----- holds and emailed sign-in (signin.rs) ---------------------------------
    INSERT_HOLD = "INSERT INTO engine_auth_holds (key, reason, created_at, until)
        SELECT $1, $2, $3, $4
        WHERE NOT EXISTS (SELECT 1 FROM engine_auth_holds WHERE key = ANY($5) AND until > $3)
        RETURNING id";
    ACTIVE_HOLD = "SELECT reason FROM engine_auth_holds WHERE key = ANY($1) AND until > $2
        ORDER BY until DESC LIMIT 1";
    RECENT_HOLDS = "SELECT count(*) FROM engine_auth_holds WHERE key = ANY($1) AND created_at > $2";
    PRUNE_HOLDS = "DELETE FROM engine_auth_holds WHERE until < $1";
    // `email`: the address's limit key (signin::LimitKey), not the address.
    INSERT_EMAIL_SIGNIN = "INSERT INTO engine_email_signins
            (browser_hash, link_hash, code_hash, email, expires_at)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (browser_hash) DO UPDATE SET link_hash = $2, code_hash = $3,
            email = $4, user_id = NULL, attempts = 0, expires_at = $5";
    // The account's real link and code, once it is known to have one; only
    // while the browser still asks for that address (a newer request for
    // another one replaced the row).
    ARM_EMAIL_SIGNIN = "UPDATE engine_email_signins
        SET link_hash = $2, code_hash = $3, user_id = $4
        WHERE browser_hash = $1 AND attempts < $5 AND email = $6";
    PRUNE_EMAIL_SIGNINS = "DELETE FROM engine_email_signins WHERE expires_at < $1";
    TRY_EMAIL_CODE = "UPDATE engine_email_signins SET attempts = attempts + 1
        WHERE browser_hash = $1 AND expires_at > $2 AND attempts < $3
        RETURNING email, code_hash, attempts";
    USE_EMAIL_CODE = "DELETE FROM engine_email_signins WHERE browser_hash = $1 AND code_hash = $2
        AND user_id IS NOT NULL RETURNING user_id";
    DROP_EMAIL_SIGNIN = "DELETE FROM engine_email_signins WHERE browser_hash = $1";
    USE_EMAIL_LINK = "DELETE FROM engine_email_signins
        WHERE link_hash = $1 AND browser_hash = $2 AND expires_at > $3 AND user_id IS NOT NULL
        RETURNING user_id";
    EMAIL_LINK_EXISTS = "SELECT count(*) FROM engine_email_signins
        WHERE link_hash = $1 AND expires_at > $2";

    // ----- notifications (h2) ----------------------------------------------------------
    NOTIFY_PREF = "SELECT email, admin FROM engine_notify_prefs WHERE user_id = $1 AND category = $2";
    NOTIFY_PREFS = "SELECT category, email, admin FROM engine_notify_prefs WHERE user_id = $1";
    SET_NOTIFY_PREF = "INSERT INTO engine_notify_prefs (user_id, category, email, admin)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (user_id, category) DO UPDATE SET email = $3, admin = $4";
    // Emails of `$2` (kind) sent to `$1` since `$3`, and of key `$4` (when not empty).
    NOTICES_EMAILED = "SELECT count(*) FILTER (WHERE kind = $2),
            count(*) FILTER (WHERE $4 <> '' AND key = $4)
        FROM engine_notices WHERE user_id = $1 AND emailed AND created_at > $3";
    INSERT_NOTICE = "INSERT INTO engine_notices
            (user_id, category, kind, key, emailed, shown, data, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
    NOTICES = "SELECT id, category, kind, data, created_at, read_at FROM engine_notices
        WHERE user_id = $1 AND shown ORDER BY created_at DESC LIMIT $2";
    UNREAD_NOTICES = "SELECT count(*) FROM engine_notices WHERE user_id = $1 AND shown AND read_at IS NULL";
    READ_NOTICES = "UPDATE engine_notices SET read_at = $2 WHERE user_id = $1 AND shown AND read_at IS NULL";
    PRUNE_NOTICES = "DELETE FROM engine_notices WHERE created_at < $1";
    DEVICE_KNOWN = "UPDATE engine_known_devices SET last_seen_at = $3
        WHERE user_id = $1 AND device_hash = $2";
    DEVICE_COUNT = "SELECT count(*) FROM engine_known_devices WHERE user_id = $1";
    INSERT_DEVICE = "INSERT INTO engine_known_devices (user_id, device_hash, name, created_at, last_seen_at)
        VALUES ($1, $2, $3, $4, $4) ON CONFLICT (user_id, device_hash) DO UPDATE SET last_seen_at = $4";
    FORGET_DEVICES = "DELETE FROM engine_known_devices WHERE user_id = $1";
    INSERT_NOT_ME = "INSERT INTO engine_not_me (token_hash, user_id, expires_at) VALUES ($1, $2, $3)";
    NOT_ME_VALID = "SELECT user_id FROM engine_not_me WHERE token_hash = $1 AND expires_at > $2";
    USE_NOT_ME = "DELETE FROM engine_not_me WHERE token_hash = $1 AND expires_at > $2 RETURNING user_id";
    CLEAR_NOT_ME = "DELETE FROM engine_not_me WHERE user_id = $1 OR expires_at < $2";
    END_EMAIL_SIGNINS = "DELETE FROM engine_email_signins WHERE user_id = $1";
    // ----- operator alerts -----------------------------------------------------------
    ALERT_SEEN = "SELECT count(*) FROM engine_alerts WHERE key = $1 AND at > $2";
    INSERT_ALERT = "INSERT INTO engine_alerts (at, kind, severity, subject, detail, key)
        VALUES ($1, $2, $3, $4, $5, $6) RETURNING id";
    NOTIFY_ALERT = "SELECT pg_notify('hammerwright_alerts', $1)";
    ALERTS_AFTER = "SELECT id, at, kind, severity, subject, detail FROM engine_alerts
        WHERE id > $1 ORDER BY id LIMIT $2";
    PRUNE_ALERTS = "DELETE FROM engine_alerts WHERE at < $1";
    ACTIVE_ADMIN_USERS = "SELECT DISTINCT u.id FROM engine_users u
        JOIN engine_user_roles ur ON ur.user_id = u.id
        JOIN engine_roles r ON r.name = ur.role
        WHERE u.active AND r.is_admin ORDER BY u.id LIMIT 50";
    ACTIVE_USERS_FIRST = "SELECT id FROM engine_users WHERE active ORDER BY id LIMIT 50";

    // ----- moving a site's accounts (sealing.rs) -------------------------------------
    ANY_ACCOUNT = "SELECT EXISTS (SELECT 1 FROM engine_users)";
    SET_SEALED = "UPDATE engine_account_sealing SET sealed = $1, sealed_at = $2";
    UNSEALED_AFTER = "SELECT id, email, name FROM engine_users
        WHERE email_sealed IS NULL AND email IS NOT NULL AND id > $1 ORDER BY id LIMIT $2";
    // Only an account still as it was read, and never waiting for one.
    STORE_SEALED = "WITH n AS (
            SELECT * FROM unnest($1::bigint[], $2::text[], $3::text[], $4::text[], $5::text[])
                AS n(id, email, name, email_sealed, name_sealed)),
        l AS (SELECT u.id, n.email_sealed, n.name_sealed FROM engine_users u
            JOIN n ON u.id = n.id AND u.email = n.email AND u.name = n.name
            WHERE u.email_sealed IS NULL ORDER BY u.id FOR UPDATE OF u SKIP LOCKED)
        UPDATE engine_users u SET email_sealed = l.email_sealed, name_sealed = l.name_sealed
            FROM l WHERE u.id = l.id RETURNING u.id";
    // Rows of the accounts in $1 (one per key), for their hashes.
    STORE_INDEX = "INSERT INTO engine_user_index (hash, user_id, index_key)
        SELECT n.hash, n.user_id, n.index_key
        FROM unnest($1::bigint[], $2::bytea[], $3::bigint[]) AS n(user_id, hash, index_key)
        ORDER BY n.index_key, n.user_id ON CONFLICT DO NOTHING";
    // Sealed accounts whose plain values are still there, to compare.
    BOTH_AFTER = "SELECT u.id, u.email, u.name, u.email_sealed, u.name_sealed, k.key_id, k.wrapped,
            (SELECT i.hash FROM engine_user_index i WHERE i.user_id = u.id AND i.index_key = $3)
                AS hash
        FROM engine_users u LEFT JOIN engine_user_keys k ON k.user_id = u.id
        WHERE u.email IS NOT NULL AND u.email_sealed IS NOT NULL AND u.id > $1
        ORDER BY u.id LIMIT $2";
    // What the switch waits for: an account that is found only by its plain
    // address.
    LEFT_BEHIND = "SELECT EXISTS (SELECT 1 FROM engine_users WHERE email_sealed IS NULL)
        OR EXISTS (SELECT 1 FROM engine_users u WHERE NOT EXISTS (
            SELECT 1 FROM engine_user_index i WHERE i.user_id = u.id AND i.index_key = $1))";
    CLEAR_PLAIN = "WITH l AS (SELECT id FROM engine_users
            WHERE email IS NOT NULL AND email_sealed IS NOT NULL
            ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED)
        UPDATE engine_users u SET email = NULL, name = '' FROM l WHERE u.id = l.id";
    PLAIN_LEFT = "SELECT EXISTS (SELECT 1 FROM engine_users WHERE email IS NOT NULL)";
    PERSON_COUNTS = "SELECT count(*) FILTER (WHERE email IS NULL),
            count(*) FILTER (WHERE email IS NOT NULL) FROM engine_users";
    SEALED_AFTER = "SELECT u.id, u.email_sealed AS email, coalesce(u.name_sealed, '') AS name,
            k.key_id, k.wrapped
        FROM engine_users u LEFT JOIN engine_user_keys k ON k.user_id = u.id
        WHERE u.email IS NULL AND u.id > $1 ORDER BY u.id LIMIT $2";
    // The trigger drops the sealed copy and the index rows.
    STORE_PLAIN = "UPDATE engine_users SET email = $2, name = $3
        WHERE id = $1 AND email IS NULL AND email_sealed = $4";
    // Addresses in the counters, holds and pending sign-ins.
    PLAIN_KEYS = "SELECT key FROM engine_auth_events WHERE key LIKE 'email:%@%'
        UNION SELECT key FROM engine_auth_holds WHERE key LIKE 'email:%@%'
        UNION SELECT email FROM engine_email_signins WHERE email LIKE '%@%' LIMIT $1";
    REKEY_EVENTS = "UPDATE engine_auth_events e SET key = n.new
        FROM unnest($1::text[], $2::text[]) AS n(old, new) WHERE e.key = n.old";
    REKEY_HOLDS = "UPDATE engine_auth_holds h SET key = n.new
        FROM unnest($1::text[], $2::text[]) AS n(old, new) WHERE h.key = n.old";
    REKEY_EMAIL_SIGNINS = "UPDATE engine_email_signins s SET email = n.new
        FROM unnest($1::text[], $2::text[]) AS n(old, new) WHERE s.email = n.old";
    // ----- a new index key (sealing.rs) ----------------------------------------------
    UNINDEXED_AFTER = "SELECT u.id, u.email_sealed AS email, k.key_id, k.wrapped
        FROM engine_users u LEFT JOIN engine_user_keys k ON k.user_id = u.id
        WHERE u.id > $1 AND u.email_sealed IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM engine_user_index i WHERE i.user_id = u.id AND i.index_key = $2)
        ORDER BY u.id LIMIT $3";
    // Not for an address changed since it was read.
    INDEX_SEALED = "WITH l AS (SELECT u.id, n.hash FROM engine_users u
            JOIN unnest($1::bigint[], $2::text[], $3::bytea[]) AS n(id, email_sealed, hash)
                ON u.id = n.id AND u.email_sealed = n.email_sealed
            ORDER BY u.id FOR UPDATE OF u SKIP LOCKED)
        INSERT INTO engine_user_index (hash, user_id, index_key)
            SELECT hash, id, $4 FROM l ON CONFLICT DO NOTHING";
    ANY_UNINDEXED = "SELECT EXISTS (SELECT 1 FROM engine_users u
        WHERE u.email_sealed IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM engine_user_index i WHERE i.user_id = u.id AND i.index_key = $1))";
    // An account's counters and holds go on under the new key.
    FOLLOW_EVENTS = "UPDATE engine_auth_events e SET key = 'email:' || encode(b.hash, 'hex')
        FROM engine_user_index a JOIN engine_user_index b
            ON b.user_id = a.user_id AND b.index_key = $2
        WHERE a.index_key = $1 AND e.key = 'email:' || encode(a.hash, 'hex')";
    FOLLOW_HOLDS = "UPDATE engine_auth_holds h SET key = 'email:' || encode(b.hash, 'hex')
        FROM engine_user_index a JOIN engine_user_index b
            ON b.user_id = a.user_id AND b.index_key = $2
        WHERE a.index_key = $1 AND h.key = 'email:' || encode(a.hash, 'hex')";
    DROP_OLD_INDEX = "DELETE FROM engine_user_index WHERE hash IN (
        SELECT hash FROM engine_user_index WHERE index_key <> $1 LIMIT $2)";
    DROP_OLD_KEYS = "DELETE FROM engine_index_keys WHERE id <> $1";
}
