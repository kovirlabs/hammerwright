//! The `auth` and `roles` features' statements (see `engine_db::sql`).
//! Times are bound by the caller: `now` and cut-offs are computed in Rust.

engine_db::statements! {
    // ----- preferences (i18n) --------------------------------------------------
    PREFERENCES = "SELECT locale, time_zone FROM engine_users WHERE id = $1";
    SET_PREFERENCES = "UPDATE engine_users SET locale = $2, time_zone = $3 WHERE id = $1";
    // ----- accounts ------------------------------------------------------------
    USER_BY_ID = "SELECT id, email, name, active, totp_secret, version, created_at,
            last_login_at, email_verified_at,
            (SELECT count(*) FROM engine_passkeys p WHERE p.user_id = engine_users.id) AS passkeys,
            (SELECT count(*) FROM engine_recovery_codes r WHERE r.user_id = engine_users.id
                AND NOT r.pending AND r.confirmed_at IS NOT NULL AND r.used_at IS NULL)
                AS backup_codes
        FROM engine_users WHERE id = $1";
    PEOPLE = "SELECT id, name, email FROM engine_users WHERE id = ANY($1)";
    USER_ID_BY_EMAIL = "SELECT id FROM engine_users WHERE email = $1";
    USERS = "SELECT id, email, name, active, totp_secret, version, created_at,
            last_login_at, email_verified_at,
            (SELECT count(*) FROM engine_passkeys p WHERE p.user_id = engine_users.id) AS passkeys,
            (SELECT count(*) FROM engine_recovery_codes r WHERE r.user_id = engine_users.id
                AND NOT r.pending AND r.confirmed_at IS NOT NULL AND r.used_at IS NULL)
                AS backup_codes
        FROM engine_users ORDER BY email";
    USER_COUNT = "SELECT count(*) FROM engine_users";
    ACTIVE_COUNT = "SELECT count(*) FROM engine_users WHERE active";
    INSERT_USER = "INSERT INTO engine_users (email, name, password_hash, email_verified_at)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (email) DO NOTHING RETURNING id";
    OTHER_WITH_EMAIL = "SELECT id FROM engine_users WHERE email = $1 AND id <> $2";
    UPDATE_USER = "UPDATE engine_users SET
            email = COALESCE($3, email), name = COALESCE($4, name),
            active = COALESCE($5, active),
            version = version + 1, updated_at = $6
        WHERE id = $1 AND version = $2 RETURNING version";
    USER_VERSION = "SELECT version FROM engine_users WHERE id = $1";
    DELETE_SESSIONS_OF = "DELETE FROM engine_sessions WHERE user_id = $1";
    DELETE_ALL_SESSIONS = "DELETE FROM engine_sessions";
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
    RECENT_EVENTS = "SELECT count(*) FROM engine_auth_events
        WHERE kind = $1 AND key = $2 AND at > $3";
    INSERT_EVENT = "INSERT INTO engine_auth_events (kind, key, at) VALUES ($1, $2, $3)";
    PRUNE_EVENTS = "DELETE FROM engine_auth_events WHERE at < $1";
    CLEAR_EVENTS = "DELETE FROM engine_auth_events WHERE kind = $1 AND key = $2";

    // ----- sign-in -----------------------------------------------------------------
    LOGIN_ROW = "SELECT id, password_hash, active FROM engine_users WHERE email = $1";
    TOTP_ROW = "SELECT totp_secret, totp_last_step FROM engine_users WHERE id = $1";
    CLAIM_TOTP_STEP = "UPDATE engine_users SET totp_last_step = $2
        WHERE id = $1 AND (totp_last_step IS NULL OR totp_last_step < $2)";
    ENABLE_TOTP = "UPDATE engine_users SET totp_secret = $2, totp_last_step = $3,
            version = version + 1, updated_at = $4 WHERE id = $1";
    TOTP_SECRETS = "SELECT id, totp_secret FROM engine_users WHERE totp_secret IS NOT NULL";
    SEAL_TOTP = "UPDATE engine_users SET totp_secret = $2 WHERE id = $1 AND totp_secret = $3";
    DISABLE_TOTP = "UPDATE engine_users SET totp_secret = NULL, totp_last_step = NULL,
            version = version + 1, updated_at = $2 WHERE id = $1";

    // ----- sessions ------------------------------------------------------------------
    INSERT_SESSION = "INSERT INTO engine_sessions
            (token_hash, user_id, csrf_token, stage, created_at, last_seen_at, expires_at, ip, user_agent,
             checked_at)
        VALUES ($1, $2, $3, $4, $5, $5, $6, $7, $8, $5)";
    TOUCH_LOGIN = "UPDATE engine_users SET last_login_at = $2 WHERE id = $1";
    PRUNE_SESSIONS = "DELETE FROM engine_sessions WHERE expires_at < $1";
    SESSION = "SELECT s.user_id, s.csrf_token, s.stage, (s.last_seen_at < $4) AS stale,
            s.checked_at, s.checked_with
        FROM engine_sessions s JOIN engine_users u ON u.id = s.user_id
        WHERE s.token_hash = $1 AND s.expires_at > $2 AND u.active
          AND s.last_seen_at > $3";
    TOUCH_SESSION = "UPDATE engine_sessions SET last_seen_at = $2 WHERE token_hash = $1";
    RECHECK_SESSION = "UPDATE engine_sessions SET checked_at = $2, checked_with = $3
        WHERE token_hash = $1";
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
    USER_ROLES = "SELECT role FROM engine_user_roles WHERE user_id = $1 ORDER BY role";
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
    ROLE_REQUESTS = "SELECT q.user_id, u.email, q.roles, b.email, q.created_at
        FROM engine_role_requests q JOIN engine_users u ON u.id = q.user_id
        JOIN engine_users b ON b.id = q.requested_by
        WHERE q.expires_at > $1 ORDER BY q.created_at";
    DELETE_ROLE_REQUEST = "DELETE FROM engine_role_requests WHERE user_id = $1";
    CLEAR_ROLE_CHOICE = "UPDATE engine_user_roles SET choose = false WHERE user_id = $1";
    CLEAR_USER_ROLES = "DELETE FROM engine_user_roles WHERE user_id = $1";
    INSERT_USER_ROLES = "INSERT INTO engine_user_roles (user_id, role) SELECT $1, unnest($2::text[])";
    ACTIVE_ADMINS = "SELECT count(DISTINCT u.id) FROM engine_users u
        JOIN engine_user_roles ur ON ur.user_id = u.id
        JOIN engine_roles r ON r.name = ur.role
        WHERE u.active AND r.is_admin";
    ROLES_OF_USER = "SELECT r.name, r.privilege, r.grants, ur.choose FROM engine_roles r
        JOIN engine_user_roles ur ON ur.role = r.name
        WHERE ur.user_id = $1 ORDER BY r.name";
    ROLES = "SELECT r.name, r.label, r.privilege, r.grants, r.version,
            (SELECT count(*) FROM engine_user_roles ur WHERE ur.role = r.name) AS users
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
    CONTENT_USERS = "SELECT DISTINCT ur.user_id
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
    USE_RECOVERY_CODE = "UPDATE engine_recovery_codes r SET used_at = $3
        FROM engine_users u
        WHERE r.code_hash = $1 AND r.user_id = u.id AND u.email = $2
          AND r.used_at IS NULL AND NOT r.pending
        RETURNING u.id";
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
        WHERE NOT EXISTS (SELECT 1 FROM engine_auth_holds WHERE key = $1 AND until > $3)
        RETURNING id";
    ACTIVE_HOLD = "SELECT reason FROM engine_auth_holds WHERE key = $1 AND until > $2
        ORDER BY until DESC LIMIT 1";
    RECENT_HOLDS = "SELECT count(*) FROM engine_auth_holds WHERE key = $1 AND created_at > $2";
    PRUNE_HOLDS = "DELETE FROM engine_auth_holds WHERE until < $1";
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
}
