//! `hammerwright-edge`: the edge in front of the engine nodes.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use engine_edge::{Config, Edge, serve};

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
        .block_on(run(cfg))
}

async fn run(cfg: Config) -> Result<()> {
    let edge = Arc::new(Edge::new(&cfg).map_err(anyhow::Error::msg)?);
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
    serve(listener, edge, stop()).await?;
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
