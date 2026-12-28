//! The site's end of sharing on its control socket (D055): the room asks
//! what this site offers and wants, takes its bundle, and brings it the
//! bundles it subscribed to. The work itself is
//! [`engine_admin::sharing::Sharing`], on the site's own runtime: an
//! import must not hold the control room's thread.

use std::time::Duration;

use engine_admin::sharing::{Announce, Sharing};
use engine_db::share_format::ShareEnvelope;
use serde_json::{Value as Json, json};

use super::ControlRoom;
use super::socket::Answer;

/// How long a bundle's bytes may take to arrive (a local socket).
pub const BODY_WAIT: Duration = Duration::from_secs(60);

fn yes(message: String, data: Json) -> Answer {
    Answer {
        ok: true,
        message,
        data,
    }
}

fn no(message: String) -> Answer {
    Answer {
        ok: false,
        message,
        data: Json::Null,
    }
}

impl ControlRoom {
    /// Sharing on this site (once, when the server is wired).
    pub fn set_sharing(&self, s: Sharing, rt: tokio::runtime::Handle) {
        let _ = self.share.set((s, rt));
    }

    /// Run `f` on the site's runtime.
    async fn sharing<T, F>(&self, f: impl FnOnce(Sharing) -> F) -> anyhow::Result<T>
    where
        T: Send + 'static,
        F: Future<Output = anyhow::Result<T>> + Send + 'static,
    {
        let Some((s, rt)) = self.share.get() else {
            anyhow::bail!("this site has no sharing (the server is still starting)");
        };
        rt.spawn(f(s.clone())).await?
    }

    /// The database sleeps or is down: the room comes back later, and
    /// never wakes it.
    fn resting(&self) -> bool {
        self.pools.site.health().is_asleep() || self.pools.site.health().is_down()
    }
}

pub(super) async fn status(c: &ControlRoom) -> Answer {
    if c.resting() {
        return yes("asleep".into(), json!({ "asleep": true }));
    }
    let r = c.sharing(|s: Sharing| async move { engine_db::sleep::quietly(s.status()).await });
    match r.await {
        Ok(s) => yes(String::new(), json!(s)),
        Err(e) => no(format!("{e:#}")),
    }
}

pub(super) async fn announced(c: &ControlRoom, a: Announce) -> Answer {
    if c.resting() {
        return yes("asleep".into(), json!([]));
    }
    let r = c
        .sharing(move |s: Sharing| async move { engine_db::sleep::quietly(s.announced(&a)).await });
    match r.await {
        Ok(w) => yes(String::new(), json!(w)),
        Err(e) => no(format!("{e:#}")),
    }
}

pub(super) async fn bundle(c: &ControlRoom, sha256: String) -> (Answer, Option<Vec<u8>>) {
    match c
        .sharing(move |s: Sharing| async move { s.bundle(&sha256).await })
        .await
    {
        Ok(Some(b)) => (yes(String::new(), json!({ "bytes": b.len() })), Some(b)),
        Ok(None) => (no("no such bundle".into()), None),
        Err(e) => (no(format!("{e:#}")), None),
    }
}

pub(super) async fn check(c: &ControlRoom, e: &ShareEnvelope) -> Answer {
    let e = e.clone();
    match c
        .sharing(move |s: Sharing| async move { s.check(&e).await })
        .await
    {
        Ok(()) => yes("send it".into(), Json::Null),
        Err(e) => {
            super::alert(&format!("a share bundle was refused: {e:#}"));
            no(format!("{e:#}"))
        }
    }
}

pub(super) async fn receive(c: &ControlRoom, e: ShareEnvelope, zip: Vec<u8>) -> Answer {
    match c
        .sharing(move |s: Sharing| async move { s.receive(&e, &zip).await })
        .await
    {
        Ok(m) => yes(m, Json::Null),
        Err(e) => {
            super::alert(&format!("a share bundle was not imported: {e:#}"));
            no(format!("{e:#}"))
        }
    }
}
