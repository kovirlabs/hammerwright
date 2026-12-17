//! `hammerwright-edge`: the edge in front of the engine nodes.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use engine_edge::cluster::{SharedStore, read_key};
use engine_edge::{Config, Edge, serve, serve_status};

/// Hammerwright's edge: ordered checks, cheapest first, in front of a
/// round-robin proxy to the engine nodes. Plain HTTP; Caddy does TLS in
/// front of it for now.
#[derive(Parser)]
#[command(name = "hammerwright-edge", version)]
struct Args {
    /// The config file.
    #[arg(long, default_value = "edge.toml")]
    config: PathBuf,
    /// Check the config and exit (0: valid).
    #[arg(long)]
    check_config: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let text = std::fs::read_to_string(&args.config)
        .with_context(|| format!("reading {}", args.config.display()))?;
    let cfg =
        Config::parse(&text).map_err(|e| anyhow::anyhow!("{}: {e}", args.config.display()))?;
    // The key file's mode and length are part of the config check.
    let key = match &cfg.cluster {
        Some(c) => Some(read_key(&c.key_file).map_err(anyhow::Error::msg)?),
        None => None,
    };
    if args.check_config {
        println!(
            "{}: ok ({} rules, {} upstream nodes)",
            args.config.display(),
            cfg.rules.len(),
            cfg.upstream.nodes.len()
        );
        return Ok(());
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(cfg, key))
}

async fn run(cfg: Config, key: Option<Vec<u8>>) -> Result<()> {
    let (edge, sharing) = match (&cfg.cluster, key) {
        (Some(c), Some(key)) => {
            let shared = Arc::new(SharedStore::new(&cfg, key).map_err(anyhow::Error::msg)?);
            let sock = tokio::net::UdpSocket::bind(c.bind)
                .await
                .with_context(|| format!("binding [cluster] {}", c.bind))?;
            eprintln!(
                "edge: sharing counts from {} with {} peers",
                c.bind,
                c.peers.len()
            );
            let task = tokio::spawn({
                let shared = shared.clone();
                async move { shared.run(sock).await }
            });
            let edge = Edge::clustered(&cfg, shared).map_err(anyhow::Error::msg)?;
            (Arc::new(edge), Some(task))
        }
        _ => (Arc::new(Edge::new(&cfg).map_err(anyhow::Error::msg)?), None),
    };
    let status = match cfg.listen.status {
        Some(addr) => {
            let l = tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("binding [listen] status {addr}"))?;
            eprintln!("edge: status on http://{}/_edge/status", l.local_addr()?);
            Some(tokio::spawn(serve_status(
                l,
                edge.clone(),
                std::future::pending(),
            )))
        }
        None => None,
    };
    let listener = tokio::net::TcpListener::bind(cfg.listen.addr)
        .await
        .with_context(|| format!("binding {}", cfg.listen.addr))?;
    eprintln!(
        "edge: listening on {} (stages: {}; nodes: {})",
        listener.local_addr()?,
        edge.pipeline.names().join(", "),
        cfg.upstream
            .nodes
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let served = serve(listener, edge, stop()).await;
    for t in [
        sharing.map(|t| t.abort_handle()),
        status.map(|t| t.abort_handle()),
    ]
    .into_iter()
    .flatten()
    {
        t.abort();
    }
    served?;
    eprintln!("edge: stopped");
    Ok(())
}

async fn stop() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
