//! The running server's watch on the storage floor
//! (`engine_core::storage`): when it is reached, and when there is room
//! again, the log and the operator alert stream say so. Each write checks
//! for itself; this only tells people.

use std::path::PathBuf;
use std::time::Duration;

use engine_core::storage::{self, Room};

const EVERY: Duration = Duration::from_secs(5);

/// Whether the state changes: full at the floor, and room again only a
/// tenth above it, so a disk at the edge isn't reported over and over.
fn turn(full: bool, r: Room) -> Option<bool> {
    match full {
        false if r.is_full() => Some(true),
        true if r.free >= r.floor + r.floor / 10 => Some(false),
        _ => None,
    }
}

pub(crate) async fn watch(site: PathBuf, #[cfg(feature = "auth")] auth: engine_auth::Auth) {
    let mut tick = tokio::time::interval(EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut full = false;
    // The alert waits here until the database takes it.
    #[cfg(feature = "auth")]
    let mut alert = None;
    loop {
        tick.tick().await;
        // `statvfs` on a network filesystem can block.
        let at = site.clone();
        let room = tokio::task::spawn_blocking(move || storage::room(&at)).await;
        let Ok(Some(r)) = room else { continue };
        let (free, floor) = (r.free >> 20, r.floor >> 20);
        match turn(full, r) {
            Some(true) => {
                full = true;
                engine_core::log::error(&format!(
                    "ALERT: storage floor reached ({free} MiB free, floor {floor} MiB): site \
                     writes are refused, pages are still served"
                ));
                #[cfg(feature = "auth")]
                {
                    alert = Some(raise(free, floor));
                }
            }
            Some(false) => {
                full = false;
                engine_core::log::info(&format!(
                    "storage: room again ({free} MiB free, floor {floor} MiB): site writes are \
                     taken"
                ));
            }
            None => {}
        }
        #[cfg(feature = "auth")]
        if let Some(a) = &alert
            && !auth.db().health().is_down()
            && auth.raise_alert(a.clone()).await.is_some()
        {
            alert = None;
        }
    }
}

#[cfg(feature = "auth")]
fn raise(free: u64, floor: u64) -> engine_auth::alerts::Raise {
    engine_auth::alerts::Raise {
        kind: engine_auth::alerts::kind::STORAGE_FULL,
        severity: engine_auth::alerts::Severity::Critical,
        subject: format!(
            "Out of storage space: {free} MiB free, {floor} MiB are kept free. New content, \
             uploads and form posts are refused until there is room."
        ),
        detail: serde_json::json!({ "free_mib": free, "floor_mib": floor }),
        key: "storage_full".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_turns_once_at_the_floor_and_back_above_it() {
        let r = |free| Room {
            free,
            total: 10_000,
            floor: 1000,
        };
        assert_eq!(turn(false, r(1001)), None);
        assert_eq!(turn(false, r(1000)), Some(true));
        assert_eq!(turn(true, r(900)), None);
        assert_eq!(turn(true, r(1099)), None);
        assert_eq!(turn(true, r(1100)), Some(false));
    }
}
