//! What a SCIM client may say (RFC 7643, RFC 7644), read into the few things
//! this engine keeps. Attribute names count in any case, and what the engine
//! has no place for (titles, phone numbers, the enterprise extension) is
//! passed over, as clients send all they have.

use serde_json::{Map, Value as Json};

use super::ScimError;

pub const USER: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
pub const GROUP: &str = "urn:ietf:params:scim:schemas:core:2.0:Group";
pub const PATCH: &str = "urn:ietf:params:scim:api:messages:2.0:PatchOp";

/// The most operations in one PATCH.
const MAX_OPERATIONS: usize = 1000;

/// What a request says about an account; `None`: nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserInput {
    /// The account's address.
    pub user_name: Option<String>,
    /// Empty: none any more.
    pub external_id: Option<String>,
    pub active: Option<bool>,
    display: Option<String>,
    formatted: Option<String>,
    given: Option<String>,
    family: Option<String>,
}

/// One change of a group, in the order asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupOp {
    Name(String),
    ExternalId(Option<String>),
    Add(Vec<i64>),
    Remove(Vec<i64>),
    /// These members and no others.
    Members(Vec<i64>),
}

fn value(detail: impl Into<String>) -> ScimError {
    ScimError::bad("invalidValue", detail)
}

fn path_error(path: &str) -> ScimError {
    ScimError::bad(
        "invalidPath",
        format!("`{path}` can't be changed like this"),
    )
}

fn text(name: &str, v: &Json) -> Result<String, ScimError> {
    match v {
        Json::String(s) => Ok(s.trim().to_string()),
        Json::Null => Ok(String::new()),
        _ => Err(value(format!("`{name}` must be a text"))),
    }
}

fn external_id(v: &Json) -> Result<String, ScimError> {
    let s = text("externalId", v)?;
    if s.chars().count() > 255 || s.chars().any(char::is_control) {
        return Err(value("`externalId` must be at most 255 characters"));
    }
    Ok(s)
}

/// `active` is a boolean; Entra ID sends the texts "True" and "False".
fn boolean(v: &Json) -> Result<bool, ScimError> {
    match v {
        Json::Bool(b) => Ok(*b),
        Json::String(s) if s.eq_ignore_ascii_case("true") => Ok(true),
        Json::String(s) if s.eq_ignore_ascii_case("false") => Ok(false),
        _ => Err(value("`active` must be true or false")),
    }
}

impl UserInput {
    /// Block the account, nothing else.
    pub fn block() -> UserInput {
        UserInput {
            active: Some(false),
            ..UserInput::default()
        }
    }

    /// The account's name: `displayName`, else the formatted name, else the
    /// given and family names when both are there. As much as an account
    /// holds.
    pub fn name(&self) -> Option<String> {
        let some = |v: &Option<String>| v.clone().filter(|s| !s.is_empty());
        let both = || Some(format!("{} {}", some(&self.given)?, some(&self.family)?));
        let name = some(&self.display)
            .or_else(|| some(&self.formatted))
            .or_else(both)
            .or_else(|| self.display.clone())?;
        let clean = name.chars().filter(|c| !c.is_control());
        Some(clean.take(100).collect())
    }

    fn set_name(&mut self, m: &Map<String, Json>) -> Result<(), ScimError> {
        for (k, v) in m {
            self.set(&format!("name.{k}"), v)?;
        }
        Ok(())
    }

    fn set(&mut self, path: &str, v: &Json) -> Result<(), ScimError> {
        let p = path.to_ascii_lowercase();
        let p = p
            .strip_prefix(&format!("{}:", USER.to_ascii_lowercase()))
            .unwrap_or(&p);
        match p {
            "username" => self.user_name = Some(text("userName", v)?),
            "externalid" => self.external_id = Some(external_id(v)?),
            "active" => self.active = Some(boolean(v)?),
            "displayname" => self.display = Some(text("displayName", v)?),
            "name.formatted" => self.formatted = Some(text("name.formatted", v)?),
            "name.givenname" => self.given = Some(text("name.givenName", v)?),
            "name.familyname" => self.family = Some(text("name.familyName", v)?),
            "name" => match v {
                Json::Object(m) => self.set_name(m)?,
                Json::Null => {}
                _ => return Err(value("`name` must be an object")),
            },
            _ => {}
        }
        Ok(())
    }

    fn set_all(&mut self, m: &Map<String, Json>) -> Result<(), ScimError> {
        m.iter().try_for_each(|(k, v)| self.set(k, v))
    }

    /// A whole resource (POST, PUT). What it leaves out stays as it is.
    pub fn resource(body: &Json) -> Result<UserInput, ScimError> {
        let mut u = UserInput::default();
        u.set_all(object(body)?)?;
        Ok(u)
    }

    pub fn patch(body: &Json) -> Result<UserInput, ScimError> {
        let mut u = UserInput::default();
        for op in operations(body)? {
            match (op.path, op.kind) {
                (None, Kind::Remove) => {
                    return Err(ScimError::bad("noTarget", "a remove needs a path"));
                }
                (None, _) => u.set_all(object(op.value)?)?,
                (Some(p), Kind::Remove) => match p.to_ascii_lowercase().as_str() {
                    "username" | "active" | "id" => return Err(path_error(p)),
                    "name" => {}
                    _ => u.set(p, &Json::Null)?,
                },
                (Some(p), _) if p.eq_ignore_ascii_case("id") => return Err(path_error(p)),
                (Some(p), _) => u.set(p, op.value)?,
            }
        }
        Ok(u)
    }
}

fn object(v: &Json) -> Result<&Map<String, Json>, ScimError> {
    v.as_object()
        .ok_or_else(|| ScimError::bad("invalidSyntax", "a JSON object is expected"))
}

/// The value of `name`, whatever the case of its letters.
fn get<'a>(m: &'a Map<String, Json>, name: &str) -> Option<&'a Json> {
    m.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Add,
    Remove,
    Replace,
}

struct Op<'a> {
    kind: Kind,
    path: Option<&'a str>,
    value: &'a Json,
}

fn operations(body: &Json) -> Result<Vec<Op<'_>>, ScimError> {
    let syntax = |d: &str| ScimError::bad("invalidSyntax", d);
    let m = object(body)?;
    let schemas = get(m, "schemas").and_then(Json::as_array);
    if !schemas.is_some_and(|s| s.iter().any(|s| s == PATCH)) {
        return Err(syntax("`schemas` must name the PatchOp message"));
    }
    let ops = get(m, "Operations")
        .and_then(Json::as_array)
        .filter(|o| !o.is_empty())
        .ok_or_else(|| syntax("`Operations` must be a list"))?;
    if ops.len() > MAX_OPERATIONS {
        return Err(ScimError::bad(
            "tooMany",
            format!("at most {MAX_OPERATIONS} operations in one request"),
        ));
    }
    ops.iter()
        .map(|o| {
            let o = object(o)?;
            let kind = get(o, "op").and_then(Json::as_str).unwrap_or("");
            let kind = match kind.to_ascii_lowercase().as_str() {
                "add" => Kind::Add,
                "remove" => Kind::Remove,
                "replace" => Kind::Replace,
                _ => return Err(syntax("`op` must be add, remove or replace")),
            };
            Ok(Op {
                kind,
                path: get(o, "path")
                    .and_then(Json::as_str)
                    .filter(|p| !p.is_empty()),
                value: get(o, "value").unwrap_or(&Json::Null),
            })
        })
        .collect()
}

pub fn id(s: &str) -> Option<i64> {
    // As this engine writes them: no `+1` or `01` for the same account.
    s.parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == s)
}

/// `[{"value": "<id>"}]`, one such object, or none.
fn members(v: &Json) -> Result<Vec<i64>, ScimError> {
    let list = match v {
        Json::Null => return Ok(Vec::new()),
        Json::Array(a) => a.as_slice(),
        one => std::slice::from_ref(one),
    };
    list.iter()
        .map(|m| {
            let m = object(m)?;
            if get(m, "type").is_some_and(|t| t == "Group") {
                return Err(value("a group in a group is not supported"));
            }
            let v = get(m, "value").and_then(Json::as_str).unwrap_or("");
            id(v).ok_or_else(|| value("a member's `value` must be the id of a user"))
        })
        .collect()
}

/// The id in `members[value eq "<id>"]`.
fn member_in_path(path: &str) -> Option<i64> {
    let inner = path
        .get(..8)
        .filter(|p| p.eq_ignore_ascii_case("members["))
        .and_then(|_| path[8..].strip_suffix(']'))?;
    match filter(inner).ok()? {
        (attr, v) if attr == "value" => id(&v),
        _ => None,
    }
}

fn group_attribute(ops: &mut Vec<GroupOp>, name: &str, v: &Json) -> Result<(), ScimError> {
    let n = name.to_ascii_lowercase();
    let n = n
        .strip_prefix(&format!("{}:", GROUP.to_ascii_lowercase()))
        .unwrap_or(&n);
    match n {
        "displayname" => {
            let name = text("displayName", v)?;
            if !crate::groups::valid_name(&name) {
                return Err(value("`displayName` must be 1 to 255 characters"));
            }
            ops.push(GroupOp::Name(name));
        }
        "externalid" => {
            let x = Some(external_id(v)?).filter(|x| !x.is_empty());
            ops.push(GroupOp::ExternalId(x));
        }
        "members" => ops.push(GroupOp::Members(members(v)?)),
        _ => {}
    }
    Ok(())
}

/// A whole group (POST, PUT). Without `members` they stay as they are.
pub fn group(body: &Json) -> Result<Vec<GroupOp>, ScimError> {
    let mut ops = Vec::new();
    for (k, v) in object(body)? {
        group_attribute(&mut ops, k, v)?;
    }
    Ok(ops)
}

pub fn group_patch(body: &Json) -> Result<Vec<GroupOp>, ScimError> {
    let mut out = Vec::new();
    for op in operations(body)? {
        let Some(path) = op.path else {
            if op.kind == Kind::Remove {
                return Err(ScimError::bad("noTarget", "a remove needs a path"));
            }
            for (k, v) in object(op.value)? {
                if op.kind == Kind::Add && k.eq_ignore_ascii_case("members") {
                    out.push(GroupOp::Add(members(v)?));
                } else {
                    group_attribute(&mut out, k, v)?;
                }
            }
            continue;
        };
        let whole = path.eq_ignore_ascii_case("members");
        match op.kind {
            Kind::Add if whole => out.push(GroupOp::Add(members(op.value)?)),
            // Entra ID names them in `value`; without one, everybody.
            Kind::Remove if whole => out.push(match op.value {
                Json::Null => GroupOp::Members(Vec::new()),
                v => GroupOp::Remove(members(v)?),
            }),
            Kind::Remove if path.eq_ignore_ascii_case("externalId") => {
                out.push(GroupOp::ExternalId(None));
            }
            Kind::Remove => match member_in_path(path) {
                Some(id) => out.push(GroupOp::Remove(vec![id])),
                None => return Err(path_error(path)),
            },
            _ if path.contains('[') || path.eq_ignore_ascii_case("id") => {
                return Err(path_error(path));
            }
            _ => group_attribute(&mut out, path, op.value)?,
        }
    }
    Ok(out)
}

/// `<attribute> eq "<value>"`, the attribute in lower case. Nothing else of
/// SCIM's filters: addresses are sealed, so there is nothing to search.
pub fn filter(s: &str) -> Result<(String, String), ScimError> {
    let refused = || {
        ScimError::bad(
            "invalidFilter",
            "the filters are `userName eq`, `externalId eq` and `id eq`, one at a time",
        )
    };
    let (attr, rest) = s.trim().split_once(' ').ok_or_else(refused)?;
    let (op, rest) = rest.trim_start().split_once(' ').ok_or_else(refused)?;
    if !op.eq_ignore_ascii_case("eq") {
        return Err(refused());
    }
    let v: String = serde_json::from_str(rest.trim()).map_err(|_| refused())?;
    Ok((attr.to_ascii_lowercase(), v))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn patch(ops: Json) -> Json {
        json!({ "schemas": [PATCH], "Operations": ops })
    }

    #[test]
    fn filters() {
        let ok = |s: &str| filter(s).unwrap();
        assert_eq!(
            ok(r#"userName eq "a\"b@x.org""#),
            ("username".into(), "a\"b@x.org".into())
        );
        assert_eq!(ok(r#" id  EQ  "7" "#), ("id".into(), "7".into()));
        for bad in [
            "",
            "userName",
            "userName pr",
            r#"userName co "a""#,
            r#"userName eq "a" and active eq true"#,
            r#"(userName eq "a")"#,
            "userName eq a",
            "id eq 7",
        ] {
            let e = filter(bad).unwrap_err();
            assert_eq!(e.kind, Some("invalidFilter"), "{bad}");
        }
    }

    #[test]
    fn users_as_clients_send_them() {
        // Okta deactivates with a value and no path, Entra ID with texts.
        let okta = patch(json!([{ "op": "replace", "value": { "active": false } }]));
        assert_eq!(UserInput::patch(&okta).unwrap().active, Some(false));
        let entra = patch(json!([
            { "op": "Replace", "path": "active", "value": "False" },
            { "op": "Add", "path": "name.givenName", "value": "Ada" },
            { "op": "Add", "path": "name.familyName", "value": "Lovelace" },
            { "op": "Add", "path": "emails[type eq \"work\"].value", "value": "x@y.org" },
        ]));
        let u = UserInput::patch(&entra).unwrap();
        assert_eq!(u.active, Some(false));
        assert_eq!(u.name().as_deref(), Some("Ada Lovelace"));
        assert_eq!(u.user_name, None);

        let whole = json!({
            "schemas": [USER], "USERNAME": "Ada@x.org", "externalId": "00u1",
            "name": { "formatted": "A. Lovelace", "givenName": "Ada" },
            "title": "Countess", "active": true,
        });
        let u = UserInput::resource(&whole).unwrap();
        assert_eq!(u.user_name.as_deref(), Some("Ada@x.org"));
        assert_eq!(u.name().as_deref(), Some("A. Lovelace"));
        // One part of a name says nothing about the whole.
        let part = patch(json!([{ "op": "replace", "path": "name.givenName", "value": "A" }]));
        assert_eq!(UserInput::patch(&part).unwrap().name(), None);
        for bad in [
            json!([{ "op": "remove", "path": "userName" }]),
            json!([{ "op": "replace", "path": "id", "value": "3" }]),
            json!([{ "op": "replace", "path": "active", "value": 1 }]),
            json!([{ "op": "remove" }]),
            json!([{ "op": "move", "path": "active" }]),
            json!([]),
        ] {
            assert!(UserInput::patch(&patch(bad.clone())).is_err(), "{bad}");
        }
        assert!(UserInput::patch(&json!({ "Operations": [{ "op": "add" }] })).is_err());
    }

    #[test]
    fn groups_as_clients_send_them() {
        let ops = group_patch(&patch(json!([
            { "op": "add", "path": "members", "value": [{ "value": "4" }, { "value": "5" }] },
            { "op": "remove", "path": "members[value eq \"4\"]" },
            { "op": "Remove", "path": "members", "value": [{ "value": "5" }] },
            { "op": "remove", "path": "members" },
            { "op": "replace", "value": { "id": "9", "displayName": "Staff" } },
        ])));
        assert_eq!(
            ops.unwrap(),
            [
                GroupOp::Add(vec![4, 5]),
                GroupOp::Remove(vec![4]),
                GroupOp::Remove(vec![5]),
                GroupOp::Members(vec![]),
                GroupOp::Name("Staff".into()),
            ]
        );
        for bad in [
            json!([{ "op": "remove", "path": "members[value eq \"x\"]" }]),
            json!([{ "op": "remove", "path": "members[display eq \"4\"]" }]),
            json!([{ "op": "remove", "path": "displayName" }]),
            json!([{ "op": "add", "path": "members", "value": [{ "value": "07" }] }]),
            json!([{ "op": "add", "path": "members", "value": [{ "value": "7", "type": "Group" }] }]),
            json!([{ "op": "replace", "path": "displayName", "value": "" }]),
        ] {
            assert!(group_patch(&patch(bad.clone())).is_err(), "{bad}");
        }
    }
}
