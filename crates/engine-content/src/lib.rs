//! Hammerwright's `content` feature: content types declared in `types/*.toml`,
//! stored in the site's database.
//!
//! * [`types`]: type and block definitions, validated strictly;
//! * [`schema`]: `engine types sync`, which turns type files into migrations;
//! * [`store`]: reading and saving items, with optimistic locking and a
//!   revision row in every save's transaction; taxonomy terms;
//! * [`value`]: input validation; [`slug`]: URL slugs;
//! * [`sanitize`]: safe rendering of stored Markdown and links;
//! * [`render`]: the [`render::ContentSite`] extension that gives templates
//!   `list_items()`, `get_item()`, `get_singleton()`, `list_terms()` and
//!   `render_block()`, and expands
//!   item and term routes;
//! * [`seed`]: `seed/*.toml` files;
//! * [`site`]: opening a site against its database.

pub mod csv;
pub mod exchange;
pub mod privacy_part;
pub mod quality;
pub mod redirects;
pub mod render;
pub mod retention;
pub mod sanitize;
pub mod schema;
pub mod scope;
pub mod seed;
pub mod shared;
pub mod site;
pub mod slug;
pub mod sql;
pub mod store;
pub mod types;
pub mod value;
pub mod values;
pub mod xliff;

use engine_db::Migration;

/// The model lifecycle the store runs every save through (validation
/// rules, hooks, the audit log, sinks), re-exported for the crates that
/// call the store.
pub use engine_lifecycle as lifecycle;
pub use render::ContentSite;
pub use site::ContentApp;
pub use store::{Changes, Item, Key, ListQuery, SaveError, Saved, Status, Store};
pub use types::Registry;

/// The `content` feature's own schema (revisions, terms, change log).
/// The content tables, after the lifecycle's (the audit log every save
/// writes to).
pub fn migrations() -> Vec<Migration> {
    let mut all = engine_lifecycle::migrations();
    all.extend(engine_db::records::migrations());
    all.extend([
        Migration::new(
            "content/0001_base",
            include_str!("../migrations/postgres/0001_base.sql"),
        ),
        Migration::new(
            "content/0002_term_index",
            include_str!("../migrations/postgres/0002_term_index.sql"),
        ),
        Migration::new(
            "content/0003_redirects",
            include_str!("../migrations/postgres/0003_redirects.sql"),
        ),
        Migration::new(
            "content/0004_records",
            include_str!("../migrations/postgres/0004_records.sql"),
        ),
        Migration::new(
            "content/0005_holds",
            include_str!("../migrations/postgres/0005_holds.sql"),
        ),
        Migration::new(
            "content/0006_translation_imports",
            include_str!("../migrations/postgres/0006_translation_imports.sql"),
        ),
        Migration::new(
            "content/0007_bundle_imports",
            include_str!("../migrations/postgres/0007_bundle_imports.sql"),
        ),
        Migration::new(
            "content/0008_staged_drafts",
            include_str!("../migrations/postgres/0008_staged_drafts.sql"),
        ),
        Migration::new(
            "content/0009_staged_versions",
            include_str!("../migrations/postgres/0009_staged_versions.sql"),
        ),
        Migration::new(
            "content/0010_sharing",
            include_str!("../migrations/postgres/0010_sharing.sql"),
        ),
        Migration::new(
            "content/0011_legal_holds",
            include_str!("../migrations/postgres/0011_legal_holds.sql"),
        ),
        Migration::new(
            "content/0012_archive",
            include_str!("../migrations/postgres/0012_archive.sql"),
        ),
    ]);
    all
}
