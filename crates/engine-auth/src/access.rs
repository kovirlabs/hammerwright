//! What a signed-in user may do: per content type actions, per-field
//! access, taxonomy and user management.
//!
//! [`Access`] is always compiled. With the `roles` feature it is the union of
//! the user's roles' [`Grants`]; without it every active account gets
//! [`Access::full`]. The admin checks it on every request, server-side,
//! whatever the form showed.

use std::collections::BTreeMap;

use engine_core::scope::Scope;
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
    /// The sections and languages all of the above is limited to (`None`:
    /// the whole type). Absent from the JSON of a role without limits, and
    /// a key an engine from before limits does not know: with
    /// `deny_unknown_fields` it refuses the role's accounts during a
    /// rolling deploy instead of reading the role as unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<Scope>,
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

    /// Union with another grant (most permissive wins). An account holds
    /// one role (D039), so two different limits never meet in practice;
    /// if they did, one grant could not say which rights go with which
    /// limit, so a limited grant then adds nothing.
    fn union(&mut self, other: &TypeGrant) {
        if self.only != other.only {
            match (&self.only, &other.only) {
                (None, _) => {}
                (_, None) => *self = other.clone(),
                _ => *self = TypeGrant::default(),
            }
            return;
        }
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
    /// After [`Access::for_item`] or [`Access::for_new`]: the type and the
    /// roles' own grant on it, which still decides about its other items.
    roles_grant: Option<(String, Option<TypeGrant>)>,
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
            roles_grant: None,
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

    /// Whether the account holds the role `name`, also one of several it has
    /// still to choose from.
    pub fn holds(&self, name: &str) -> bool {
        self.roles
            .iter()
            .chain(&self.role_choices)
            .any(|r| r == name)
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

    /// What the roles alone grant on the type, whatever item these rights
    /// were narrowed to.
    fn by_role(&self, type_name: &str) -> Option<&TypeGrant> {
        match &self.roles_grant {
            Some((t, g)) if t == type_name => g.as_ref(),
            _ => self.grant(type_name),
        }
    }

    /// The part of the type the role is limited to, if it is.
    pub fn limit(&self, type_name: &str) -> Option<&Scope> {
        if self.all_content {
            return None;
        }
        self.by_role(type_name)?.only.as_ref()
    }

    /// Whether the roles allow `a` on the type, or on the part of it they
    /// are limited to ([`Access::limit`]): what decides whether to offer
    /// something, never whether an item may be touched.
    pub fn role_can(&self, type_name: &str, a: Action) -> bool {
        self.all_content
            || self
                .by_role(type_name)
                .is_some_and(|g| g.view && g.allows(a))
    }

    /// Whether the roles allow `a` on every item of the type.
    pub fn can_all(&self, type_name: &str, a: Action) -> bool {
        self.role_can(type_name, a) && self.limit(type_name).is_none()
    }

    /// Whether `a` is allowed on some item of the type: by a role, or by
    /// an object grant on at least one item.
    pub fn can_some(&self, type_name: &str, a: Action) -> bool {
        self.role_can(type_name, a)
            || self
                .objects
                .get(type_name)
                .is_some_and(|o| o.has(a) && o.has(Action::View))
    }

    /// Whether `a` is allowed on one item that the user's object grants
    /// give `item` on; `covered` says whether the role's limits cover it.
    pub fn can_item(
        &self,
        type_name: &str,
        a: Action,
        item: ObjectActions,
        covered: impl FnOnce(&Scope) -> bool,
    ) -> bool {
        self.for_item(type_name, item, covered).can(type_name, a)
    }

    /// Whether a list of the type must be limited to some items: those the
    /// role's limits cover and those object grants open.
    pub fn needs_item_filter(&self, type_name: &str) -> bool {
        !self.can_all(type_name, Action::View)
    }

    /// These rights for one item: the role's rights, if its limits cover
    /// the item (`covered`, only asked when there are limits), plus what
    /// the user's object grants give on it (`item`). With a grant to edit,
    /// every field the type's rights do not restrict is writable.
    pub fn for_item(
        &self,
        type_name: &str,
        item: ObjectActions,
        covered: impl FnOnce(&Scope) -> bool,
    ) -> Access {
        let own = self.by_role(type_name).cloned();
        let limit = own.as_ref().and_then(|g| g.only.as_ref());
        if self.all_content || (item.is_empty() && limit.is_none() && self.roles_grant.is_none()) {
            return self.clone();
        }
        let within = limit.is_none_or(covered);
        let mut g = match own.clone().unwrap_or_default() {
            g if within => g,
            // Only its field rules: a grant on the item opens no field the
            // role hides.
            g => TypeGrant {
                fields: g.fields,
                ..TypeGrant::default()
            },
        };
        g.only = None;
        for a in [Action::View, Action::Edit, Action::Publish, Action::Delete] {
            if item.has(a) {
                g.set(a, true);
            }
        }
        self.narrowed(type_name, own, g)
    }

    /// These rights for a new item of the type. A limited role may create
    /// inside its limits: the save must carry them (`Changes::within` in
    /// `engine-content`), which checks the item as it is stored.
    pub fn for_new(&self, type_name: &str) -> Access {
        let own = self.by_role(type_name).cloned();
        let Some(mut g) = own.clone().filter(|g| g.only.is_some()) else {
            return self.clone();
        };
        g.only = None;
        self.narrowed(type_name, own, g)
    }

    fn narrowed(&self, type_name: &str, own: Option<TypeGrant>, now: TypeGrant) -> Access {
        let mut acc = self.clone();
        acc.roles_grant = Some((type_name.to_string(), own));
        acc.grants.types.insert(type_name.to_string(), now);
        acc
    }

    fn grant(&self, type_name: &str) -> Option<&TypeGrant> {
        self.grants.for_type(type_name)
    }

    /// Whether the user may do `a` on any item of `type_name`, or on the
    /// one item these rights are for ([`Access::for_item`]). Every action
    /// needs `view`. A role limited to part of the type is refused here
    /// until the item is known, so code that does not ask about the item
    /// refuses such a role instead of ignoring its limits.
    pub fn can(&self, type_name: &str, a: Action) -> bool {
        self.all_content
            || self
                .grant(type_name)
                .is_some_and(|g| g.view && g.allows(a) && g.only.is_none())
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

    const NEWS: &str = r#"{"types": {"article": {"view": true, "edit": true, "create": true,
        "fields": {"notes": "none"},
        "only": {"sections": ["path:/news"], "locales": ["de"]}}}}"#;

    #[test]
    fn a_limited_role_is_refused_until_the_item_is_known() {
        let g = grants(NEWS);
        let a = Access::from_roles([("news", Privilege::None, &g)]);
        assert!(!a.can("article", Action::View) && !a.can("article", Action::Create));
        assert!(a.can_some("article", Action::Edit) && a.role_can("article", Action::Create));
        assert!(!a.role_can("article", Action::Delete));
        assert!(a.needs_item_filter("article"));
        assert_eq!(a.limit("article").unwrap().locales, ["de"]);

        let inside = a.for_item("article", ObjectActions::NONE, |_| true);
        assert!(inside.can("article", Action::Edit) && !inside.can("article", Action::Delete));
        // Narrowed to one item, lists of the type stay limited.
        assert!(inside.needs_item_filter("article") && inside.limit("article").is_some());
        let outside = a.for_item("article", ObjectActions::NONE, |_| false);
        assert!(!outside.can("article", Action::View));
        // Narrowing again starts from the role, not from the last item.
        let again = inside.for_item("article", ObjectActions::NONE, |_| false);
        assert!(!again.can("article", Action::View));
        let new = a.for_new("article");
        assert!(new.can("article", Action::Create) && new.limit("article").is_some());
    }

    #[test]
    fn object_grants_add_to_a_limited_role_on_one_item() {
        let g = grants(NEWS);
        let a = Access::from_roles([("news", Privilege::None, &g)]);
        let publish = ObjectActions::from_flags(true, false, true, false);
        // Outside the limits: exactly what the grant gives.
        let out = a.for_item("article", publish, |_| false);
        assert!(out.can("article", Action::View) && out.can("article", Action::Publish));
        assert!(!out.can("article", Action::Edit));
        assert_eq!(
            out.field("article", "notes", Action::View),
            FieldAccess::None
        );
        // Inside: the role's rights and the grant's.
        let within = a.for_item("article", publish, |_| true);
        assert!(within.can("article", Action::Edit) && within.can("article", Action::Publish));
        assert!(a.can_item("article", Action::Publish, publish, |_| false));
        assert!(!a.can_item("article", Action::Edit, publish, |_| false));
    }

    #[test]
    fn differing_limits_never_widen() {
        let limited = grants(NEWS);
        let whole = grants(r#"{"types": {"article": {"view": true}}}"#);
        let other =
            grants(r#"{"types": {"article": {"view": true, "only": {"locales": ["fr"]}}}}"#);
        let a = Access::from_roles([
            ("news", Privilege::None, &limited),
            ("reader", Privilege::None, &whole),
        ]);
        assert!(a.can("article", Action::View) && !a.can_some("article", Action::Edit));
        let b = Access::from_roles([
            ("news", Privilege::None, &limited),
            ("fr", Privilege::None, &other),
        ]);
        assert!(!b.can_some("article", Action::View));
    }

    /// What an engine from before limits does with such a role in a
    /// rolling deploy: its `TypeGrant` refuses the unknown key, so the
    /// account gets an error there and never the whole type.
    #[test]
    fn an_older_engine_refuses_a_limited_role() {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct Before {
            #[serde(default)]
            view: bool,
            #[serde(default)]
            create: bool,
            #[serde(default)]
            edit: bool,
            #[serde(default)]
            delete: bool,
            #[serde(default)]
            publish: bool,
            #[serde(default)]
            fields: BTreeMap<String, FieldAccess>,
        }
        let mut g = grants(NEWS).types["article"].clone();
        let json = |g: &TypeGrant| serde_json::to_string(g).unwrap();
        let e = serde_json::from_str::<Before>(&json(&g)).unwrap_err();
        assert!(e.to_string().contains("unknown field `only`"), "{e}");
        // A role without limits is stored as before.
        g.only = None;
        assert!(serde_json::from_str::<Before>(&json(&g)).is_ok());
        assert!(
            serde_json::from_str::<Grants>(
                r#"{"types": {"a": {"only": {"section": ["path:/x"]}}}}"#
            )
            .is_err()
        );
    }
}
