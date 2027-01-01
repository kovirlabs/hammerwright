//! `engine user`: accounts from the command line, including the first
//! administrator (there are never default credentials).

use std::io::BufRead;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use engine_auth::{Auth, AuthConfig, AuthError, LogNotifier, UserChanges};
use engine_core::builder;
use engine_lifecycle::Actor;

use crate::SiteArg;
use crate::db::connect;

#[derive(Subcommand)]
pub enum UserCmd {
    /// Create an account. Without --password-stdin it gets no password: a
    /// single-use setup link (valid one hour) is printed, which registers a
    /// passkey and signs in. The first account becomes an administrator.
    Create {
        #[command(flatten)]
        site: SiteArg,
        #[arg(long)]
        email: String,
        #[arg(long, default_value = "")]
        name: String,
        /// Role to give (`roles` feature): one per account (D039), so a
        /// second `--role` is refused. Default for the first account:
        /// super_admin.
        #[arg(long = "role", value_name = "ROLE")]
        roles: Vec<String>,
        /// Read the password from the first line of standard input.
        #[arg(long)]
        password_stdin: bool,
    },
    /// List accounts.
    List {
        #[command(flatten)]
        site: SiteArg,
    },
    /// Print a single-use link (valid one hour) to set an account's password.
    ResetLink {
        #[command(flatten)]
        site: SiteArg,
        #[arg(long)]
        email: String,
    },
    /// Print a single-use setup link (valid one hour) that registers a
    /// passkey for an account and signs in (a new device, lost passkeys).
    SetupLink {
        #[command(flatten)]
        site: SiteArg,
        #[arg(long)]
        email: String,
    },
    /// Change an account's roles or turn it on or off.
    Set {
        #[command(flatten)]
        site: SiteArg,
        #[arg(long)]
        email: String,
        /// Replace the account's role (`roles` feature; one per account,
        /// D039).
        #[arg(long = "role", value_name = "ROLE")]
        roles: Vec<String>,
        /// Remove every role.
        #[arg(long, conflicts_with = "roles")]
        no_roles: bool,
        /// Allow (true) or block (false) signing in.
        #[arg(long)]
        active: Option<bool>,
    },
    /// Print a one-time code (valid 10 minutes) that confirms a privileged
    /// role change its single administrator is waiting to make, after their
    /// passkey, instead of a second passkey or a recovery code. Refused
    /// when another administrator could approve the change. Audited, and
    /// every administrator is alerted.
    #[cfg(feature = "roles")]
    RoleCode {
        #[command(flatten)]
        site: SiteArg,
        /// The administrator who asked for the change.
        #[arg(long)]
        email: String,
        /// The account whose role changes (needed when several of the
        /// administrator's changes are waiting).
        #[arg(long = "for", value_name = "EMAIL")]
        account: Option<String>,
    },
    /// Turn off two-factor sign-in (for a lost authenticator).
    TotpOff {
        #[command(flatten)]
        site: SiteArg,
        #[arg(long)]
        email: String,
    },
    /// Show, or turn on or off, password sign-in (off by default; never
    /// for administrators). Turning it on prints the disclosure and needs
    /// --accept-risk; every change is written to the audit log.
    Passwords {
        #[command(flatten)]
        site: SiteArg,
        /// `on` or `off`; leave out to show the setting.
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
        /// You have read the disclosure (needed to turn passwords on).
        #[arg(long)]
        accept_risk: bool,
    },
    /// Make the breached-password list `[auth] breached_passwords` reads
    /// from a downloaded one (`SHA1HEX:COUNT` lines sorted by hash, the
    /// Pwned Passwords downloader's output). Works offline; needs no site.
    BreachedImport {
        /// The downloaded list (`-`: standard input).
        input: std::path::PathBuf,
        /// The file to write (replaced at the end, never half-written).
        output: std::path::PathBuf,
        /// Leave out passwords seen fewer times than this (a smaller file).
        #[arg(long, default_value_t = 0)]
        min_count: u64,
    },
}

pub(crate) fn auth_for(site: &Path, pools: &engine_db::Pools) -> Result<Auth> {
    let (cfg, _) = builder::load_config(site)?;
    let url = std::env::var("ENGINE_PUBLIC_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| {
            if cfg.site.base_url.is_empty() {
                "http://127.0.0.1:4400".into()
            } else {
                cfg.site.base_url.clone()
            }
        });
    // Notices and alerts raised by commands (`engine user passwords on`,
    // break-glass) are queued as mail like the server's.
    #[cfg(feature = "mail")]
    {
        let mc = engine_mail::MailConfig::from_site(cfg.mail.as_ref())?;
        let m = engine_mail::Mailer::new(
            engine_jobs::Jobs::new(pools.site.clone()),
            mc,
            site,
            &cfg.site.name,
            &url,
        )?;
        return crate::jobs::alerts_auth(&cfg, pools, &url, Some(&m));
    }
    #[allow(unreachable_code)]
    Ok(Auth::new(
        pools.clone(),
        AuthConfig::from_site(cfg.auth.as_ref())?,
        &cfg.site.name,
        &url,
        Arc::new(LogNotifier),
    ))
}

fn print_setup_link(link: &str) {
    println!(
        "Within one hour, open this link once and add a passkey (phone, computer, password \
         manager or security key):\n  {link}\n(on a local server, replace the host with the \
         address `engine serve` prints; passkeys need https or localhost)"
    );
}

fn show(e: AuthError) -> anyhow::Error {
    anyhow::anyhow!("{e}")
}

pub fn user_cmd(cmd: UserCmd) -> Result<()> {
    if let UserCmd::BreachedImport {
        input,
        output,
        min_count,
    } = &cmd
    {
        let n = if input.as_os_str() == "-" {
            engine_auth::breached::import(std::io::stdin().lock(), output, *min_count)?
        } else {
            let f = std::fs::File::open(input)
                .with_context(|| format!("opening {}", input.display()))?;
            engine_auth::breached::import(std::io::BufReader::new(f), output, *min_count)?
        };
        println!(
            "Wrote {n} breached passwords to {}. Point [auth] breached_passwords at it.",
            output.display()
        );
        return Ok(());
    }
    let site = match &cmd {
        UserCmd::Create { site, .. }
        | UserCmd::List { site }
        | UserCmd::ResetLink { site, .. }
        | UserCmd::SetupLink { site, .. }
        | UserCmd::Set { site, .. }
        | UserCmd::TotpOff { site, .. }
        | UserCmd::Passwords { site, .. } => site.site.clone(),
        #[cfg(feature = "roles")]
        UserCmd::RoleCode { site, .. } => site.site.clone(),
        UserCmd::BreachedImport { .. } => unreachable!("handled above"),
    };
    let conn = connect(&site)?;
    conn.ensure_migrated()?;
    let auth = auth_for(&site, &conn.pools)?;
    let rt = &conn.rt;
    match cmd {
        UserCmd::Create {
            email,
            name,
            mut roles,
            password_stdin,
            ..
        } => {
            let first = rt.block_on(auth.user_count())? == 0;
            if roles.is_empty() && first && cfg!(feature = "roles") {
                roles.push("super_admin".into());
            }
            let password = if password_stdin {
                let mut line = String::new();
                std::io::stdin()
                    .lock()
                    .read_line(&mut line)
                    .context("reading the password from standard input")?;
                let p = line.trim_end_matches(['\r', '\n']).to_string();
                if p.is_empty() {
                    bail!("--password-stdin: standard input was empty");
                }
                Some(p)
            } else {
                None
            };
            let u = rt
                .block_on(auth.create_user(
                    &email,
                    &name,
                    password.as_deref(),
                    &roles,
                    &Actor::cli(None),
                ))
                .map_err(show)?;
            println!(
                "Created account #{} {}{}",
                u.id,
                u.email,
                if u.roles.is_empty() {
                    String::new()
                } else {
                    format!(" (roles: {})", u.roles.join(", "))
                }
            );
            if cfg!(feature = "roles") && u.roles.is_empty() {
                eprintln!("note: the account has no roles, so it cannot use the admin yet");
            }
            if password.is_none() {
                let link = rt.block_on(auth.setup_link(u.id))?;
                print_setup_link(&link);
            }
        }
        UserCmd::List { .. } => {
            println!(
                "{:>4}  {:<32} {:<6} {:<4} {:<20} roles",
                "id", "email", "active", "2fa", "last sign-in"
            );
            // In the order they were made: addresses are stored sealed.
            let (mut page, mut after) = (Vec::new().into_iter(), 0);
            loop {
                let Some(u) = page.next() else {
                    page = rt.block_on(auth.users_after(after, 500))?.into_iter();
                    if page.len() == 0 {
                        break;
                    }
                    continue;
                };
                after = u.id;
                println!(
                    "{:>4}  {:<32} {:<6} {:<4} {:<20} {}",
                    u.id,
                    u.email,
                    if u.active { "yes" } else { "no" },
                    if u.totp_enabled { "on" } else { "off" },
                    u.last_login_at.as_deref().unwrap_or("never"),
                    u.roles.join(", ")
                );
            }
        }
        UserCmd::ResetLink { email, .. } => {
            let u = rt
                .block_on(auth.user_by_email(&email))?
                .with_context(|| format!("no account {email}"))?;
            println!("{}", rt.block_on(auth.reset_link(u.id))?);
        }
        UserCmd::SetupLink { email, .. } => {
            let u = rt
                .block_on(auth.user_by_email(&email))?
                .with_context(|| format!("no account {email}"))?;
            print_setup_link(&rt.block_on(auth.setup_link(u.id))?);
        }
        UserCmd::Set {
            email,
            roles,
            no_roles,
            active,
            ..
        } => {
            let u = rt
                .block_on(auth.user_by_email(&email))?
                .with_context(|| format!("no account {email}"))?;
            let ch = UserChanges {
                active,
                roles: if no_roles {
                    Some(Vec::new())
                } else if roles.is_empty() {
                    None
                } else {
                    Some(roles)
                },
                ..Default::default()
            };
            let u = rt
                .block_on(auth.update_user(u.id, u.version, &ch, None, &Actor::cli(None)))
                .map_err(show)?;
            println!(
                "Saved {}: {}, roles: {}",
                u.email,
                if u.active { "active" } else { "blocked" },
                if u.roles.is_empty() {
                    "none".into()
                } else {
                    u.roles.join(", ")
                }
            );
        }
        UserCmd::BreachedImport { .. } => unreachable!("handled above"),
        #[cfg(feature = "roles")]
        UserCmd::RoleCode { email, account, .. } => {
            let u = rt
                .block_on(auth.user_by_email(&email))?
                .with_context(|| format!("no account {email}"))?;
            let account = account.map(|a| engine_auth::normalize_email(&a));
            let mut own: Vec<_> = rt
                .block_on(auth.role_requests())?
                .into_iter()
                .filter(|r| r.requested_by == u.email)
                .filter(|r| account.as_ref().is_none_or(|a| r.email == *a))
                .collect();
            let Some(request) = own.pop() else {
                bail!(
                    "{} has no such role change waiting: ask for it in the admin first",
                    u.email
                );
            };
            if !own.is_empty() {
                bail!(
                    "{} has several role changes waiting: name the account with --for",
                    u.email
                );
            }
            let code = rt
                .block_on(auth.issue_host_code(&u, request.user_id, &Actor::cli(None)))
                .map_err(show)?;
            let list = |r: &[String]| {
                if r.is_empty() {
                    "none".to_string()
                } else {
                    r.join(", ")
                }
            };
            println!("This code confirms one change, asked for by {}:", u.email);
            println!("  account: {}", request.email);
            println!("  roles:   {} -> {}", list(&code.from), list(&code.roles));
            println!(
                "If that is not what you expect, don't pass the code on. It works once, within \
                 {} minutes, on the change's confirmation page:",
                engine_auth::roles::HOST_CODE_MINUTES
            );
            println!("  {}", code.code);
        }
        UserCmd::TotpOff { email, .. } => {
            let u = rt
                .block_on(auth.user_by_email(&email))?
                .with_context(|| format!("no account {email}"))?;
            rt.block_on(auth.disable_totp(u.id, &Actor::cli(None)))?;
            println!("Two-factor sign-in is off for {}.", u.email);
        }
        UserCmd::Passwords {
            state, accept_risk, ..
        } => {
            let Some(state) = state else {
                let p = rt.block_on(auth.password_policy())?;
                println!("Passwords are {}.", if p.on { "on" } else { "off" });
                return Ok(());
            };
            let on = state == "on";
            if on && !accept_risk {
                println!("{}", engine_auth::policy::DISCLOSURE);
                bail!("to turn passwords on, read the above and run again with --accept-risk");
            }
            rt.block_on(auth.set_passwords(on, accept_risk, &Actor::cli(None)))
                .map_err(show)?;
            println!(
                "Passwords are now {state} (recorded in the audit log). Administrators never \
                 sign in with a password."
            );
        }
    }
    Ok(())
}
