//! `engine`: the Hammerwright command line.
//!
//! The stock binary is the empty app: a site crate builds its own binary
//! the same way, with its handlers, queries, jobs, hooks and commands
//! registered on [`engine_cli::App`] (docs: "App crates").

#[cfg(target_env = "musl")]
mod allocator;

fn main() -> std::process::ExitCode {
    #[cfg(target_env = "musl")]
    allocator::register();
    engine_cli::App::new().run()
}
