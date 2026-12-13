//! `engine mail`: the suppression list and the DKIM key; the mail half of
//! `engine doctor`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use engine_lifecycle::credentials::{self, Credentials};
use engine_mail::{Mailer, Signing, dkim, dns, suppress};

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
    /// Import the RSA private key that signs outgoing mail (DKIM), and
    /// print the DNS record that publishes it. The key is yours to make;
    /// without a file this prints the command for it.
    DkimKey {
        #[command(flatten)]
        site: crate::SiteArg,
        /// The private key, a PEM file (PKCS#8 or PKCS#1, RSA 2048 to 4096).
        file: Option<PathBuf>,
        /// The selector the key is for (default: `[mail] dkim_selector`).
        /// To change keys, import the new one under a second selector.
        #[arg(long)]
        selector: Option<String>,
        /// Replace the key this selector already has. Mail fails DKIM until
        /// the new record is published.
        #[arg(long)]
        replace: bool,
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
        MailCmd::DkimKey {
            site,
            file,
            selector,
            replace,
        } => dkim_key(&site.site, file.as_deref(), selector, replace)?,
    }
    Ok(())
}

/// The credential holding the private key of `selector` (one per selector,
/// so the next key waits beside the one in use).
fn credential(selector: &str) -> String {
    format!("mail.dkim.{}", selector.to_ascii_lowercase())
}

fn dkim_key(
    site: &Path,
    file: Option<&Path>,
    selector: Option<String>,
    replace: bool,
) -> Result<()> {
    let (cfg, _) = engine_core::builder::load_config(site)?;
    let mc = engine_mail::MailConfig::from_site(cfg.mail.as_ref())?;
    let in_use = mc.dkim_selector.clone();
    let domain = from_domain(&mc)
        .context("set [mail] from in site.toml first: its domain is the one that signs")?;
    let selector = selector.or(in_use.clone()).context(
        "which selector? Set [mail] dkim_selector in site.toml (any name, e.g. \"hw1\"), or pass \
         --selector",
    )?;
    let name = credential(&selector);
    if selector.is_empty()
        || !selector
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        || !credentials::valid_name(&name)
    {
        bail!("a selector here is 1 to 54 of a-z, 0-9, `-` and `.`: {selector:?}");
    }
    let Some(file) = file else {
        println!(
            "Make a key (Hammerwright never makes one itself), then import it:\n\n  {}\n  \
             engine mail dkim-key --selector {selector} dkim.pem",
            dkim::OPENSSL_COMMAND
        );
        return Ok(());
    };
    let pem =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let key = dkim::Key::from_pem(&pem).with_context(|| file.display().to_string())?;
    let record = key.record();
    // Checks the domain too, before anything is stored.
    let pem = key.expose_pem().to_string();
    dkim::Signer::new(key, &domain, &selector)?;

    let site_key = crate::ops::need_key(site)?;
    let c = connect(site)?;
    c.ensure_migrated()?;
    let all = c.rt.block_on(Credentials::load(&c.db, Some(&site_key)))?;
    if let Some(old) = all.get(&name)
        && !replace
        && dkim::Key::from_pem(old.expose()).map(|k| k.record()).ok() != Some(record.clone())
    {
        bail!(
            "selector {selector} already has another key. To change keys without failing mail, \
             import the new one under a new selector (--selector), publish its record, then set \
             [mail] dkim_selector; --replace overwrites this one"
        );
    }
    crate::ops::put(&c, &site_key, &name, pem)?;
    println!(
        "Stored, encrypted with the site key. Publish this TXT record:\n\n  \
         host   {selector}._domainkey.{domain}\n  value  {record}\n\n\
         (DNS strings hold 255 characters: if your DNS provider does not split a longer value \
         itself, enter it as two quoted strings.)\n"
    );
    if in_use.as_deref() == Some(&*selector) {
        println!(
            "Once `engine doctor` finds the record, restart the server: every message is then signed."
        );
    } else {
        println!(
            "Once the record is visible, set `dkim_selector = \"{selector}\"` under [mail] and \
             restart the server; keep the old record for a week, for mail still on its way."
        );
    }
    println!(
        "{} is not needed any more: delete it, or keep it offline.",
        file.display()
    );
    Ok(())
}

/// Give `mailer` the key its `[mail] dkim_selector` names. No key is said
/// loudly (a relay may be the one that signs, so mail still goes out); a key
/// that cannot be used keeps the mail waiting. Neither stops the site
/// (DECISIONS.md, "Mail: DKIM signing").
pub(crate) fn set_signing(mailer: &Mailer, all: &Credentials) {
    let Some(selector) = mailer.config().dkim_selector.as_deref() else {
        return;
    };
    let signing = match all.get(&credential(selector)) {
        None => {
            if mailer.captured().is_none() {
                eprintln!("WARNING: {}", unsigned(selector));
            }
            Signing::NoKey
        }
        Some(pem) => match dkim::Key::from_pem(pem.expose())
            .and_then(|k| dkim::Signer::new(k, mailer.from_domain().unwrap_or_default(), selector))
        {
            Ok(s) => Signing::Key(Box::new(s)),
            Err(e) => {
                let why = format!("{e:#}");
                eprintln!(
                    "WARNING: the DKIM key of selector {selector} cannot be used, so mail waits \
                     in the queue: {why}"
                );
                Signing::Broken(why)
            }
        },
    };
    mailer.set_signing(signing);
}

fn unsigned(selector: &str) -> String {
    format!(
        "outgoing mail is NOT DKIM-signed by this site: [mail] dkim_selector = \"{selector}\" has \
         no key. Import one with `engine mail dkim-key` (nothing to do if your mail provider \
         signs with this selector)"
    )
}

/// For `engine doctor`: the record of the stored key of `selector`
/// (`None`: there is no key).
fn stored_record(site: &Path, selector: &str) -> Result<Option<String>> {
    let cfg = crate::db::db_config(site)?.context("no database configured")?;
    let key = crate::ops::site_key(site)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let all = rt.block_on(async {
        let read = async {
            let db = engine_db::Db::connect(&cfg).await?;
            let all = Credentials::load(&db, key.as_ref()).await;
            db.close().await;
            all
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), read)
            .await
            .context("the database did not answer within 5 s")?
    })?;
    all.get(&credential(selector))
        .map(|pem| Ok(dkim::Key::from_pem(pem.expose())?.record()))
        .transpose()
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
pub(crate) fn doctor_report(site: &Path, section: Option<&toml::Table>) -> String {
    let dns = dns::SystemResolver::new();
    deliverability(site, section, dns.as_ref().map(|r| r as &dyn dns::Resolver))
}

fn deliverability(
    site: &Path,
    section: Option<&toml::Table>,
    resolver: Result<&dyn dns::Resolver, &anyhow::Error>,
) -> String {
    let mc = match engine_mail::MailConfig::from_site(section) {
        Ok(mc) => mc,
        Err(e) => return format!("\nMail deliverability\n  FAIL   {e:#}\n"),
    };
    let Some(domain) = from_domain(&mc) else {
        return String::new();
    };
    let selector = mc.dkim_selector.as_deref();
    let stored = selector.map(|s| stored_record(site, s));
    let mut out = match resolver {
        Ok(r) => {
            let want = match &stored {
                Some(Ok(Some(record))) => Some(record.as_str()),
                _ => None,
            };
            dns::report(
                &domain,
                &dns::check(r, &domain, selector.map(|s| (s, want))),
            )
        }
        Err(e) => format!("\nMail deliverability ({domain})\n  warn   no DNS: {e:#}\n"),
    };
    if let Some(s) = selector {
        out.push_str(&signing_line(s, &stored.expect("read with a selector")));
    }
    out
}

/// What `engine doctor` says about the site's own key.
fn signing_line(selector: &str, stored: &Result<Option<String>>) -> String {
    match stored {
        Ok(Some(_)) => format!("  ok   signing with the stored key of selector {selector}\n"),
        Ok(None) => format!("  warn {}\n", unsigned(selector)),
        Err(e) => format!(
            "  warn the site's DKIM key could not be read, so it is not compared with the \
             published one: {e:#}\n"
        ),
    }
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

    /// A DNS that publishes the same DKIM record for every name.
    struct Published(String);
    impl dns::Resolver for Published {
        fn txt(&self, _: &str) -> Result<Vec<String>> {
            Ok(vec![self.0.clone()])
        }
    }

    const KEY: &str = include_str!("../../engine-mail/tests/fixtures/dkim/test-key-pkcs8.pem");

    /// `engine doctor` reads the stored key and compares it with DNS.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_doctor_compares_the_published_key() {
        use engine_lifecycle::sitekey::SiteKey;
        let Some(t) = engine_db::testing::TestDb::create("doctor_dkim").await else {
            return;
        };
        engine_db::migrate::apply(&t.db, &engine_lifecycle::migrations())
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let secret = "0123456789abcdef0123456789abcdef-dkim";
        std::fs::write(dir.path().join("key"), secret).unwrap();
        std::fs::write(
            dir.path().join("site.toml"),
            format!(
                "[site]\nname = \"S\"\n[database]\nurl = \"{}\"\n[auth]\nsecret_key_file = \"{}\"\n\
                 [mail]\nfrom = \"a@example.test\"\ndkim_selector = \"HW1\"\n",
                t.url,
                dir.path().join("key").display()
            ),
        )
        .unwrap();
        let record = dkim::Key::from_pem(KEY).unwrap().record();
        let report = |published: String| {
            let site = dir.path().to_path_buf();
            tokio::task::spawn_blocking(move || {
                let (cfg, _) = engine_core::builder::load_config(&site).unwrap();
                deliverability(&site, cfg.mail.as_ref(), Ok(&Published(published)))
            })
        };
        let out = report(record.clone()).await.unwrap();
        assert!(out.contains("NOT DKIM-signed by this site"), "{out}");

        let key = SiteKey::from_text(secret).unwrap();
        let stored = std::collections::BTreeMap::from([(credential("HW1"), KEY.to_string())]);
        credentials::replace_all(&t.db, &key, &stored)
            .await
            .unwrap();
        let out = report(record.clone()).await.unwrap();
        assert!(
            out.contains("ok   DKIM   the site's signing key is"),
            "{out}"
        );
        assert!(out.contains("ok   signing with the stored key"), "{out}");
        let out = report("v=DKIM1; k=rsa; p=AAAA".into()).await.unwrap();
        assert!(out.contains("FAIL DKIM"), "{out}");
        assert!(out.contains("differs from the site's signing key"), "{out}");
        assert!(out.contains(&record), "what to publish instead: {out}");
        t.cleanup().await;
    }
}
