//! `engine media`: add files to the library from the command line (seeding
//! a site, scripts) and list them. Uploads go through the same checks as
//! the admin's (content sniffing, limits, metadata stripping).

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Subcommand;
use engine_core::builder;
use engine_media::{MediaConfig, MediaStore, Upload};

use crate::SiteArg;

#[derive(Subcommand)]
pub enum MediaCmd {
    /// Add a file (JPEG, PNG, GIF, WebP or PDF) and print its number.
    Add {
        #[command(flatten)]
        site: SiteArg,
        /// The file to add.
        file: PathBuf,
        /// Description (alt text).
        #[arg(long, default_value = "")]
        alt: String,
    },
    /// Read every content item again to see which files it uses. Saves keep
    /// this index current; run it after changing items directly in SQL.
    #[cfg(feature = "content")]
    Reindex {
        #[command(flatten)]
        site: SiteArg,
    },
    /// List the library, newest first.
    List {
        #[command(flatten)]
        site: SiteArg,
        #[arg(long, default_value_t = 50)]
        limit: i64,
    },
}

/// What the usage index ("Where is this used") reads of the content types.
#[cfg(feature = "content")]
pub(crate) fn layout(
    reg: &engine_content::Registry,
    cfg: &engine_core::config::SiteConfig,
) -> engine_media::usage::Layout {
    use engine_content::types::FieldKind;
    use engine_media::usage::{Layout, TypeLayout};
    let names = |fields: &[engine_content::types::FieldDef], kinds: &[FieldKind]| {
        fields
            .iter()
            .filter(|f| kinds.contains(&f.kind))
            .map(|f| f.name.clone())
            .collect()
    };
    const TEXT: &[FieldKind] = &[
        FieldKind::Text,
        FieldKind::Markdown,
        FieldKind::Url,
        FieldKind::Blocks,
    ];
    Layout {
        types: reg
            .types()
            .map(|t| {
                let l = TypeLayout {
                    table: t.table(),
                    media: names(&t.fields, &[FieldKind::Media]),
                    text: names(&t.fields, TEXT),
                };
                (t.name.clone(), l)
            })
            .collect(),
        blocks: reg
            .blocks()
            .map(|b| (b.name.clone(), names(&b.fields, &[FieldKind::Media])))
            .collect(),
        base_url: cfg.site.base_url.clone(),
        staged: "engine_staged_drafts".into(),
    }
}

/// The site's media store on its database.
pub fn store(site: &std::path::Path, db: &engine_db::Db) -> Result<MediaStore> {
    let (cfg, _) = builder::load_config(site)?;
    let mc = MediaConfig::from_site(cfg.media.as_ref())?;
    let dir = mc.dir_for(site);
    let uc = mc.user_content_url.is_some();
    #[allow(unused_mut)]
    let mut store = MediaStore::new(db.clone(), mc, dir);
    // Links to the user-content origin are signed with a key from the
    // site key, under a label of their own.
    if uc {
        let key = crate::ops::site_key(site)?.with_context(|| {
            "[media] user_content_url signs its links with the site key: set \
             ENGINE_SECRET_KEY or [auth] secret_key_file"
        })?;
        store = store.with_user_content_key(key.derive(b"hammerwright user content v1"));
    }
    #[cfg(feature = "content")]
    {
        let reg = engine_content::Registry::load(site)?;
        store = store.with_usage(layout(&reg, &cfg));
    }
    // With a bucket target, public files go to its `media/` too.
    #[cfg(feature = "s3")]
    if let Some(s3) = crate::s3::open(site, &cfg)? {
        store = store.with_public_storage(std::sync::Arc::new(crate::s3::BucketMedia(s3)));
    }
    Ok(store)
}

pub fn media_cmd(cmd: MediaCmd) -> Result<()> {
    match cmd {
        MediaCmd::Add { site, file, alt } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            let store = store(&site.site, &c.db)?;
            let bytes =
                std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let m =
                c.rt.block_on(store.upload(Upload {
                    bytes: &bytes,
                    filename: &name,
                    alt: &alt,
                    private: false,
                    uploaded_by: None,
                    upload_id: None,
                }))
                .map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
            println!(
                "Added #{} {} ({} copies){}",
                m.id,
                m.url().unwrap_or_default(),
                m.variants.len(),
                if m.width.is_some() {
                    format!(", {}×{}", m.width.unwrap_or(0), m.height.unwrap_or(0))
                } else {
                    String::new()
                }
            );
        }
        #[cfg(feature = "content")]
        MediaCmd::Reindex { site } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            let n = c.rt.block_on(store(&site.site, &c.db)?.rebuild_usage())?;
            println!("Media usage index: {n} use(s).");
        }
        MediaCmd::List { site, limit } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            let store = store(&site.site, &c.db)?;
            for m in c.rt.block_on(store.list(false, None, limit, 0))? {
                println!(
                    "#{:<5} {:<40} {:<16} {}",
                    m.id,
                    m.url().unwrap_or_default(),
                    m.mime,
                    m.alt
                );
            }
        }
    }
    Ok(())
}
