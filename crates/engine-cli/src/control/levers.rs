//! The levers: one vocabulary for the panel, `engine control` and the
//! control socket.

use engine_core::compartments::Compartment;
use engine_core::control::{Mode, Net};
use serde::{Deserialize, Serialize};

/// What a pause or resume acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pausable {
    /// Every job queue: background jobs, mail and webhooks.
    Jobs,
    Publishing,
    Editing,
}

impl Pausable {
    pub fn name(self) -> &'static str {
        match self {
            Pausable::Jobs => "jobs",
            Pausable::Publishing => "publishing",
            Pausable::Editing => "editing",
        }
    }

    pub fn from_name(s: &str) -> Option<Pausable> {
        match s {
            "jobs" | "job-queues" | "queues" => Some(Pausable::Jobs),
            "publishing" | "publish" => Some(Pausable::Publishing),
            "editing" | "edits" => Some(Pausable::Editing),
            _ => None,
        }
    }

    /// The compartments a pause switches off (publishing pauses the
    /// publisher itself instead).
    pub fn compartments(self) -> &'static [Compartment] {
        match self {
            Pausable::Jobs => &[Compartment::Jobs, Compartment::Mail, Compartment::Webhooks],
            Pausable::Publishing => &[],
            Pausable::Editing => &[Compartment::Editing],
        }
    }
}

/// One operator action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "lever", rename_all = "kebab-case")]
pub enum Lever {
    SwitchOff {
        compartment: String,
        #[serde(default)]
        reason: String,
    },
    /// Switch on, close its breaker, or try to start it now.
    BringBack {
        compartment: String,
    },
    Mode {
        mode: Mode,
    },
    Shed {
        level: u8,
    },
    Pause {
        what: Pausable,
    },
    Resume {
        what: Pausable,
    },
    /// Requests a second per address (0: no limit).
    RateLimit {
        per_second: u32,
    },
    Block {
        net: String,
    },
    Unblock {
        net: String,
    },
    Challenge {
        on: bool,
    },
    Hold {
        on: bool,
    },
    RevokeAll,
    RotateSecrets,
    Rollback,
    PurgeCdn,
}

impl Lever {
    /// The audit log's action for it.
    pub fn action(&self) -> String {
        match self {
            Lever::SwitchOff { .. } => "switch_off".into(),
            Lever::BringBack { .. } => "bring_back".into(),
            Lever::Mode { mode } => format!("mode_{}", mode.name().replace('-', "_")),
            Lever::Shed { .. } => "shed".into(),
            Lever::Pause { what } => format!("pause_{}", what.name()),
            Lever::Resume { what } => format!("resume_{}", what.name()),
            Lever::RateLimit { .. } => "rate_limit".into(),
            Lever::Block { .. } => "block".into(),
            Lever::Unblock { .. } => "unblock".into(),
            Lever::Challenge { on } => if *on { "challenge_on" } else { "challenge_off" }.into(),
            Lever::Hold { on } => if *on { "hold_on" } else { "hold_off" }.into(),
            Lever::RevokeAll => "revoke_all".into(),
            Lever::RotateSecrets => "rotate_secrets".into(),
            Lever::Rollback => "rollback".into(),
            Lever::PurgeCdn => "purge_cdn".into(),
        }
    }

    /// What it acts on, for the audit log (`object_type`, `object_id`).
    pub fn object(&self) -> (&'static str, String) {
        match self {
            Lever::SwitchOff { compartment, .. } | Lever::BringBack { compartment } => {
                ("compartment", compartment.clone())
            }
            Lever::Block { net } | Lever::Unblock { net } => ("network", net.clone()),
            Lever::Pause { what } | Lever::Resume { what } => ("queue", what.name().into()),
            _ => ("site", "site".into()),
        }
    }

    /// Whether it restores service (no re-check of credentials): bringing
    /// a compartment back, resuming, unblocking, normal mode, the check or
    /// the rate limit off, no shedding, the hold (it stops automation, it
    /// refuses nobody).
    pub fn restores(&self) -> bool {
        matches!(
            self,
            Lever::BringBack { .. }
                | Lever::Resume { .. }
                | Lever::Unblock { .. }
                | Lever::Mode { mode: Mode::Normal }
                | Lever::Challenge { on: false }
                | Lever::RateLimit { per_second: 0 }
                | Lever::Shed { level: 0 }
                | Lever::Hold { .. }
        )
    }

    /// Needs a second operator when the two-person rule is on.
    pub fn two_person(&self) -> bool {
        matches!(self, Lever::RevokeAll)
    }

    /// The lever that undoes it, where there is one.
    pub fn reverse(&self) -> Option<Lever> {
        Some(match self {
            Lever::SwitchOff { compartment, .. } => Lever::BringBack {
                compartment: compartment.clone(),
            },
            Lever::Mode { .. } => Lever::Mode { mode: Mode::Normal },
            Lever::Shed { .. } => Lever::Shed { level: 0 },
            Lever::Pause { what } => Lever::Resume { what: *what },
            Lever::Resume { what } => Lever::Pause { what: *what },
            Lever::RateLimit { .. } => Lever::RateLimit { per_second: 0 },
            Lever::Block { net } => Lever::Unblock { net: net.clone() },
            Lever::Unblock { net } => Lever::Block { net: net.clone() },
            Lever::Challenge { on } => Lever::Challenge { on: !on },
            Lever::Hold { on } => Lever::Hold { on: !on },
            Lever::BringBack { .. }
            | Lever::RevokeAll
            | Lever::RotateSecrets
            | Lever::Rollback
            | Lever::PurgeCdn => return None,
        })
    }

    /// A short description, for messages and the audit log's note.
    pub fn describe(&self) -> String {
        match self {
            Lever::SwitchOff {
                compartment,
                reason,
            } => {
                if reason.is_empty() {
                    format!("switch {compartment} off")
                } else {
                    format!("switch {compartment} off ({reason})")
                }
            }
            Lever::BringBack { compartment } => format!("bring {compartment} back"),
            Lever::Mode { mode } => format!("mode: {}", mode.name()),
            Lever::Shed { level } => format!("shedding level {level}"),
            Lever::Pause { what } => format!("pause {}", what.name()),
            Lever::Resume { what } => format!("resume {}", what.name()),
            Lever::RateLimit { per_second: 0 } => "no rate limit per address".into(),
            Lever::RateLimit { per_second } => {
                format!("at most {per_second} request(s) a second per address")
            }
            Lever::Block { net } => format!("block {net}"),
            Lever::Unblock { net } => format!("unblock {net}"),
            Lever::Challenge { on: true } => "\"under attack\" check on".into(),
            Lever::Challenge { on: false } => "\"under attack\" check off".into(),
            Lever::Hold { on: true } => "hold automatic recovery".into(),
            Lever::Hold { on: false } => "release the hold".into(),
            Lever::RevokeAll => "revoke every session and API token".into(),
            Lever::RotateSecrets => "rotate the engine's secrets".into(),
            Lever::Rollback => "roll back to the previous release".into(),
            Lever::PurgeCdn => "purge the CDN".into(),
        }
    }

    /// Check its arguments.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Lever::SwitchOff { compartment, .. } | Lever::BringBack { compartment } => {
                compartment_named(compartment).map(|_| ())
            }
            Lever::Shed { level } if *level > engine_core::compartments::MAX_SHED => Err(format!(
                "the shedding level is 0 to {}",
                engine_core::compartments::MAX_SHED
            )),
            Lever::Block { net } | Lever::Unblock { net } => Net::parse(net).map(|_| ()),
            _ => Ok(()),
        }
    }

    /// A lever from form fields or command arguments: `lever` plus its
    /// named values.
    pub fn from_fields(get: impl Fn(&str) -> Option<String>) -> Result<Lever, String> {
        let name = get("lever").ok_or("no lever named")?;
        let need = |k: &str| {
            get(k)
                .filter(|v| !v.trim().is_empty())
                .ok_or(format!("`{k}` is missing"))
        };
        let on = |k: &str| -> Result<bool, String> {
            match need(k)?.as_str() {
                "on" | "true" | "1" | "yes" => Ok(true),
                "off" | "false" | "0" | "no" => Ok(false),
                v => Err(format!("`{k}` is on or off, not {v}")),
            }
        };
        let num = |k: &str| -> Result<u64, String> {
            need(k)?
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("`{k}` must be a whole number"))
        };
        let pausable = |k: &str| -> Result<Pausable, String> {
            let v = need(k)?;
            Pausable::from_name(&v).ok_or(format!("`{v}`: jobs, publishing or editing"))
        };
        let l = match name.as_str() {
            "switch-off" => Lever::SwitchOff {
                compartment: need("compartment")?,
                reason: get("reason").unwrap_or_default(),
            },
            "bring-back" | "switch-on" => Lever::BringBack {
                compartment: need("compartment")?,
            },
            "mode" => {
                let m = need("mode")?;
                Lever::Mode {
                    mode: Mode::from_name(&m)
                        .ok_or(format!("`{m}`: normal, read-only or files-only"))?,
                }
            }
            "shed" => Lever::Shed {
                level: num("level")?.min(255) as u8,
            },
            "pause" => Lever::Pause {
                what: pausable("what")?,
            },
            "resume" => Lever::Resume {
                what: pausable("what")?,
            },
            "rate-limit" => Lever::RateLimit {
                per_second: num("per_second")?.min(u64::from(u32::MAX)) as u32,
            },
            "block" => Lever::Block { net: need("net")? },
            "unblock" => Lever::Unblock { net: need("net")? },
            "challenge" => Lever::Challenge { on: on("on")? },
            "hold" => Lever::Hold { on: on("on")? },
            "revoke-all" => Lever::RevokeAll,
            "rotate-secrets" => Lever::RotateSecrets,
            "rollback" => Lever::Rollback,
            "purge-cdn" => Lever::PurgeCdn,
            other => return Err(format!("no lever called `{other}`")),
        };
        l.validate()?;
        Ok(l)
    }
}

/// The compartment called `name`.
pub fn compartment_named(name: &str) -> Result<Compartment, String> {
    Compartment::from_name(name).ok_or_else(|| {
        format!(
            "no compartment called `{name}` (one of: {})",
            Compartment::ALL.map(|c| c.name()).join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(kv: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let v: Vec<(String, String)> = kv
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        move |k| v.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone())
    }

    #[test]
    fn levers_parse_and_reverse() {
        let l = Lever::from_fields(fields(&[("lever", "mode"), ("mode", "files-only")])).unwrap();
        assert_eq!(
            l,
            Lever::Mode {
                mode: Mode::FilesOnly
            }
        );
        assert!(!l.restores());
        assert_eq!(l.reverse(), Some(Lever::Mode { mode: Mode::Normal }));
        let b =
            Lever::from_fields(fields(&[("lever", "block"), ("net", "203.0.113.0/24")])).unwrap();
        assert_eq!(b.reverse().unwrap().action(), "unblock");
        assert!(Lever::from_fields(fields(&[("lever", "block"), ("net", "x")])).is_err());
        assert!(
            Lever::from_fields(fields(&[("lever", "switch-off"), ("compartment", "nope")]))
                .is_err()
        );
        assert!(Lever::from_fields(fields(&[("lever", "shed"), ("level", "9")])).is_err());
        let j = serde_json::to_string(&Lever::Pause {
            what: Pausable::Jobs,
        })
        .unwrap();
        assert_eq!(j, r#"{"lever":"pause","what":"jobs"}"#);
        assert!(Lever::RevokeAll.two_person() && !Lever::RevokeAll.restores());
        assert!(
            Lever::BringBack {
                compartment: "api".into()
            }
            .restores()
        );
    }
}
