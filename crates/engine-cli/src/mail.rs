//! `engine mail`: the suppression list; the mail half of `engine doctor`.

use anyhow::Result;
use clap::Subcommand;
use engine_mail::{dns, suppress};

use crate::db::connect;

#[derive(Subcommand)]
pub enum MailCmd {
    /// The suppression list: addresses mail is no longer sent to.
    Suppressed {
        #[command(flatten)]
        site: crate::SiteArg,
        #[arg(long, default_value_t = 50)]
        limit: i64,
    },
    /// Add an address to the suppression list.
    Suppress {
        #[command(flatten)]
        site: crate::SiteArg,
        address: String,
    },
    /// Remove an address from the suppression list (mail to it is sent
    /// again).
    Unsuppress {
        #[command(flatten)]
        site: crate::SiteArg,
        address: String,
    },
}

pub fn mail_cmd(cmd: MailCmd) -> Result<()> {
    match cmd {
        MailCmd::Suppressed { site, limit } => {
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            let (rows, total) = c.rt.block_on(suppress::list(&c.db, limit, 0))?;
            if total == 0 {
                println!("The suppression list is empty.");
            }
            for e in &rows {
                println!(
                    "{}  {}  ({} report{}, {}, since {}){}",
                    e.address,
                    e.reason,
                    e.hits,
                    if e.hits == 1 { "" } else { "s" },
                    e.source,
                    e.created_at.iso(),
                    if e.detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", e.detail)
                    }
                );
            }
            if total > rows.len() as i64 {
                println!("... {total} in all (--limit shows more)");
            }
        }
        MailCmd::Suppress { site, address } => {
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            c.rt.block_on(suppress::add(
                &c.db,
                &address,
                suppress::Reason::Manual,
                "added with engine mail suppress",
                "admin",
            ))?;
            println!(
                "{} is suppressed: no mail goes to it.",
                suppress::normalise(&address)
            );
        }
        MailCmd::Unsuppress { site, address } => {
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            if c.rt.block_on(suppress::remove(&c.db, &address))? {
                println!(
                    "{} removed: mail to it is sent again.",
                    suppress::normalise(&address)
                );
            } else {
                println!(
                    "{} was not on the suppression list.",
                    suppress::normalise(&address)
                );
            }
        }
    }
    Ok(())
}

fn from_domain(mc: &engine_mail::MailConfig) -> Option<String> {
    let from = mc.from.as_deref()?;
    let addr = from
        .rsplit_once('<')
        .map(|(_, a)| a.trim_end_matches('>'))
        .unwrap_or(from);
    Some(addr.rsplit_once('@')?.1.trim().to_ascii_lowercase())
}

/// The deliverability section of `engine doctor`, for a site with `[mail]
/// from`.
pub(crate) fn doctor_report(section: Option<&toml::Table>) -> String {
    let mc = match engine_mail::MailConfig::from_site(section) {
        Ok(mc) => mc,
        Err(e) => return format!("\nMail deliverability\n  FAIL   {e:#}\n"),
    };
    let Some(domain) = from_domain(&mc) else {
        return String::new();
    };
    let checks = match dns::SystemResolver::new() {
        Ok(r) => dns::check(&r, &domain, mc.dkim_selector.as_deref().map(|s| (s, None))),
        Err(e) => return format!("\nMail deliverability ({domain})\n  warn   no DNS: {e:#}\n"),
    };
    dns::report(&domain, &checks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_from_domain() {
        let t: toml::Table = toml::from_str("from = 'Site <NoReply@Example.ORG>'").unwrap();
        let mc = engine_mail::MailConfig::from_site(Some(&t)).unwrap();
        assert_eq!(from_domain(&mc).as_deref(), Some("example.org"));
        assert_eq!(from_domain(&engine_mail::MailConfig::default()), None);
    }
}
