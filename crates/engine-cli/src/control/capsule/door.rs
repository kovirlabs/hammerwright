//! The control room's door (D010): a listener on the WireGuard interface
//! only. The public interface never answers: the room binds the
//! interface's own address *and* the interface itself (`SO_BINDTODEVICE`),
//! so a packet for that address arriving on any other interface finds no
//! socket and the kernel answers it with nothing more than a reset, the
//! same as any closed port. Without WireGuard there is no door at all
//! (startup refuses), never a fallback to another address.
//!
//! The room makes operator peers itself: an X25519 key pair, the next free
//! address on the door's network, and a client config shown as a QR code
//! on the console or in a terminal. The interface's own config is written
//! beside the state (`<interface>.conf`, `wg-quick` format) for the host
//! to bring up.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::CryptoProvider;
use tokio_rustls::rustls::server::{ClientHello, ResolvesServerCert};
use tokio_rustls::rustls::sign::CertifiedKey;

use super::store::{Peer, Store};
use crate::control::key::{self, now_unix};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoorConfig {
    /// The WireGuard interface (`hwcr0`).
    #[serde(default = "default_interface")]
    pub interface: String,
    /// The room's address on it, with the network's prefix (`10.77.0.1/24`).
    #[serde(default = "default_address")]
    pub address: String,
    /// The room's TCP port on that address.
    #[serde(default = "default_port")]
    pub port: u16,
    /// WireGuard's UDP port on the host.
    #[serde(default = "default_wg_port")]
    pub wg_port: u16,
    /// What operators' devices dial (`host.example.org:51820`).
    pub endpoint: String,
    /// The address operators' browsers open (`https://control.example.org`);
    /// passkeys are bound to its host name. https needs `tls_cert` and
    /// `tls_key`; plain http only for `localhost` (a tunnel, tests).
    pub origin: String,
    /// PEM certificate chain for the origin's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_cert: Option<PathBuf>,
    /// PEM private key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_key: Option<PathBuf>,
}

fn default_interface() -> String {
    "hwcr0".into()
}
fn default_address() -> String {
    "10.77.0.1/24".into()
}
fn default_port() -> u16 {
    8443
}
fn default_wg_port() -> u16 {
    51820
}

impl DoorConfig {
    /// The room's own address and the network's prefix length.
    pub fn net(&self) -> Result<(Ipv4Addr, u8)> {
        let (a, p) = self
            .address
            .split_once('/')
            .context("[door] address needs a prefix length (10.77.0.1/24)")?;
        let a: Ipv4Addr = a.parse().context("[door] address")?;
        let p: u8 = p.parse().context("[door] address prefix")?;
        if !(16..=30).contains(&p) {
            bail!("[door] address: a prefix from /16 to /30");
        }
        Ok((a, p))
    }

    pub fn check(&self) -> Result<()> {
        self.net()?;
        let ok = self
            .interface
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if self.interface.is_empty() || self.interface.len() > 15 || !ok {
            bail!("[door] interface: a Linux interface name (at most 15 letters, digits, - or _)");
        }
        if !self.endpoint.contains(':') {
            bail!("[door] endpoint: host:port that operators' devices dial");
        }
        let rp = engine_auth::webauthn::RelyingParty::from_url(&self.origin)
            .context("[door] origin: an https:// address (http:// only for localhost)")?;
        if rp.origin.starts_with("https://") {
            if self.tls_cert.is_none() || self.tls_key.is_none() {
                bail!("[door] origin is https: set tls_cert and tls_key (PEM) for its name");
            }
        } else if rp.id != "localhost" {
            bail!(
                "[door] origin: browsers only offer passkeys on https (http:// only for localhost)"
            );
        }
        Ok(())
    }
}

/// Whether `iface` is a WireGuard interface (the kernel's `DEVTYPE`).
pub fn is_wireguard(iface: &str) -> bool {
    std::fs::read_to_string(format!("/sys/class/net/{iface}/uevent"))
        .map(|u| u.lines().any(|l| l == "DEVTYPE=wireguard"))
        .unwrap_or(false)
}

/// The door's listener: refuses to start unless the interface is
/// WireGuard, then binds its address on that interface only.
pub fn open(cfg: &DoorConfig) -> Result<std::net::TcpListener> {
    cfg.check()?;
    if LOOPBACK_DOOR && cfg.interface == "lo" {
        return loopback(cfg);
    }
    if !is_wireguard(&cfg.interface) {
        bail!(
            "{} is not a WireGuard interface (or is not up); the control room only listens there. \
             Bring it up with `systemctl start wg-quick@{}` (after `engine control-room install`)",
            cfg.interface,
            cfg.interface
        );
    }
    let (a, _) = cfg.net()?;
    bind(SocketAddr::new(IpAddr::V4(a), cfg.port), &cfg.interface)
}

/// Whether this build may open the browser checks' loopback door (D026):
/// debug builds with `fault-injection` only, the same gate as the software
/// passkey. A release build, or one without the feature, refuses every
/// interface but WireGuard.
pub const LOOPBACK_DOOR: bool = cfg!(all(feature = "fault-injection", debug_assertions));

/// The checks' door: 127.0.0.1 on `lo`, nothing else, with a
/// `http://localhost` origin. Sign-in and the lever re-checks are the
/// same passkeys as on the WireGuard door.
fn loopback(cfg: &DoorConfig) -> Result<std::net::TcpListener> {
    let (a, _) = cfg.net()?;
    let rp = engine_auth::webauthn::RelyingParty::from_url(&cfg.origin).context("[door] origin")?;
    if a != Ipv4Addr::LOCALHOST || rp.id != "localhost" {
        bail!(
            "the loopback door (fault-injection debug builds only) listens on 127.0.0.1 \
             with an http://localhost origin, nothing else"
        );
    }
    eprintln!("control room: LOOPBACK DOOR for the browser checks (fault-injection debug build)");
    bind(SocketAddr::new(IpAddr::V4(a), cfg.port), "lo")
}

/// Bind `addr` on interface `iface` only.
pub fn bind(addr: SocketAddr, iface: &str) -> Result<std::net::TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    s.set_reuse_address(true)?;
    s.bind_device(Some(iface.as_bytes()))
        .with_context(|| format!("binding to interface {iface}"))?;
    s.bind(&addr.into())
        .with_context(|| format!("binding {addr} on {iface}"))?;
    s.listen(128)?;
    s.set_nonblocking(true)?;
    Ok(s.into())
}

/// The door's TLS settings, when its origin is https, with the
/// certificate they serve (reloaded on renewal, [`CertStore::watch`]).
pub fn tls(cfg: &DoorConfig) -> Result<Option<(Arc<ServerConfig>, Arc<CertStore>)>> {
    let (Some(cert), Some(key)) = (&cfg.tls_cert, &cfg.tls_key) else {
        return Ok(None);
    };
    let certs = Arc::new(CertStore::load(cert, key)?);
    let mut c = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(certs.clone());
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Some((Arc::new(c), certs)))
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(tokio_rustls::rustls::crypto::ring::default_provider())
}

/// The door's certificate and key, read from files the room does not
/// write (Caddy's store, D021) and swapped in whole when they change:
/// handshakes in flight keep the pair they started with, new ones get
/// the new pair, and no connection is dropped.
#[derive(Debug)]
pub struct CertStore {
    cert: PathBuf,
    key: PathBuf,
    current: RwLock<(Arc<CertifiedKey>, [u8; 32])>,
}

impl CertStore {
    pub fn load(cert: &Path, key: &Path) -> Result<CertStore> {
        let (ck, sum) = read_pair(cert, key)?;
        Ok(CertStore {
            cert: cert.to_path_buf(),
            key: key.to_path_buf(),
            current: RwLock::new((Arc::new(ck), sum)),
        })
    }

    /// Read the files again: `Ok(true)` when a new pair is now served,
    /// `Ok(false)` when they are unchanged. A pair that fails to read or
    /// does not match leaves the old one serving.
    pub fn reload(&self) -> Result<bool> {
        let (ck, sum) = read_pair(&self.cert, &self.key)?;
        let mut cur = self.current.write().unwrap_or_else(|p| p.into_inner());
        if cur.1 == sum {
            return Ok(false);
        }
        *cur = (Arc::new(ck), sum);
        Ok(true)
    }

    /// The served certificate's DER (tests and the log).
    pub fn served(&self) -> Vec<u8> {
        let cur = self.current.read().unwrap_or_else(|p| p.into_inner());
        cur.0.cert.first().map(|c| c.to_vec()).unwrap_or_default()
    }

    /// Reload on renewal without a restart: when either file's folder
    /// changes (inotify; Caddy writes beside and renames) and on SIGHUP.
    /// Events are gathered for a second, so a pair written one file at a
    /// time is read once both are there. `said` hears each outcome (the
    /// room's audit log). An error means the folder watch did not start;
    /// SIGHUP still works.
    pub fn watch(self: Arc<Self>, said: impl Fn(Result<bool>) + Send + 'static) -> Result<()> {
        use notify::{RecursiveMode, Watcher as _};
        let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(1);
        let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
            .context("SIGHUP handler")?;
        let ftx = tx.clone();
        let watcher = (|| -> Result<notify::RecommendedWatcher> {
            let mut w = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
                if ev.is_ok_and(|e| !matches!(e.kind, notify::EventKind::Access(_))) {
                    // Full means a reload is already due: nothing is lost.
                    let _ = ftx.try_send(());
                }
            })
            .context("watching the door's certificate")?;
            let mut dirs: Vec<&Path> = [&self.cert, &self.key]
                .iter()
                .filter_map(|p| p.parent())
                .collect();
            dirs.dedup();
            for d in dirs {
                w.watch(d, RecursiveMode::NonRecursive)
                    .with_context(|| format!("watching {}", d.display()))?;
            }
            Ok(w)
        })();
        let (watcher, failed) = match watcher {
            Ok(w) => (Some(w), None),
            Err(e) => (None, Some(e)),
        };
        tokio::spawn(async move {
            tokio::spawn(async move {
                while hup.recv().await.is_some() {
                    let _ = tx.try_send(());
                }
            });
            let _watcher = watcher;
            while rx.recv().await.is_some() {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                while rx.try_recv().is_ok() {}
                let me = self.clone();
                let r = tokio::task::spawn_blocking(move || me.reload())
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
                said(r);
            }
        });
        // SIGHUP works either way; the caller says the watch did not start.
        match failed {
            Some(e) => Err(e.context("SIGHUP (systemctl reload) still reloads it")),
            None => Ok(()),
        }
    }
}

impl ResolvesServerCert for CertStore {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(
            self.current
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .0
                .clone(),
        )
    }
}

/// A certificate chain and its key, checked to match, and a digest of
/// both files' bytes (what tells a renewal from a touch).
fn read_pair(cert: &Path, key: &Path) -> Result<(CertifiedKey, [u8; 32])> {
    use sha2::Digest as _;
    use tokio_rustls::rustls::pki_types::pem::PemObject as _;
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let cb = std::fs::read(cert).with_context(|| format!("reading {}", cert.display()))?;
    let kb = std::fs::read(key).with_context(|| format!("reading {}", key.display()))?;
    let chain = CertificateDer::pem_slice_iter(&cb)
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("reading {}", cert.display()))?;
    if chain.is_empty() {
        bail!("{} holds no certificate", cert.display());
    }
    let k =
        PrivateKeyDer::from_pem_slice(&kb).with_context(|| format!("reading {}", key.display()))?;
    let ck = CertifiedKey::from_der(chain, k, &provider())
        .context("the door's certificate and key do not match")?;
    let mut h = sha2::Sha256::new();
    h.update(&cb);
    h.update([0]);
    h.update(&kb);
    Ok((ck, h.finalize().into()))
}

/// A TLS listener for `axum::serve`: handshakes run in their own tasks
/// (at most 10 s each), so a slow peer never holds the accept loop.
pub struct TlsListener {
    rx: tokio::sync::mpsc::Receiver<(
        tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
        SocketAddr,
    )>,
    addr: SocketAddr,
}

impl TlsListener {
    pub fn new(l: tokio::net::TcpListener, tls: Arc<ServerConfig>) -> Result<Self> {
        let addr = l.local_addr()?;
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let acceptor = tokio_rustls::TlsAcceptor::from(tls);
        tokio::spawn(async move {
            loop {
                let Ok((s, peer)) = l.accept().await else {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                };
                let (a, tx) = (acceptor.clone(), tx.clone());
                tokio::spawn(async move {
                    let hs = tokio::time::timeout(std::time::Duration::from_secs(10), a.accept(s));
                    if let Ok(Ok(t)) = hs.await {
                        let _ = tx.send((t, peer)).await;
                    }
                });
            }
        });
        Ok(TlsListener { rx, addr })
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await {
            Some(c) => c,
            // The accept task never ends while the listener lives.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.addr)
    }
}

// ----- keys and peers --------------------------------------------------------------

fn b64std(b: &[u8]) -> String {
    // WireGuard's keys are standard base64 with padding.
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn unb64std(s: &str) -> Option<[u8; 32]> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(s.trim())
        .ok()?
        .try_into()
        .ok()
}

/// A new key pair: (private, public), WireGuard's base64.
pub fn keypair() -> Result<(String, String)> {
    let mut b = [0u8; 32];
    getrandom::getrandom(&mut b).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    let s = x25519_dalek::StaticSecret::from(b);
    b.fill(0);
    let p = x25519_dalek::PublicKey::from(&s);
    Ok((b64std(s.as_bytes()), b64std(p.as_bytes())))
}

pub fn public_of(private: &str) -> Option<String> {
    let s = x25519_dalek::StaticSecret::from(unb64std(private)?);
    Some(b64std(x25519_dalek::PublicKey::from(&s).as_bytes()))
}

fn wg_key_path(state: &Path) -> PathBuf {
    state.join("wg.key")
}

/// The door's private key, made on first use.
pub fn door_key(state: &Path) -> Result<String> {
    let p = wg_key_path(state);
    match std::fs::read_to_string(&p) {
        Ok(k) if public_of(&k).is_some() => Ok(k.trim().to_string()),
        Ok(_) => bail!("{} is not a WireGuard key", p.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let (private, _) = keypair()?;
            use std::io::Write as _;
            let mut f = key::owner_only(&p, false)?;
            writeln!(f, "{private}")?;
            f.sync_all()?;
            Ok(private)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

/// The next free address on the door's network.
fn next_address(cfg: &DoorConfig, peers: &[Peer]) -> Result<Ipv4Addr> {
    let (own, prefix) = cfg.net()?;
    let mask = u32::MAX << (32 - prefix);
    let net = u32::from(own) & mask;
    let last = net | !mask;
    (net + 1..last)
        .map(Ipv4Addr::from)
        .find(|a| *a != own && !peers.iter().any(|p| p.address == a.to_string()))
        .context("the door's network is full; widen [door] address")
}

/// A new operator device: its client config (holding its private key,
/// shown once, never stored).
pub fn add_peer(store: &Store, cfg: &DoorConfig, name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
        bail!("a device's name is 1 to 64 printable characters");
    }
    let door_public = public_of(&door_key(&store.dir)?).context("the door's key")?;
    let (private, public) = keypair()?;
    let (own, _) = cfg.net()?;
    let address = store.write(|d| {
        if d.peers.iter().any(|p| p.name == name) {
            bail!("there is already a device named {name:?}");
        }
        let a = next_address(cfg, &d.peers)?;
        d.peers.push(Peer {
            name: name.to_string(),
            public_key: public,
            address: a.to_string(),
            added: now_unix(),
        });
        Ok(a)
    })?;
    write_interface(store, cfg)?;
    Ok(format!(
        "[Interface]\nPrivateKey = {private}\nAddress = {address}/32\n\n\
         [Peer]\nPublicKey = {door_public}\nEndpoint = {}\nAllowedIPs = {own}/32\nPersistentKeepalive = 25\n",
        cfg.endpoint
    ))
}

pub fn remove_peer(store: &Store, cfg: &DoorConfig, name: &str) -> Result<()> {
    store.write(|d| {
        let n = d.peers.len();
        d.peers.retain(|p| p.name != name);
        if d.peers.len() == n {
            bail!("no device named {name:?}");
        }
        Ok(())
    })?;
    write_interface(store, cfg).map(|_| ())
}

/// Where root's `wg-quick@<interface>` reads the door's interface.
pub const WG_ETC: &str = "/etc/wireguard";

/// The `[Interface]` section, from checked values only: the key
/// re-encoded from its 32 bytes, the address re-printed from its parts.
fn interface_section(private: &str, cfg: &DoorConfig) -> Result<String> {
    let key = unb64std(private).context("the door's key is not a WireGuard key")?;
    let (a, p) = cfg.net()?;
    Ok(format!(
        "# Written by `engine control-room`; changes here are replaced.\n\
         [Interface]\nPrivateKey = {}\nAddress = {a}/{p}\nListenPort = {}\n",
        b64std(&key),
        cfg.wg_port
    ))
}

/// `<etc>/<interface>.conf` for root's `wg-quick@<interface>`, written by
/// `install` as root: the interface alone, never the room's own file.
/// wg-quick runs a config's hook lines as root, and the room's state is
/// the room's to write; the room puts its peers into the kernel itself
/// when it starts ([`apply`]).
pub fn write_root_interface(state: &Path, cfg: &DoorConfig, etc: &Path) -> Result<PathBuf> {
    cfg.check()?;
    let text = interface_section(&door_key(state)?, cfg)?;
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(etc)
        .with_context(|| format!("creating {}", etc.display()))?;
    let p = etc.join(format!("{}.conf", cfg.interface));
    let tmp = etc.join(format!(".{}.conf.new", cfg.interface));
    let _ = std::fs::remove_file(&tmp);
    {
        use std::io::Write as _;
        let mut f = key::owner_only(&tmp, false)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &p)?;
    Ok(p)
}

/// `<state>/<interface>.conf`: the room's record of the door and its
/// peers (`wg syncconf` takes it). Root's wg-quick reads its own copy
/// ([`write_root_interface`]), never this one.
pub fn write_interface(store: &Store, cfg: &DoorConfig) -> Result<PathBuf> {
    let private = door_key(&store.dir)?;
    let mut s = interface_section(&private, cfg)?;
    store.read(|d| {
        for p in &d.peers {
            s.push_str(&format!(
                "\n# {}\n[Peer]\nPublicKey = {}\nAllowedIPs = {}/32\n",
                p.name.replace('\n', " "),
                p.public_key,
                p.address
            ));
        }
    });
    let p = store.dir.join(format!("{}.conf", cfg.interface));
    let tmp = store.dir.join(format!("{}.conf.new", cfg.interface));
    {
        use std::io::Write as _;
        let mut f = key::owner_only(&tmp, false)?;
        f.write_all(s.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &p)?;
    Ok(p)
}

/// The record as the kernel takes it (`wg::apply`).
pub fn device(store: &Store, cfg: &DoorConfig) -> Result<super::wg::Device> {
    let private = unb64std(&door_key(&store.dir)?).context("the door's key")?;
    let peers = store.read(|d| {
        d.peers
            .iter()
            .map(|p| {
                let k = unb64std(&p.public_key)
                    .with_context(|| format!("the key of device {:?}", p.name))?;
                let a = p
                    .address
                    .parse()
                    .with_context(|| format!("the address of device {:?}", p.name))?;
                Ok((k, a))
            })
            .collect::<Result<Vec<_>>>()
    })?;
    Ok(super::wg::Device {
        interface: cfg.interface.clone(),
        private_key: private,
        port: cfg.wg_port,
        peers,
    })
}

/// Make the kernel's WireGuard device match the record, and say so in
/// the audit log either way. The record is already written: a failure
/// here leaves it for the room's next start (which applies it again).
pub fn apply(store: &Store, cfg: &DoorConfig, actor: &str) -> Result<super::wg::Applied> {
    let r = device(store, cfg).and_then(|d| super::wg::apply(&d));
    match &r {
        Ok(a) => store.audit_or_alert(
            actor,
            "wireguard applied",
            &format!("{}: {a}", cfg.interface),
        ),
        Err(e) => store.audit_or_alert(
            actor,
            "wireguard not applied",
            &format!("{}: {e:#}", cfg.interface),
        ),
    }
    r
}

// ----- QR codes --------------------------------------------------------------------

fn qr(text: &str) -> Result<qrcode::QrCode> {
    qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::L)
        .context("too long for a QR code")
}

/// A QR code for a terminal: two rows of modules per line, with the quiet
/// zone, dark on light whatever the terminal's colours.
pub fn qr_text(text: &str) -> Result<String> {
    let code = qr(text)?;
    let w = code.width();
    let dark = |x: isize, y: isize| {
        x >= 0
            && y >= 0
            && (x as usize) < w
            && (y as usize) < w
            && code[(x as usize, y as usize)] == qrcode::Color::Dark
    };
    let q = 2isize;
    let mut out = String::new();
    let mut y = -q;
    while y < w as isize + q {
        out.push_str("\x1b[30;47m");
        for x in -q..w as isize + q {
            out.push(match (dark(x, y), dark(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        out.push_str("\x1b[0m\n");
        y += 2;
    }
    Ok(out)
}

/// The same code as SVG (the console's page).
pub fn qr_svg(text: &str) -> Result<String> {
    Ok(qr(text)?
        .render::<qrcode::render::svg::Color<'_>>()
        .min_dimensions(240, 240)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DoorConfig {
        DoorConfig {
            interface: "hwcr0".into(),
            address: "10.77.0.1/29".into(),
            port: 8443,
            wg_port: 51820,
            endpoint: "host.example.org:51820".into(),
            origin: "https://control.example.org".into(),
            tls_cert: None,
            tls_key: None,
        }
    }

    #[test]
    fn public_keys_match_rfc_7748() {
        // RFC 7748 section 6.1, Alice's pair, in WireGuard's base64.
        let hex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        };
        let private = b64std(&hex(
            "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        ));
        let public = b64std(&hex(
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
        ));
        assert_eq!(public_of(&private).as_deref(), Some(public.as_str()));
        let (sk, pk) = keypair().unwrap();
        assert_eq!(public_of(&sk), Some(pk));
        assert_eq!(public_of("not base64"), None);
    }

    #[test]
    fn peers_get_keys_addresses_and_a_config() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::open(&t.path().join("room")).unwrap();
        let c = cfg();
        let conf = add_peer(&s, &c, "ana's phone").unwrap();
        assert!(conf.contains("Address = 10.77.0.2/32"));
        assert!(conf.contains("AllowedIPs = 10.77.0.1/32"));
        assert!(conf.contains("Endpoint = host.example.org:51820"));
        let private = conf
            .lines()
            .find_map(|l| l.strip_prefix("PrivateKey = "))
            .unwrap();
        let public = public_of(private).unwrap();
        assert_eq!(s.read(|d| d.peers[0].public_key.clone()), public);
        assert!(add_peer(&s, &c, "ana's phone").is_err());
        let iface = std::fs::read_to_string(s.dir.join("hwcr0.conf")).unwrap();
        assert!(iface.contains(&public) && iface.contains("ListenPort = 51820"));
        assert!(
            !iface.contains(private),
            "a device's private key is never kept"
        );
        // /29: .1 is the room, .2 to .6 for devices, then full.
        for n in 0..4 {
            add_peer(&s, &c, &format!("d{n}")).unwrap();
        }
        assert!(add_peer(&s, &c, "one too many").is_err());
        remove_peer(&s, &c, "d0").unwrap();
        assert!(
            add_peer(&s, &c, "again")
                .unwrap()
                .contains("Address = 10.77.0.3/32")
        );
        assert!(!qr_text(&conf).unwrap().is_empty());
        assert!(qr_svg(&conf).unwrap().starts_with("<?xml"));
    }

    #[test]
    fn passkeys_need_a_secure_origin() {
        let mut c = cfg();
        assert!(c.check().unwrap_err().to_string().contains("tls_cert"));
        c.origin = "http://control.example.org".into();
        assert!(
            c.check()
                .unwrap_err()
                .to_string()
                .contains("only for localhost")
        );
        c.origin = "http://localhost:8443".into();
        c.check().unwrap();
        c.origin = "https://control.example.org".into();
        c.tls_cert = Some("/nonexistent/cert.pem".into());
        c.tls_key = Some("/nonexistent/key.pem".into());
        c.check().unwrap();
        assert!(tls(&c).is_err(), "a missing certificate stops startup");
    }

    /// A test-only certificate for `localhost` (rcgen, a dev-dependency).
    fn test_cert(dir: &Path, tag: &str) -> (PathBuf, PathBuf, Vec<u8>) {
        let c = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let (cp, kp) = (
            dir.join(format!("{tag}.crt")),
            dir.join(format!("{tag}.key")),
        );
        std::fs::write(&cp, c.cert.pem()).unwrap();
        std::fs::write(&kp, c.signing_key.serialize_pem()).unwrap();
        (cp, kp, c.cert.der().to_vec())
    }

    /// One handshake with the door, trusting only `der`; the answer to
    /// `GET /health`.
    async fn handshake(port: u16, der: &[u8]) -> std::io::Result<String> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio_rustls::rustls::{ClientConfig, RootCertStore};
        let mut roots = RootCertStore::empty();
        roots.add(der.to_vec().into()).unwrap();
        let cc = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        let name = tokio_rustls::rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut t = tokio_rustls::TlsConnector::from(Arc::new(cc))
            .connect(name, tcp)
            .await?;
        t.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut out = String::new();
        t.read_to_string(&mut out).await?;
        Ok(out)
    }

    /// The door's TLS: a real handshake on a socket bound to `lo` (the
    /// device binding a WireGuard door uses), then a renewed certificate
    /// served without a restart, picked up by the folder watch; a pair
    /// that does not match is refused and the served one stays.
    #[tokio::test]
    async fn the_door_speaks_tls_and_reloads_a_renewed_certificate() {
        let d = tempfile::tempdir().unwrap();
        let (cp, kp, first) = test_cert(d.path(), "door");
        let mut c = cfg();
        c.origin = "https://localhost".into();
        c.tls_cert = Some(cp.clone());
        c.tls_key = Some(kp.clone());
        let (server, certs) = tls(&c).unwrap().unwrap();
        let (tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
        certs
            .clone()
            .watch(move |r| {
                let _ = tx.send(r.map_err(|e| e.to_string()));
            })
            .unwrap();
        let l = bind("127.0.0.1:0".parse().unwrap(), "lo").unwrap();
        let port = l.local_addr().unwrap().port();
        let l = tokio::net::TcpListener::from_std(l).unwrap();
        let app = axum::Router::new().route("/health", axum::routing::get(|| async { "ok" }));
        tokio::spawn(async move {
            axum::serve(TlsListener::new(l, server).unwrap(), app)
                .await
                .unwrap()
        });

        let r = handshake(port, &first).await.unwrap();
        assert!(r.starts_with("HTTP/1.1 200") && r.ends_with("ok"), "{r}");

        // Renewal: Caddy writes beside and renames into place.
        let (np, nk, second) = test_cert(d.path(), "renewed");
        std::fs::rename(&nk, &kp).unwrap();
        std::fs::rename(&np, &cp).unwrap();
        let mut reloaded = false;
        while let Ok(Some(r)) =
            tokio::time::timeout(std::time::Duration::from_secs(10), heard.recv()).await
        {
            if r == Ok(true) {
                reloaded = true;
                break;
            }
        }
        assert!(reloaded, "the watch did not reload the renewed pair");
        assert_eq!(certs.served(), second);
        let r = handshake(port, &second).await.unwrap();
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        assert!(
            handshake(port, &first).await.is_err(),
            "the old certificate is no longer served"
        );

        // A key that is not the certificate's: refused, the pair stays.
        let (_, other, _) = test_cert(d.path(), "other");
        std::fs::copy(&other, &kp).unwrap();
        assert!(certs.reload().is_err());
        assert_eq!(certs.served(), second);
        assert!(handshake(port, &second).await.is_ok());
    }

    /// Root's wg-quick runs hook lines as root: its file holds the
    /// interface alone, rebuilt from checked values, owner-only.
    #[test]
    fn root_s_interface_file_is_the_interface_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let d = tempfile::tempdir().unwrap();
        let state = d.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let etc = d.path().join("wireguard");
        let mut c = cfg();
        c.origin = "http://localhost:8443".into();
        let p = write_root_interface(&state, &c, &etc).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        let keys: Vec<&str> = text
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .map(|l| l.split(" = ").next().unwrap())
            .collect();
        assert_eq!(keys, ["[Interface]", "PrivateKey", "Address", "ListenPort"]);
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // A key file with a hook line after it is not a key.
        std::fs::write(
            state.join("wg.key"),
            format!("{}\nPostUp = touch /x\n", door_key(&state).unwrap()),
        )
        .unwrap();
        assert!(write_root_interface(&state, &c, &etc).is_err());
    }

    #[test]
    fn without_wireguard_there_is_no_door() {
        let mut c = cfg();
        c.interface = "eth0".into();
        c.origin = "http://localhost:8443".into();
        assert!(!is_wireguard("eth0"));
        let e = open(&c).unwrap_err().to_string();
        assert!(e.contains("not a WireGuard interface"), "{e}");
    }

    /// D026: a release build, or one without `fault-injection`, never
    /// listens on loopback, even when asked for exactly the checks' door.
    #[cfg(not(all(feature = "fault-injection", debug_assertions)))]
    #[test]
    fn this_build_has_no_loopback_door() {
        const { assert!(!LOOPBACK_DOOR) };
        let mut c = cfg();
        c.interface = "lo".into();
        c.address = "127.0.0.1/24".into();
        c.port = 0;
        c.origin = "http://localhost:8443".into();
        assert!(!is_wireguard("lo"));
        let e = open(&c).unwrap_err().to_string();
        assert!(e.contains("not a WireGuard interface"), "{e}");
    }

    /// D026: the fault-injection debug build's loopback door is
    /// 127.0.0.1 with a localhost origin, and nothing wider.
    #[cfg(all(feature = "fault-injection", debug_assertions))]
    #[test]
    fn the_loopback_door_is_127_0_0_1_only() {
        const { assert!(LOOPBACK_DOOR) };
        let mut c = cfg();
        c.interface = "lo".into();
        c.address = "127.0.0.1/24".into();
        c.port = 0;
        c.origin = "http://localhost:8443".into();
        let l = open(&c).unwrap();
        assert_eq!(l.local_addr().unwrap().ip(), Ipv4Addr::LOCALHOST);
        c.address = "127.0.0.2/24".into();
        assert!(open(&c).is_err(), "another loopback address");
        c.address = "127.0.0.1/24".into();
        c.origin = "https://control.example.org".into();
        c.tls_cert = Some("/nonexistent/cert.pem".into());
        c.tls_key = Some("/nonexistent/key.pem".into());
        assert!(open(&c).is_err(), "a non-localhost origin");
        let mut e = cfg();
        e.interface = "eth0".into();
        e.origin = "http://localhost:8443".into();
        assert!(open(&e).is_err(), "any other interface");
    }

    /// The door's socket answers on its address and interface only:
    /// the host's other (public) address gets no reply on that port.
    #[test]
    fn the_public_address_gets_no_reply() {
        let l = bind("127.0.0.1:0".parse().unwrap(), "lo").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
        // The address this host would use towards the internet (no packet
        // is sent: a UDP connect only picks a route).
        let u = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        let public = u
            .connect("192.0.2.1:9")
            .ok()
            .and_then(|_| u.local_addr().ok())
            .map(|a| a.ip());
        match public {
            Some(ip) if !ip.is_loopback() && !ip.is_unspecified() => {
                let r = std::net::TcpStream::connect_timeout(
                    &SocketAddr::new(ip, port),
                    std::time::Duration::from_secs(2),
                );
                assert!(r.is_err(), "{ip}:{port} answered");
            }
            _ => eprintln!("no non-loopback address on this host; checked loopback only"),
        }
    }
}
