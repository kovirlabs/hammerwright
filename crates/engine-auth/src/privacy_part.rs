//! What this crate's tables hold about a person
//! ([`engine_db::privacy`]).

use engine_db::by_actor;
use engine_db::privacy::{Erase, Part, Personal};

const PART: Part = Part {
    personal: &[
        Personal {
            table: "engine_users",
            what: "The account",
            find: "t.id = $1",
            export: "t.id, t.active, t.locale, t.time_zone, t.created_at, t.updated_at, t.last_login_at, t.email_verified_at",
            erase: Erase::WithAccount,
            at: "created_at",
            ..Personal::USERS
        },
        Personal {
            table: "engine_user_keys",
            what: "The account's data key",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: a secret. Without it nothing sealed for this account can be read, in backups either.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_user_index",
            what: "The keyed hash the account is found by",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_sessions",
            what: "Sign-in sessions",
            find: "t.user_id = $1",
            export: "t.created_at, t.last_seen_at, t.expires_at, t.method, t.user_id, t.ip, t.user_agent",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_known_devices",
            what: "Known devices",
            find: "t.user_id = $1",
            export: "t.user_id, t.name, t.created_at, t.last_seen_at",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_passkeys",
            what: "Passkeys",
            find: "t.user_id = $1",
            export: "t.name, t.created_at, t.last_used_at, t.backup_eligible",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_recovery_codes",
            what: "Recovery codes",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_password_resets",
            what: "Password reset links",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_email_verifications",
            what: "Address confirmation links",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_setup_links",
            what: "Setup links",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_passkey_challenges",
            what: "Passkey checks under way",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_not_me",
            what: "\"This wasn't me\" links",
            find: "t.user_id = $1",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_email_signins",
            what: "Emailed sign-ins under way",
            find: "t.user_id = $1 OR lower(t.email) = ANY($2) OR t.email = ANY(SELECT 'email:' || a FROM unnest($2) a) OR t.email = ANY(SELECT 'email:' || encode(h, 'hex') FROM unnest($3) h)",
            export: "",
            erase: Erase::Delete,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_auth_events",
            what: "Sign-in attempts counted for the limits",
            find: "t.key = ANY(SELECT 'email:' || a FROM unnest($2) a) OR t.key = ANY(SELECT 'email:' || encode(h, 'hex') FROM unnest($3) h)",
            export: "t.kind, t.at",
            erase: Erase::Delete,
            at: "at",
            ..Personal::USERS
        },
        Personal {
            table: "engine_auth_holds",
            what: "Sign-in holds",
            find: "t.key = ANY(SELECT 'email:' || a FROM unnest($2) a) OR t.key = ANY(SELECT 'email:' || encode(h, 'hex') FROM unnest($3) h)",
            export: "t.reason, t.created_at, t.until",
            erase: Erase::Delete,
            at: "created_at",
            ..Personal::USERS
        },
        Personal {
            table: "engine_notify_prefs",
            what: "Notification choices",
            find: "t.user_id = $1",
            export: "t.category, t.email",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_notices",
            what: "Notices",
            find: "t.user_id = $1",
            export: "t.category, t.kind, t.data, t.created_at, t.read_at",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_alerts",
            what: "Operator alerts naming the address",
            find: "EXISTS (SELECT 1 FROM unnest($2) a WHERE strpos(lower(t.subject || t.detail::text), a) > 0)",
            export: "",
            erase: Erase::Keep,
            at: "at",
            why: "Kept: the operators' security record. Alerts are removed by age. Not in the export: they may name others.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_auth_policy",
            what: "Who last changed the sign-in policy",
            find: by_actor!("changed_by"),
            export: "",
            erase: Erase::Unlink("changed_by = 'erased account'"),
            at: "changed_at",
            why: "Not in the export: a setting of the site.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_door_devices",
            what: "Devices let in to the admin's address",
            find: "t.created_by = $1 OR t.revoked_by = $1",
            export: "t.label, t.created_at, t.revoked_at",
            erase: Erase::UnlinkWithAccount,
            why: "The device stays let in until an administrator revokes it.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_door_links",
            what: "Links that let a device in",
            find: "t.created_by = $1",
            export: "",
            erase: Erase::UnlinkWithAccount,
            why: "Not in the export: a secret, or a fingerprint of one.",
            ..Personal::USERS
        },
    ],
    none: &[
        (
            "engine_outbox",
            "changes on their way to the site's audit log, removed within seconds",
        ),
        ("engine_account_sealing", "whether addresses are sealed"),
        ("engine_index_keys", "wrapped keys of the site"),
    ],
};

#[cfg(any(feature = "oidc", feature = "saml"))]
const SSO: Part = Part {
    personal: &[Personal {
        table: "engine_oidc_identities",
        what: "Sign-in providers linked",
        find: "t.user_id = $1",
        export: "t.user_id, t.provider, t.issuer, t.subject, t.email, t.created_at, t.last_used_at",
        erase: Erase::WithAccount,
        ..Personal::USERS
    }],
    none: &[],
};

#[cfg(feature = "oidc")]
const OIDC: Part = Part {
    personal: &[Personal {
        table: "engine_oidc_states",
        what: "Provider sign-ins under way",
        find: "t.user_id = $1",
        export: "",
        erase: Erase::WithAccount,
        why: "Not in the export: a secret, or a fingerprint of one.",
        ..Personal::USERS
    }],
    none: &[],
};

#[cfg(feature = "saml")]
const SAML: Part = Part {
    personal: &[Personal {
        table: "engine_saml_attempts",
        what: "SAML sign-ins under way",
        find: "t.user_id = $1",
        export: "",
        erase: Erase::WithAccount,
        why: "Not in the export: a secret, or a fingerprint of one.",
        ..Personal::USERS
    }],
    none: &[
        (
            "engine_saml_assertions",
            "assertion ids already used, without the person",
        ),
        ("engine_saml_entities", "identity providers' metadata"),
    ],
};

#[cfg(feature = "roles")]
const ROLES: Part = Part {
    personal: &[
        Personal {
            table: "engine_user_roles",
            what: "Role",
            find: "t.user_id = $1",
            export: "t.role",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_role_requests",
            what: "Role changes under way",
            find: "t.user_id = $1 OR t.requested_by = $1",
            export: "",
            erase: Erase::WithAccount,
            why: "Not in the export: it can name another account.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_object_grants",
            what: "Rights on single items",
            find: "t.user_id = $1",
            export: "t.content_type, t.item_id, t.can_view, t.can_edit, t.can_publish, t.can_delete, t.created_at",
            erase: Erase::WithAccount,
            ..Personal::SITE
        },
        Personal {
            table: "engine_object_grants",
            what: "Rights on single items this person gave",
            find: by_actor!("created_by"),
            export: "",
            erase: Erase::Unlink("created_by = 'erased account'"),
            at: "created_at",
            why: "Not in the export: they are about others.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_group_members",
            what: "Provider groups",
            find: "t.user_id = $1",
            export: "(SELECT g.name FROM engine_groups g WHERE g.id = t.group_id) AS group_name",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_mapped_roles",
            what: "Role given by a provider group",
            find: "t.user_id = $1",
            export: "t.role",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_scim_users",
            what: "Provisioning record",
            find: "t.user_id = $1",
            export: "t.user_id, t.external_id, t.created_at",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_scim_tokens",
            what: "Provisioning tokens this person made",
            find: "t.created_by = $1",
            export: "t.name, t.prefix, t.created_at, t.revoked_at",
            erase: Erase::UnlinkWithAccount,
            why: "The token is the site's and goes on working until it is revoked.",
            ..Personal::USERS
        },
    ],
    none: &[
        ("engine_roles", "the roles and their rights"),
        ("engine_groups", "the provider's groups"),
        ("engine_group_roles", "which group gives which role"),
    ],
};

#[cfg(feature = "organisations")]
const ORGS: Part = Part {
    personal: &[
        Personal {
            table: "engine_org_members",
            what: "Organisation memberships",
            find: "t.user_id = $1",
            export: "t.org_id, t.role, t.joined_at",
            erase: Erase::WithAccount,
            ..Personal::USERS
        },
        Personal {
            table: "engine_organisations",
            what: "Organisations this person made",
            find: "t.created_by = $1 OR t.handover_to = $1",
            export: "t.id, t.name, t.created_at",
            erase: Erase::UnlinkWithAccount,
            why: "The organisation belongs to its members.",
            ..Personal::USERS
        },
        Personal {
            table: "engine_org_invitations",
            what: "Invitations to an organisation",
            find: "lower(t.email) = ANY($2) OR t.email_index = ANY($3)",
            export: "t.org_id, t.role, t.created_at, t.expires_at, t.accepted_at",
            erase: Erase::Delete,
            at: "created_at",
            ..Personal::USERS
        },
        Personal {
            table: "engine_org_invitations",
            what: "Invitations this person sent or took",
            find: "t.invited_by = $1 OR t.accepted_by = $1",
            export: "",
            erase: Erase::UnlinkWithAccount,
            why: "Not in the export: they hold others' addresses.",
            ..Personal::USERS
        },
    ],
    none: &[],
};

/// The parts of the features in this build.
pub fn parts() -> Vec<Part> {
    vec![
        PART,
        crate::privacy::PART,
        #[cfg(any(feature = "oidc", feature = "saml"))]
        SSO,
        #[cfg(feature = "oidc")]
        OIDC,
        #[cfg(feature = "saml")]
        SAML,
        #[cfg(feature = "roles")]
        ROLES,
        #[cfg(feature = "organisations")]
        ORGS,
    ]
}
