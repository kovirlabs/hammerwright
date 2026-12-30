//! What a signed-in user may do: per content type actions, per-field
//! access, taxonomy and user management.
//!
//! [`Access`] is always compiled. With the `roles` feature it is the union of
//! the user's roles' [`Grants`]; without it every active account gets
//! [`Access::full`]. The admin checks it on every request, server-side,
//! whatever the form showed.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// An action on items of a content type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    View,
    Create,
    Edit,
    Delete,
    /// Change an item's status (publish or unpublish).
    Publish,
}

impl Action {
    pub const ALL: [Action; 5] = [
        Action::View,
        Action::Create,
        Action::Edit,
        Action::Delete,
        Action::Publish,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Action::View => "view",
            Action::Create => "create",
            Action::Edit => "edit",
            Action::Delete => "delete",
            Action::Publish => "publish",
        }
    }
}

/// Access to one field. Ordered: `None < Read < Write`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FieldAccess {
    /// Hidden: not shown, not in revisions, not writable.
    None,
    /// Shown, not writable.
    Read,
    /// Shown and writable (the default).
    #[default]
    Write,
}

impl FieldAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            FieldAccess::None => "none",
            FieldAccess::Read => "read",
            FieldAccess::Write => "write",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(FieldAccess::None),
            "read" => Some(FieldAccess::Read),
            "write" => Some(FieldAccess::Write),
            _ => None,
        }
    }
}

/// A role's rights on one content type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeGrant {
    #[serde(default)]
    pub view: bool,
    #[serde(default)]
    pub create: bool,
    #[serde(default)]
    pub edit: bool,
    #[serde(default)]
    pub delete: bool,
    #[serde(default)]
    pub publish: bool,
    /// Fields with less than write access.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, FieldAccess>,
}

impl TypeGrant {
    pub fn allows(&self, a: Action) -> bool {
        match a {
            Action::View => self.view,
            Action::Create => self.create,
            Action::Edit => self.edit,
            Action::Delete => self.delete,
            Action::Publish => self.publish,
        }
    }

    fn set(&mut self, a: Action, on: bool) {
        match a {
            Action::View => self.view = on,
            Action::Create => self.create = on,
            Action::Edit => self.edit = on,
            Action::Delete => self.delete = on,
            Action::Publish => self.publish = on,
        }
    }

    /// Union with another grant (most permissive wins).
    fn union(&mut self, other: &TypeGrant) {
        // A field restricted in only one of the grants is as open as the
        // other grant leaves it (absent = write).
        let names: Vec<String> = self
            .fields
            .keys()
            .chain(other.fields.keys())
            .cloned()
            .collect();
        // A grant that cannot write at all contributes at most `read`, so
        // a view-only role does not open fields another role restricts.
        let eff = |g: &TypeGrant, n: &str| {
            let l = g.fields.get(n).copied().unwrap_or_default();
            if g.edit || g.create {
                l
            } else {
                l.min(FieldAccess::Read)
            }
        };
        let mut merged = BTreeMap::new();
        for n in names {
            let m = eff(self, &n).max(eff(other, &n));
            if m != FieldAccess::Write {
                merged.insert(n, m);
            }
        }
        self.fields = merged;
        for a in Action::ALL {
            self.set(a, self.allows(a) || other.allows(a));
        }
    }
}

/// What a role grants (stored as JSON in `engine_roles.grants`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grants {
    /// By content type; `*` applies to types without their own entry.
    #[serde(default)]
    pub types: BTreeMap<String, TypeGrant>,
    /// Rename and delete taxonomy terms.
    #[serde(default)]
    pub taxonomy: bool,
    /// Manage accounts and roles.
    #[serde(default)]
    pub users: bool,
    /// Manage forms and read their submissions (`forms` feature).
    #[serde(default)]
    pub forms: bool,
}

impl Grants {
    /// The grant for a type: its own entry, else `*`.
    pub fn for_type(&self, type_name: &str) -> Option<&TypeGrant> {
        self.types.get(type_name).or_else(|| self.types.get("*"))
    }
}

/// Rights an object grant gives on one item (or, summed up, on some
/// items of a type): a small set of [`Action`]s.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ObjectActions(u8);

impl ObjectActions {
    pub const NONE: ObjectActions = ObjectActions(0);

    fn bit(a: Action) -> u8 {
        match a {
            Action::View => 1,
            Action::Edit => 2,
            Action::Publish => 4,
            Action::Delete => 8,
            // Creating is a right on the type, never on one item.
            Action::Create => 0,
        }
    }

    /// From the four flags of a grant row; any right implies `view`.
    pub fn from_flags(view: bool, edit: bool, publish: bool, delete: bool) -> ObjectActions {
        let mut b = 0;
        for (on, a) in [
            (view, Action::View),
            (edit, Action::Edit),
            (publish, Action::Publish),
            (delete, Action::Delete),
        ] {
            if on {
                b |= Self::bit(a);
            }
        }
        if b != 0 {
            b |= 1;
        }
        ObjectActions(b)
    }

    pub fn has(self, a: Action) -> bool {
        let b = Self::bit(a);
        b != 0 && self.0 & b == b
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn union(self, other: ObjectActions) -> ObjectActions {
        ObjectActions(self.0 | other.0)
    }

    /// The actions' names (`view`, `edit`...).
    pub fn names(self) -> Vec<&'static str> {
        [Action::View, Action::Edit, Action::Publish, Action::Delete]
            .into_iter()
            .filter(|a| self.has(*a))
            .map(Action::as_str)
            .collect()
    }
}

/// How much of the back end a role administers (R14). Privileged roles
/// never edit content: their accounts are separate from content accounts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Privilege {
    /// Content roles (editor, contributor, member, made in the admin).
    #[default]
    None,
    /// Components, templates, themes.
    Developer,
    /// Site settings, components, accounts below administrator.
    Admin,
    /// Also security policy, the control room, privileged roles.
    SuperAdmin,
}

impl Privilege {
    pub fn parse(s: Option<&str>) -> Privilege {
        match s {
            Some("super_admin") => Privilege::SuperAdmin,
            Some("admin") => Privilege::Admin,
            Some("developer") => Privilege::Developer,
            _ => Privilege::None,
        }
    }

    pub fn is_privileged(self) -> bool {
        self != Privilege::None
    }

    /// Administers settings and accounts (`engine_roles.is_admin`).
    pub fn is_admin(self) -> bool {
        self >= Privilege::Admin
    }
}

/// The effective rights of one user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    /// Administers settings and accounts (super-admin, admin; every
    /// account without `roles`).
    admin: bool,
    /// The highest privileged role held.
    privilege: Privilege,
    /// Every content action on every type: only without `roles`, where
    /// one account does everything.
    all_content: bool,
    /// The account held the old all-powerful `admin` role before the
    /// role set (R14) and must choose its role on its next admin visit.
    pub role_choice_due: bool,
    /// The roles it may choose from when `role_choice_due`: the roles it
    /// held (D039), or the R14 choices for the old `admin`.
    pub role_choices: Vec<String>,
    /// The highest privilege among `role_choices`.
    pub(crate) choice_privilege: Privilege,
    grants: Grants,
    /// What its roles ask of its sessions (the strictest of several).
    pub policy: crate::SessionPolicy,
    /// Names of the roles this came from (for display).
    pub roles: Vec<String>,
    /// The account (object grants name accounts as well as roles).
    pub user_id: Option<i64>,
    /// For each type, what object grants give this user on *some* of its
    /// items (`roles` feature; see `engine_auth::objects`): which types
    /// the admin shows them, and whether a list must be filtered.
    pub objects: BTreeMap<String, ObjectActions>,
    /// Fields of the one item at hand that nobody may change here,
    /// whatever their role: a library's, in a local copy (D055).
    held: Option<(String, Vec<String>)>,
}

impl Access {
    /// Everything, content included (every account without `roles`).
    pub fn full() -> Self {
        Access {
            admin: true,
            privilege: Privilege::SuperAdmin,
            all_content: true,
            grants: Grants::default(),
            roles: vec!["admin".into()],
            user_id: None,
            objects: BTreeMap::new(),
            held: None,
            role_choice_due: false,
            role_choices: Vec::new(),
            choice_privilege: Privilege::None,
            policy: crate::SessionPolicy::default(),
        }
    }

    /// Nothing.
    pub fn none() -> Self {
        Access::default()
    }

    /// Combine roles: `(name, privilege, grants)`. A privileged role takes
    /// every content right away: privileged accounts administer the back
    /// end and never edit content (R14).
    pub fn from_roles<'a>(
        roles: impl IntoIterator<Item = (&'a str, Privilege, &'a Grants)>,
    ) -> Self {
        let mut acc = Access::none();
        let mut types: BTreeMap<String, TypeGrant> = BTreeMap::new();
        let mut wildcards: Vec<&Grants> = Vec::new();
        let mut all: Vec<&Grants> = Vec::new();
        for (name, privilege, g) in roles {
            acc.roles.push(name.to_string());
            acc.admin |= privilege.is_admin();
            acc.privilege = acc.privilege.max(privilege);
            acc.grants.taxonomy |= g.taxonomy;
            acc.grants.users |= g.users;
            acc.grants.forms |= g.forms;
            all.push(g);
            if g.types.contains_key("*") {
                wildcards.push(g);
            }
        }
        // Resolve every named type per role first (a role's own entry
        // replaces its `*`), then union across roles.
        let mut names: Vec<&String> = all.iter().flat_map(|g| g.types.keys()).collect();
        names.sort();
        names.dedup();
        for n in names.into_iter().filter(|n| n.as_str() != "*") {
            let mut merged: Option<TypeGrant> = None;
            for g in &all {
                if let Some(tg) = g.for_type(n) {
                    match &mut merged {
                        Some(m) => m.union(tg),
                        None => merged = Some(tg.clone()),
                    }
                }
            }
            if let Some(m) = merged {
                types.insert(n.clone(), m);
            }
        }
        let mut star: Option<TypeGrant> = None;
        for g in wildcards {
            let tg = &g.types["*"];
            match &mut star {
                Some(s) => s.union(tg),
                None => star = Some(tg.clone()),
            }
        }
        if let Some(s) = star {
            types.insert("*".into(), s);
        }
        acc.grants.types = types;
        if acc.privilege.is_privileged() {
            acc.grants = Grants {
                users: acc.grants.users,
                forms: acc.grants.forms,
                ..Grants::default()
            };
        }
        acc
    }

    /// Administers settings and accounts: super-admin or admin.
    pub fn is_admin(&self) -> bool {
        self.admin
    }

    pub fn privilege(&self) -> Privilege {
        self.privilege
    }

    /// Super-admin, admin or developer: passkeys only, and role changes
    /// need a second person or a second credential.
    pub fn is_privileged(&self) -> bool {
        self.privilege.is_privileged()
    }

    /// Privileged, or may become so by its own choice of role
    /// (`role_choices`): what every rule on signing in asks. Such an
    /// account has only its lowest role's rights until it chooses, but a
    /// sign-in too weak for the role must not get to choose it (D056).
    pub fn signs_in_as_privileged(&self) -> bool {
        self.protected_as().is_privileged()
    }

    /// The highest privilege it holds or may still choose: what every rule
    /// on one account changing another asks of the one changed (D039).
    /// Whoever takes over an undecided account gets to choose.
    pub fn protected_as(&self) -> Privilege {
        self.privilege.max(self.choice_privilege)
    }

    /// Security policy, the control room, granting privileged roles.
    pub fn is_super_admin(&self) -> bool {
        self.privilege == Privilege::SuperAdmin
    }

    /// Build work that can be handed to a third party (D039):
    /// components, themes, styles, content models, form definitions and
    /// embeds. Developer, admin and super-admin. Never the site's
    /// operations or personal data: jobs, webhooks, redirects, form
    /// submissions, settings, users, security and audit stay with
    /// [`Access::can_operate`].
    pub fn can_develop(&self) -> bool {
        self.privilege.is_privileged()
    }

    /// Keep the site in trust (D039): the job queue, webhooks, redirects,
    /// site settings. Admin and super-admin (and every account without
    /// `roles`); never a developer.
    pub fn can_operate(&self) -> bool {
        self.admin
    }

    /// Every item of every type, no per-item filter.
    pub fn sees_all_content(&self) -> bool {
        self.all_content
    }

    /// Whether `a` is allowed on some item of the type: by a role, or by
    /// an object grant on at least one item.
    pub fn can_some(&self, type_name: &str, a: Action) -> bool {
        self.can(type_name, a)
            || self
                .objects
                .get(type_name)
                .is_some_and(|o| o.has(a) && o.has(Action::View))
    }

    /// Whether `a` is allowed on one item that the user's object grants
    /// give `item` on.
    pub fn can_item(&self, type_name: &str, a: Action, item: ObjectActions) -> bool {
        self.can(type_name, a) || (item.has(a) && item.has(Action::View))
    }

    /// Whether a list of the type must be limited to the items object
    /// grants open (the roles do not let the user see the whole type).
    pub fn needs_item_filter(&self, type_name: &str) -> bool {
        !self.can(type_name, Action::View)
    }

    /// These rights for one item: the type's rights plus what the user's
    /// object grants give on it (`item`). With a grant to edit, every
    /// field the type's rights do not restrict is writable.
    pub fn for_item(&self, type_name: &str, item: ObjectActions) -> Access {
        if self.all_content || item.is_empty() {
            return self.clone();
        }
        let mut acc = self.clone();
        let mut g = self.grants.for_type(type_name).cloned().unwrap_or_default();
        for a in [Action::View, Action::Edit, Action::Publish, Action::Delete] {
            if item.has(a) {
                g.set(a, true);
            }
        }
        acc.grants.types.insert(type_name.to_string(), g);
        acc
    }

    fn grant(&self, type_name: &str) -> Option<&TypeGrant> {
        self.grants.for_type(type_name)
    }

    /// Whether the user may do `a` on items of `type_name`. Every action
    /// needs `view`.
    pub fn can(&self, type_name: &str, a: Action) -> bool {
        self.all_content || self.grant(type_name).is_some_and(|g| g.view && g.allows(a))
    }

    /// These rights with `fields` of the item at hand read-only.
    pub fn holding(mut self, type_name: &str, fields: Vec<String>) -> Access {
        self.held = Some((type_name.to_string(), fields));
        self
    }

    /// Access to a field when doing `a` (`Create` or `Edit`; anything else
    /// is read-only at most).
    pub fn field(&self, type_name: &str, field: &str, a: Action) -> FieldAccess {
        let level = self.role_field(type_name, field, a);
        match &self.held {
            Some((t, f)) if t == type_name && f.iter().any(|x| x == field) => {
                level.min(FieldAccess::Read)
            }
            _ => level,
        }
    }

    /// Whether the roles alone would let it edit the field, held or not.
    pub fn role_may_write(&self, type_name: &str, field: &str) -> bool {
        self.role_field(type_name, field, Action::Edit) == FieldAccess::Write
    }

    /// What the roles alone say, whatever is held.
    fn role_field(&self, type_name: &str, field: &str, a: Action) -> FieldAccess {
        if self.all_content {
            return FieldAccess::Write;
        }
        let Some(g) = self.grant(type_name).filter(|g| g.view) else {
            return FieldAccess::None;
        };
        let level = g.fields.get(field).copied().unwrap_or_default();
        let writable = matches!(a, Action::Create | Action::Edit) && g.allows(a);
        if writable {
            level
        } else {
            level.min(FieldAccess::Read)
        }
    }

    pub fn can_manage_taxonomy(&self) -> bool {
        self.all_content || self.grants.taxonomy
    }

    pub fn can_manage_users(&self) -> bool {
        self.admin || self.grants.users
    }

    /// Read and moderate submissions (which hold personal data). Never a
    /// developer (D039).
    pub fn can_manage_forms(&self) -> bool {
        self.admin || self.grants.forms
    }

    /// Build and change form definitions: whoever reads submissions, and
    /// developers (D039), who never see the submissions themselves.
    pub fn can_edit_forms(&self) -> bool {
        self.can_manage_forms() || self.can_develop()
    }

    /// Use the media library: upload, describe and delete files. Anyone who
    /// may create or edit some content type (pages need pictures).
    pub fn can_manage_media(&self) -> bool {
        self.all_content
            || self
                .grants
                .types
                .values()
                .any(|g| g.view && (g.create || g.edit))
    }

    /// Whether the admin has anything to show this user. Until an account
    /// that may choose a privileged role has chosen, that is the choice.
    pub fn can_use_admin(&self) -> bool {
        self.admin
            || self.signs_in_as_privileged()
            || self.grants.taxonomy
            || self.grants.users
            || self.grants.forms
            || self.grants.types.values().any(|g| g.view)
            || self.objects.values().any(|o| o.has(Action::View))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants(json: &str) -> Grants {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn full_and_none() {
        let f = Access::full();
        assert!(f.can("article", Action::Delete));
        assert_eq!(f.field("article", "x", Action::Edit), FieldAccess::Write);
        assert!(f.can_manage_users() && f.can_use_admin());
        let n = Access::none();
        assert!(!n.can("article", Action::View));
        assert_eq!(n.field("article", "x", Action::Edit), FieldAccess::None);
        assert!(!n.can_use_admin());
    }

    #[test]
    fn wildcard_type_override_and_fields() {
        let editor = grants(r#"{"types": {"*": {"view": true, "edit": true, "create": true}}}"#);
        let restricted = grants(
            r#"{"types": {"article": {"view": true, "edit": true,
                 "fields": {"author": "read", "notes": "none"}}}}"#,
        );
        let a = Access::from_roles([("contributor", Privilege::None, &restricted)]);
        assert!(a.can("article", Action::Edit));
        assert!(!a.can("article", Action::Publish));
        assert!(!a.can("author", Action::View));
        assert_eq!(
            a.field("article", "title", Action::Edit),
            FieldAccess::Write
        );
        assert_eq!(
            a.field("article", "author", Action::Edit),
            FieldAccess::Read
        );
        assert_eq!(a.field("article", "notes", Action::Edit), FieldAccess::None);
        assert_eq!(
            a.field("article", "title", Action::Create),
            FieldAccess::Read,
            "no create right"
        );
        // Union: the editor role leaves `author` writable.
        let both = Access::from_roles([
            ("contributor", Privilege::None, &restricted),
            ("editor", Privilege::None, &editor),
        ]);
        assert_eq!(
            both.field("article", "author", Action::Edit),
            FieldAccess::Write
        );
        assert!(both.can("author", Action::Create));
        assert_eq!(both.roles, ["contributor", "editor"]);
    }

    #[test]
    fn own_entry_replaces_wildcard_within_a_role() {
        let g = grants(
            r#"{"types": {"*": {"view": true, "edit": true},
                          "settings": {"view": true}}, "taxonomy": true}"#,
        );
        let a = Access::from_roles([("r", Privilege::None, &g)]);
        assert!(a.can("article", Action::Edit));
        assert!(!a.can("settings", Action::Edit));
        assert_eq!(
            a.field("settings", "tagline", Action::Edit),
            FieldAccess::Read
        );
        assert!(a.can_manage_taxonomy() && !a.can_manage_users());
        assert!(serde_json::from_str::<Grants>(r#"{"typo": 1}"#).is_err());
    }

    #[test]
    fn privileged_roles_never_edit_content() {
        let editor = grants(r#"{"types": {"*": {"view": true, "edit": true}}, "taxonomy": true}"#);
        let none = Grants::default();
        let admin = Access::from_roles([
            ("admin", Privilege::Admin, &none),
            ("editor", Privilege::None, &editor),
        ]);
        assert!(admin.is_admin() && admin.is_privileged() && !admin.is_super_admin());
        assert!(admin.can_use_admin() && admin.can_manage_users());
        assert!(!admin.can("article", Action::View));
        assert!(!admin.can_manage_taxonomy() && !admin.can_manage_media());
        assert!(!admin.sees_all_content());
        let dev = Access::from_roles([("developer", Privilege::Developer, &none)]);
        assert!(dev.can_use_admin() && dev.can_develop() && !dev.is_admin());
        assert!(!dev.can_manage_users() && !dev.can("article", Action::View));
        // D039: a developer builds (models, form definitions) but never
        // operates the site or reads personal data.
        assert!(dev.can_edit_forms() && !dev.can_manage_forms());
        assert!(!dev.can_operate() && !dev.is_super_admin());
        assert!(admin.can_operate() && admin.can_develop() && admin.can_edit_forms());
        assert!(admin.can_manage_forms());
        let sup = Access::from_roles([("super_admin", Privilege::SuperAdmin, &none)]);
        assert!(sup.is_super_admin() && sup.is_admin());
        // Without `roles`, the one kind of account does everything.
        assert!(Access::full().can("article", Action::Publish) && Access::full().is_super_admin());
    }
}
