//! The site's registrations are accepted (a refused one is an error before
//! anything runs). With a database feature in Cargo.toml, `engine generate`
//! writes tests that drive the server with the test client
//! (`engine_cli::testing`).

#[test]
fn registrations_are_accepted() {
    __crate_ident__::app().install().unwrap();
}
