//! Hammerwright's edge: its own process in front of the engine nodes.
//!
//! A request meets the pipeline's stages in order, cheapest first
//! (connection and head limits, method and path sanity, IP allow and deny,
//! rate limits per network and per key), then the reverse proxy, which
//! takes the healthy engine nodes in turn. Every rule declares what it does
//! when it cannot decide (`fail = "open"` or `"closed"`). Rate limits are
//! counted in memory, so they hold while the engine or PostgreSQL is down,
//! and can be shared with the cell's other doors ([`cluster`]).
//!
//! Plain HTTP for now: Caddy still does TLS in front of the edge.

pub mod cluster;
pub mod config;
pub mod counter;
pub mod net;
pub mod pipeline;
pub mod server;
pub mod upstream;

pub use config::Config;
pub use server::{Edge, serve, serve_status};
