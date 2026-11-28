//! Custom App's binary: the whole `engine` command line plus what
//! `src/lib.rs` registers.

fn main() -> std::process::ExitCode {
    custom_app::app().run()
}
