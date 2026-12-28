//! `engine env`: environment bundles, moving configuration and content
//! between a site's development, staging and production copies
//! (`engine_admin::environments`; docs "Environments").
//!
//! Both commands run on this site's own database and folder only (D012):
//! export reads this copy, import writes this copy. The bundle file is
//! carried between them by hand (or by a deploy pipeline).

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use engine_admin::environments::{self, Bundle, ExportSpec, Limits, Site};
use engine_content::store::Actor;

use crate::SiteArg;
use crate::db::connect;

#[derive(Subcommand)]
pub enum EnvCmd {
    /// Write a bundle of this site's configuration and/or content.
    Export {
        #[command(flatten)]
        site: SiteArg,
        /// The configuration: `all` (the default), `build` (types,
        /// components, templates, styles, design tokens, forms) or
        /// `operate` (flags, redirects, workflow definitions).
        #[arg(long, num_args = 0..=1, default_missing_value = "all", value_name = "PARTS")]
        config: Option<String>,
        /// Content: a type (`article`), chosen items (`article:a,b`) or a
        /// release (`release:<id>`). Repeat for more.
        #[arg(long, value_name = "TYPE|TYPE:SLUGS|release:ID")]
        content: Vec<String>,
        /// The bundle file to write.
        #[arg(short, long, default_value = "bundle.zip")]
        out: PathBuf,
    },
    /// Check a bundle against this site and print the diff (--dry-run),
    /// or apply it in one transaction (--apply).
    Import {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "BUNDLE")]
        bundle: PathBuf,
        /// Print what would change; change nothing.
        #[arg(long, conflicts_with = "apply", required_unless_present = "apply")]
        dry_run: bool,
        /// Apply it.
        #[arg(long)]
        apply: bool,
        /// Also replace drafts edited here after the bundle's copy
        /// (published items are never changed).
        #[arg(long)]
        overwrite: bool,
    },
}

pub fn cmd(cmd: EnvCmd) -> Result<()> {
    match cmd {
        EnvCmd::Export {
            site,
            config,
            content,
            out,
        } => {
            let (build, operate) = match config.as_deref() {
                None => (false, false),
                Some("all") => (true, true),
                Some("build") => (true, false),
                Some("operate") => (false, true),
                Some(x) => bail!("--config {x}: all, build or operate"),
            };
            let spec = ExportSpec {
                build,
                operate,
                content,
                public: false,
            };
            let conn = connect(&site.site)?;
            let app = conn.app()?;
            #[cfg(feature = "media")]
            let media = crate::media::store(&site.site, &conn.db).ok();
            let s = Site {
                store: &app.store,
                dir: &site.site,
                #[cfg(feature = "media")]
                media: media.as_ref(),
            };
            let zip = conn.rt.block_on(environments::export(&s, &spec))?;
            std::fs::write(&out, &zip).with_context(|| format!("writing {}", out.display()))?;
            println!("wrote {} ({} KiB)", out.display(), zip.len().div_ceil(1024));
            Ok(())
        }
        EnvCmd::Import {
            site,
            bundle,
            dry_run: _,
            apply,
            overwrite,
        } => {
            let zip =
                std::fs::read(&bundle).with_context(|| format!("reading {}", bundle.display()))?;
            let b = Bundle::read(&zip, &Limits::for_machine()).map_err(anyhow::Error::msg)?;
            let conn = connect(&site.site)?;
            let app = conn.app()?;
            #[cfg(feature = "media")]
            let media = crate::media::store(&site.site, &conn.db).ok();
            let s = Site {
                store: &app.store,
                dir: &site.site,
                #[cfg(feature = "media")]
                media: media.as_ref(),
            };
            let m = &b.manifest;
            println!(
                "bundle from {} made {} by engine {} ({})",
                if m.source.is_empty() {
                    "a site"
                } else {
                    &m.source
                },
                m.created_at,
                m.engine,
                m.parts.join(", ")
            );
            let plan = conn
                .rt
                .block_on(environments::plan(&s, &b, overwrite))
                .map_err(anyhow::Error::msg)?;
            print!("{}", environments::diff_text(&plan));
            if !apply {
                return Ok(());
            }
            if !plan.acts() {
                println!("nothing to apply");
                return Ok(());
            }
            let actor = Actor::cli(None).with_batch(engine_content::lifecycle::random_hex(8));
            let what = format!("{} from {}", bundle.display(), m.source);
            let done = conn
                .rt
                .block_on(environments::apply(&s, plan, &actor, &what))
                .context("nothing was imported")?;
            println!("applied {} change(s)", done.changes);
            if let Some(id) = done.release {
                println!("imported content is in draft release #{id}");
            }
            if done.restart {
                println!("restart the site to load the new types, forms and design tokens");
            }
            Ok(())
        }
    }
}
