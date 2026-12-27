//! Items that are local copies of a library's (spec v1.2, D055): which of
//! their fields a save here may change. The rest of sharing (bundles,
//! import, overrides) is `engine_admin::sharing`; this is only the rule
//! every save path meets in [`crate::store::Batch::save`].

use engine_db::Exec;
use serde_json::Value as Json;

use crate::store::SaveError;
use crate::value::ValidationErrors;

/// The fields of one item that come from a library and are not
/// overridden here.
#[derive(Debug)]
pub struct Held {
    pub library: String,
    pub fields: Vec<String>,
}

/// The held fields of item `id`; `None` for this site's own items (one
/// index lookup).
pub async fn held(ex: impl Exec, type_name: &str, id: i64) -> Result<Option<Held>, sqlx::Error> {
    let row: Option<(String, Vec<String>)> = engine_db::query(
        "SELECT l.name, ARRAY(SELECT k FROM jsonb_object_keys(i.fields) AS k
                              WHERE k <> ALL (i.overrides))
         FROM engine_share_items i JOIN engine_share_libraries l ON l.cell = i.library
         WHERE i.item_type = $1 AND i.item_id = $2",
    )
    .bind(type_name)
    .bind(id)
    .fetch_optional(ex)
    .await?;
    Ok(row.map(|(library, fields)| Held { library, fields }))
}

impl Held {
    /// Refuse a save that changed a held field.
    pub(crate) fn check(
        &self,
        before: &[(String, Json)],
        after: &[(String, Json)],
    ) -> Result<(), SaveError> {
        let mut errors = ValidationErrors::default();
        for (name, v) in after {
            if self.fields.contains(name) && !before.iter().any(|(n, b)| n == name && b == v) {
                errors.push(
                    name,
                    format!(
                        "comes from the library `{}` and is read-only here: override this \
                         field under Shared content first",
                        self.library
                    ),
                );
            }
        }
        match errors.is_empty() {
            true => Ok(()),
            false => Err(SaveError::Invalid(errors)),
        }
    }
}
