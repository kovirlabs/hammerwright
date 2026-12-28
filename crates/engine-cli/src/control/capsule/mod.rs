//! The control room as one host process (D010, "the capsule"): outside
//! every site's process and outside the sites' slice, with its own store,
//! a door on a WireGuard interface only, and each site's control socket
//! for readings and levers. A host with no sites runs it alone.
//!
//! `engine control-room serve` is what the systemd unit runs
//! (`deploy/systemd/hammerwright-control-room.service`): `Type=notify`,
//! a watchdog ping from the same runtime that serves the door (a wedged
//! room stops pinging and systemd restarts it), `Restart=always`,
//! `OOMScoreAdjust=-1000`.

pub mod door;
mod panel;
pub mod privilege;
pub mod scan;
pub mod share;
pub mod sites;
pub mod store;
mod web;
pub mod wg;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use clap::Subcommand;
use engine_auth::webauthn::RelyingParty;
use serde::{Deserialize, Serialize};

use self::door::DoorConfig;
use self::sites::SiteEntry;
use self::store::Store;
use crate::control::key::HostKey;

/// Where the room keeps its state unless `--state` says otherwise.
pub const DEFAULT_STATE: &str = "/var/lib/hammerwright/control-room";
const CONFIG: &str = "control-room.toml";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapsuleConfig {
    pub door: DoorConfig,
    #[serde(default, rename = "site")]
    pub sites: Vec<SiteEntry>,
}

impl CapsuleConfig {
    #[cfg(test)]
    pub fn example() -> Self {
        CapsuleConfig {
            door: DoorConfig {
                interface: "hwcr0".into(),
                address: "10.77.0.1/24".into(),
                port: 8443,
                wg_port: 51820,
                endpoint: "host.example.org:51820".into(),
                origin: "https://control.example.org".into(),
                tls_cert: None,
                tls_key: None,
            },
            sites: Vec::new(),
        }
    }

    pub fn load(state: &Path) -> Result<Self> {
        let p = state.join(CONFIG);
        let t = std::fs::read_to_string(&p).with_context(|| {
            format!(
                "reading {} (run `engine control-room init` first)",
                p.display()
            )
        })?;
        let c: Self = toml::from_str(&t).with_context(|| format!("reading {}", p.display()))?;
        c.door.check()?;
        if let Some(s) = c.sites.iter().find(|s| !sites::name_ok(&s.name)) {
            bail!(
                "{}: site {:?}: a site's name is 1 to 40 letters, digits, - or _",
                p.display(),
                s.name
            );
        }
        if let Some(s) = c.sites.iter().find(|s| {
            s.organisation
                .as_deref()
                .is_some_and(|o| !sites::organisation_ok(o))
        }) {
            bail!(
                "{}: site {}: an organisation's name is 1 to 100 printable characters",
                p.display(),
                s.name
            );
        }
        Ok(c)
    }

    pub fn save(&self, state: &Path) -> Result<()> {
        store::state_dir(state)?;
        let p = state.join(CONFIG);
        let tmp = state.join(format!("{CONFIG}.new"));
        use std::io::Write as _;
        let mut f = crate::control::key::owner_only(&tmp, false)?;
        f.write_all(toml::to_string_pretty(self)?.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &p)?;
        Ok(())
    }
}

/// The running room.
pub struct Room {
    pub store: Store,
    pub rp: RelyingParty,
    pub key: HostKey,
    config: Mutex<CapsuleConfig>,
    door: web::Doorstate,
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Room").field("store", &self.store).finish()
    }
}

impl Room {
    pub fn open(state: &Path) -> Result<Room> {
        let cfg = CapsuleConfig::load(state)?;
        let store = Store::open(state)?;
        let rp = RelyingParty::from_url(&cfg.door.origin).context("[door] origin")?;
        let key = HostKey::load_or_create(state)?;
        let used = store.used_nonces();
        Ok(Room {
            store,
            rp,
            key,
            config: Mutex::new(cfg),
            door: web::Doorstate::new(used),
        })
    }

    fn secure(&self) -> bool {
        self.rp.origin.starts_with("https://")
    }

    /// The sites, re-read from the config file (a `site add` from the
    /// shell shows without a restart); the last good list if it fails.
    pub fn sites(&self) -> Vec<SiteEntry> {
        let mut c = self.config.lock().unwrap_or_else(|p| p.into_inner());
        if let Ok(fresh) = CapsuleConfig::load(&self.store.dir) {
            *c = fresh;
        }
        c.sites.clone()
    }

    pub fn add_site(&self, name: &str, path: &Path) -> Result<()> {
        let mut c = CapsuleConfig::load(&self.store.dir)?;
        add_site(&mut c, name, path)?;
        c.save(&self.store.dir)?;
        *self.config.lock().unwrap_or_else(|p| p.into_inner()) = c;
        Ok(())
    }
}

fn add_site(c: &mut CapsuleConfig, name: &str, path: &Path) -> Result<()> {
    if !sites::name_ok(name) {
        bail!("a site's name is 1 to 40 letters, digits, - or _");
    }
    if c.sites.iter().any(|s| s.name == name) {
        bail!("there is already a site named {name}");
    }
    let path = std::fs::canonicalize(path).with_context(|| format!("{}", path.display()))?;
    c.sites.push(SiteEntry {
        name: name.to_string(),
        path,
        organisation: None,
    });
    Ok(())
}

// ----- systemd ---------------------------------------------------------------------

/// Tell systemd something (`READY=1`, `WATCHDOG=1`); nothing without a
/// `NOTIFY_SOCKET`.
fn notify(msg: &str) {
    let Some(p) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let Ok(s) = std::os::unix::net::UnixDatagram::unbound() else {
        return;
    };
    let b = p.as_encoded_bytes();
    let r = if let Some(name) = b.strip_prefix(b"@") {
        use std::os::linux::net::SocketAddrExt as _;
        std::os::unix::net::SocketAddr::from_abstract_name(name)
            .and_then(|a| s.send_to_addr(msg.as_bytes(), &a))
    } else {
        s.send_to(msg.as_bytes(), PathBuf::from(p))
    };
    if let Err(e) = r {
        eprintln!("control room: telling systemd {msg:?}: {e}");
    }
}

/// Run the room on its door until SIGTERM or Ctrl-C.
pub fn serve(state: &Path) -> Result<()> {
    let room = Arc::new(Room::open(state)?);
    let cfg = room
        .config
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .door
        .clone();
    // The record of truth into the kernel before the door opens: a
    // device revoked while the room was down is gone before it can knock.
    if door::is_wireguard(&cfg.interface)
        && let Ok(a) = door::apply(&room.store, &cfg, "host")
    {
        eprintln!("control room: WireGuard {} ({a})", cfg.interface);
    }
    let listener = door::open(&cfg)?;
    let tls = door::tls(&cfg)?;
    let addr = listener.local_addr()?;
    // One thread: the room is small, and its own process and slice keep
    // the sites' load away from it (D011).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let l = tokio::net::TcpListener::from_std(listener)?;
        let n = room.sites().len();
        eprintln!(
            "control room: {} on {} only ({n} site{})",
            room.rp.origin,
            cfg.interface,
            if n == 1 { "" } else { "s" }
        );
        eprintln!("control room: listening on {addr}");
        room.store
            .audit_or_alert("host", "start", &format!("{addr} on {}", cfg.interface));
        notify("READY=1");
        if let Some(us) = std::env::var("WATCHDOG_USEC")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            let every = std::time::Duration::from_micros(us / 2);
            tokio::spawn(async move {
                loop {
                    notify("WATCHDOG=1");
                    tokio::time::sleep(every).await;
                }
            });
        }
        share::spawn(room.clone());
        let stop = async {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("SIGTERM handler");
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        };
        let app = web::router(room.clone());
        match tls {
            Some((t, certs)) => {
                let r = room.clone();
                let watching = certs.watch(move |res| match res {
                    Ok(true) => r.store.audit_or_alert("host", "certificate reloaded", ""),
                    Ok(false) => {}
                    Err(e) => {
                        let m = format!("the door's renewed certificate was not loaded, the old one stays: {e:#}");
                        r.store.audit_or_alert("host", "certificate not reloaded", &m);
                        crate::control::alert(&format!("control room: {m}"));
                    }
                });
                if let Err(e) = watching {
                    let m = format!("not watching the door's certificate: {e:#}");
                    room.store.audit_or_alert("host", "certificate watch", &m);
                    crate::control::alert(&format!("control room: {m}"));
                }
                axum::serve(door::TlsListener::new(l, t)?, app)
                    .with_graceful_shutdown(stop)
                    .await?
            }
            // http: a localhost origin only (`DoorConfig::check`).
            None => axum::serve(l, app).with_graceful_shutdown(stop).await?,
        }
        notify("STOPPING=1");
        room.store.audit_or_alert("host", "stop", "");
        Ok(())
    })
}

/// Apply a device change to the kernel now, from a shell, and say how it
/// went; the record is written whatever happens here.
fn apply_door(s: &Store, door: &DoorConfig) {
    let who = format!("{} (shell)", crate::control::socket::local_user());
    match door::apply(s, door, &who) {
        Ok(a) => println!("Applied to {} ({a}).", door.interface),
        Err(e) => println!(
            "Not applied to the kernel yet: {e:#}.\nThe record is written ({}); the room applies it when it starts.",
            s.dir.join(format!("{}.conf", door.interface)).display()
        ),
    }
}

// ----- the command -----------------------------------------------------------------

#[derive(Debug, Subcommand)]
pub enum RoomCmd {
    /// Write the room's config and keys in its state folder.
    Init {
        /// The address operators' browsers open (passkeys are bound to
        /// its host name), e.g. https://control.example.org:8443.
        #[arg(long)]
        origin: String,
        /// What operators' devices dial: host:port of this host's
        /// WireGuard port.
        #[arg(long)]
        endpoint: String,
        #[arg(long, default_value = "hwcr0")]
        interface: String,
        /// The room's address on the WireGuard network, with its prefix.
        #[arg(long, default_value = "10.77.0.1/24")]
        address: String,
        #[arg(long, default_value_t = 8443)]
        port: u16,
        #[arg(long, default_value_t = 51820)]
        wg_port: u16,
        /// PEM certificate chain for the origin's name (https).
        #[arg(long)]
        tls_cert: Option<PathBuf>,
        /// PEM private key for it.
        #[arg(long)]
        tls_key: Option<PathBuf>,
    },
    /// As root, after `init`: make the room's system user
    /// `hammerwright-control`, add it to every site's group, write
    /// /etc/sudoers.d/hammerwright-control (checked with visudo) and give
    /// it the state folder (D022). Safe to run again.
    Install,
    /// Run the room (what the systemd unit runs).
    Serve,
    /// Sites on this host the room reads and steers.
    Site {
        #[command(subcommand)]
        cmd: SiteCmd,
    },
    /// Move shared content between the sites of an organisation now,
    /// instead of at the room's next round (every minute). Run it as the
    /// room's user.
    Share,
    /// Operators and their passkeys.
    Operator {
        #[command(subcommand)]
        cmd: OperatorCmd,
    },
    /// Operators' devices on the WireGuard door.
    Peer {
        #[command(subcommand)]
        cmd: PeerCmd,
    },
    /// Run the live scans (SMART, filesystems, the room's files) and
    /// print them; the room's page runs the same.
    Scan,
    /// Record the engine binary, the room's unit and any `--also` files,
    /// signed with the room's key, for the integrity scan. `install`
    /// writes it; run it again after upgrading the binary.
    Manifest {
        #[arg(long)]
        also: Vec<PathBuf>,
    },
    /// A one-time sign-in link, signed here on the host.
    BreakGlass {
        #[arg(long, default_value_t = 15)]
        minutes: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum SiteCmd {
    Add {
        name: String,
        path: PathBuf,
        /// The organisation it belongs to: sites share content only
        /// within one.
        #[arg(long)]
        organisation: Option<String>,
    },
    Remove {
        name: String,
    },
    /// Record which organisation a site belongs to, or `--none`. Its
    /// admins can then share content with that organisation's other
    /// sites; nothing is shared until both sides choose to.
    Organisation {
        name: String,
        #[arg(required_unless_present = "none", conflicts_with = "none")]
        organisation: Option<String>,
        #[arg(long)]
        none: bool,
    },
    /// Forget a site's cell and its signing key, after its database was
    /// replaced by another cell's: the next share makes a new key, and the
    /// sites subscribed to it must subscribe again.
    ForgetCell {
        name: String,
    },
    List,
}

#[derive(Debug, Subcommand)]
pub enum OperatorCmd {
    /// Add an operator; prints a one-time link to register a passkey.
    Add {
        name: String,
    },
    /// A new setup link for an existing operator (another passkey).
    Link {
        name: String,
    },
    List,
}

#[derive(Debug, Subcommand)]
pub enum PeerCmd {
    /// A new device: prints its WireGuard config and a QR code.
    Add {
        name: String,
        /// Also write the QR code as SVG here.
        #[arg(long)]
        svg: Option<PathBuf>,
    },
    Remove {
        name: String,
    },
    List,
}

pub fn room_cmd(state: &Path, cmd: RoomCmd) -> Result<()> {
    match cmd {
        RoomCmd::Init {
            origin,
            endpoint,
            interface,
            address,
            port,
            wg_port,
            tls_cert,
            tls_key,
        } => {
            if state.join(CONFIG).exists() {
                bail!("{} exists already", state.join(CONFIG).display());
            }
            let c = CapsuleConfig {
                door: DoorConfig {
                    interface,
                    address,
                    port,
                    wg_port,
                    endpoint,
                    origin,
                    tls_cert,
                    tls_key,
                },
                sites: Vec::new(),
            };
            c.door.check()?;
            door::tls(&c.door)?;
            c.save(state)?;
            let s = Store::open(state)?;
            HostKey::load_or_create(state)?;
            let p = door::write_interface(&s, &c.door)?;
            println!(
                "Wrote {} and the room's keys.",
                state.join(CONFIG).display()
            );
            println!(
                "Wrote the room's record of the door, {}. Then, as root: \
                 `engine control-room install` and `systemctl enable --now wg-quick@{}`; \
                 then add an operator and a device.",
                p.display(),
                c.door.interface
            );
        }
        RoomCmd::Serve => return serve(state),
        RoomCmd::Install => {
            let sites = CapsuleConfig::load(state)
                .map(|c| c.sites)
                .unwrap_or_default();
            if crate::sysuser::is_root()
                && let Ok(c) = CapsuleConfig::load(state)
            {
                let p = door::write_root_interface(state, &c.door, Path::new(door::WG_ETC))?;
                println!(
                    "Wrote {} (root's, the interface alone): `systemctl enable --now wg-quick@{}`.",
                    p.display(),
                    c.door.interface
                );
            }
            privilege::install(state, &sites)?;
            let n = scan::write_manifest(state, &HostKey::load(state)?, &[])?.len();
            println!(
                "Wrote {} ({n} files).",
                state.join(scan::MANIFEST).display()
            );
        }
        RoomCmd::Scan => {
            let s = Store::open(state)?;
            let who = format!("{} (shell)", crate::control::socket::local_user());
            for c in scan::all(&s, &HostKey::load(state)?, &who) {
                println!("{} · {}: {}", c.kind, c.title, c.health.label());
                if !c.note.is_empty() {
                    println!("  {}", c.note);
                }
                for (k, v) in &c.rows {
                    println!("  {k}: {v}");
                }
            }
        }
        RoomCmd::Manifest { also } => {
            let s = Store::open(state)?;
            let files = scan::write_manifest(state, &HostKey::load(state)?, &also)?;
            s.audit_or_alert(
                &format!("{} (shell)", crate::control::socket::local_user()),
                "manifest written",
                &format!("{} files", files.len()),
            );
            for f in files {
                println!("{}  {}", f.sha256, f.path.display());
            }
        }
        RoomCmd::Site { cmd } => {
            let mut c = CapsuleConfig::load(state)?;
            match cmd {
                SiteCmd::Add {
                    name,
                    path,
                    organisation,
                } => {
                    if organisation
                        .as_deref()
                        .is_some_and(|o| !sites::organisation_ok(o))
                    {
                        bail!("an organisation's name is 1 to 100 printable characters");
                    }
                    add_site(&mut c, &name, &path)?;
                    if let Some(s) = c.sites.last_mut() {
                        s.organisation = organisation;
                    }
                    c.save(state)?;
                    println!("Added {name}.");
                    privilege::sites_changed(c.sites.last(), None, &c.sites)?;
                }
                SiteCmd::Remove { name } => {
                    let Some(i) = c.sites.iter().position(|s| s.name == name) else {
                        bail!("no site named {name}");
                    };
                    let gone = c.sites.remove(i);
                    c.save(state)?;
                    println!("Removed {name}.");
                    privilege::sites_changed(None, Some(&gone), &c.sites)?;
                }
                SiteCmd::Organisation {
                    name, organisation, ..
                } => {
                    if organisation
                        .as_deref()
                        .is_some_and(|o| !sites::organisation_ok(o))
                    {
                        bail!("an organisation's name is 1 to 100 printable characters");
                    }
                    let Some(s) = c.sites.iter_mut().find(|s| s.name == name) else {
                        bail!("no site named {name}");
                    };
                    s.organisation = organisation.clone();
                    c.save(state)?;
                    let what = organisation.as_deref().unwrap_or("none");
                    Store::open(state)?.audit_or_alert(
                        &format!("{} (shell)", crate::control::socket::local_user()),
                        "site organisation",
                        &format!("{name}: {what}"),
                    );
                    println!("{name}: organisation {what}.");
                }
                SiteCmd::ForgetCell { name } => {
                    share::forget_cell(state, &name)?;
                    Store::open(state)?.audit_or_alert(
                        &format!("{} (shell)", crate::control::socket::local_user()),
                        "cell key forgotten",
                        &name,
                    );
                    println!("Forgot {name}'s cell and its signing key.");
                }
                SiteCmd::List => {
                    for s in &c.sites {
                        println!(
                            "{}\t{}\t{}",
                            s.name,
                            s.path.display(),
                            s.organisation.as_deref().unwrap_or("-")
                        );
                    }
                }
            }
        }
        RoomCmd::Share => {
            let c = CapsuleConfig::load(state)?;
            let s = Store::open(state)?;
            for line in share::round(&s, &c.sites)? {
                println!("{line}");
            }
        }
        RoomCmd::Operator { cmd } => {
            let c = CapsuleConfig::load(state)?;
            let s = Store::open(state)?;
            let origin = c.door.origin.trim_end_matches('/');
            match cmd {
                OperatorCmd::Add { name } => {
                    let (_, token) = s.add_operator(&name)?;
                    s.audit_or_alert(
                        &format!("{} (shell)", crate::control::socket::local_user()),
                        "operator added",
                        &name,
                    );
                    println!(
                        "Open within an hour, over the WireGuard door, to register a passkey:\n{origin}/setup/{token}"
                    );
                }
                OperatorCmd::Link { name } => {
                    let token = s.setup_for(&name)?;
                    s.audit_or_alert(
                        &format!("{} (shell)", crate::control::socket::local_user()),
                        "setup link",
                        &name,
                    );
                    println!("{origin}/setup/{token}");
                }
                OperatorCmd::List => s.read(|d| {
                    for o in &d.operators {
                        println!("{}\t{} passkey(s)", o.name, o.passkeys.len());
                    }
                }),
            }
        }
        RoomCmd::Peer { cmd } => {
            let c = CapsuleConfig::load(state)?;
            let s = Store::open(state)?;
            match cmd {
                PeerCmd::Add { name, svg } => {
                    let conf = door::add_peer(&s, &c.door, &name)?;
                    s.audit_or_alert(
                        &format!("{} (shell)", crate::control::socket::local_user()),
                        "device added",
                        &name,
                    );
                    print!("{}", door::qr_text(&conf)?);
                    println!("\n{conf}");
                    if let Some(p) = svg {
                        let mut f = crate::control::key::owner_only(&p, false)?;
                        use std::io::Write as _;
                        f.write_all(door::qr_svg(&conf)?.as_bytes())?;
                    }
                    println!("The private key above is shown once and not kept.");
                    apply_door(&s, &c.door);
                }
                PeerCmd::Remove { name } => {
                    door::remove_peer(&s, &c.door, &name)?;
                    s.audit_or_alert(
                        &format!("{} (shell)", crate::control::socket::local_user()),
                        "device removed",
                        &name,
                    );
                    println!("Removed {name}.");
                    apply_door(&s, &c.door);
                }
                PeerCmd::List => s.read(|d| {
                    for p in &d.peers {
                        println!("{}\t{}", p.name, p.address);
                    }
                }),
            }
        }
        RoomCmd::BreakGlass { minutes } => {
            let c = CapsuleConfig::load(state)?;
            let s = Store::open(state)?;
            let key = HostKey::load(state)?;
            let (token, code, nonce) = key.break_glass(minutes);
            let who = crate::control::socket::local_user();
            s.audit(&format!("{who} (shell)"), "break-glass issued", &nonce[..8])?;
            crate::control::alert(&format!("control room: break-glass link issued by {who}"));
            println!(
                "{}/break-glass/{token}",
                c.door.origin.trim_end_matches('/')
            );
            println!("Confirmation code for levers: {code} (keep it apart from the link)");
        }
    }
    // A root shell just wrote files the room (not root, D022) must read.
    privilege::hand_over(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The config is the room's to write: a site name edited into it by
    /// hand that units or sudoers could misread is refused on load.
    #[test]
    fn a_hand_edited_site_name_is_refused_on_load() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("state");
        let mut c = CapsuleConfig::example();
        c.door.origin = "http://localhost:8443".into();
        c.sites.push(SiteEntry {
            name: "blog".into(),
            path: t.path().to_path_buf(),
            organisation: None,
        });
        c.save(&d).unwrap();
        assert!(CapsuleConfig::load(&d).is_ok());
        c.sites[0].name = "blog.service, /bin/sh".into();
        c.save(&d).unwrap();
        let e = CapsuleConfig::load(&d).unwrap_err();
        assert!(format!("{e:#}").contains("a site's name"), "{e:#}");
    }
}
