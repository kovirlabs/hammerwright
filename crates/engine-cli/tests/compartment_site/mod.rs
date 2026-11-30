//! The site the compartment tests run: the shop example plus a search
//! page, a form, short job timeouts and the site crate's own route and
//! job (`tests/compartments.rs`, `tests/compartments_start.rs`).

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use engine_cli::App;

/// The shop example plus a search page, a form, a page rendered per
/// request, short job timeouts and the site crate's own route and job.
pub fn site() -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/shop");
    let dir =
        std::env::temp_dir().join(format!("hammerwright-compartments-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&from, &dir);
    let _ = std::fs::remove_dir_all(dir.join("public"));
    let mut toml = std::fs::read_to_string(dir.join("site.toml")).unwrap();
    // `[jobs]` is the last table: these keys go into it.
    assert!(toml.trim_end().ends_with("poll_seconds = 1"), "{toml}");
    toml.push_str(
        "timeout_seconds = 0.5\nretry_base_seconds = 30\n\n\
         [[routes]]\npath = \"/find/\"\ntemplate = \"find.html\"\nmode = \"request\"\ntitle = \"Find\"\n\n\
         [[routes]]\npath = \"/contact/\"\ntemplate = \"contact.html\"\nmode = \"request\"\ntitle = \"Contact\"\n\n\
         [search]\nlanguage = \"english\"\n",
    );
    std::fs::write(dir.join("site.toml"), toml).unwrap();
    std::fs::write(
        dir.join("templates/find.html"),
        "{% extends \"layout.html\" %}{% block main %}<h1>Find</h1>\
         {% set r = search(request.args.q or \"pan\") %}<p>{{ r.total }} found</p>{% endblock %}",
    )
    .unwrap();
    std::fs::write(
        dir.join("templates/contact.html"),
        "{% extends \"layout.html\" %}{% block main %}<h1>Contact</h1>\
         {{ component(\"form\", name=\"contact\") }}{% endblock %}",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("forms")).unwrap();
    std::fs::write(
        dir.join("forms/contact.toml"),
        "title = \"Contact\"\nsubmit = \"Send\"\nsuccess = \"Thanks.\"\n\n\
         [spam]\nmin_seconds = 0\nmax_per_hour = 100000\n\n\
         [[fields]]\nname = \"message\"\nlabel = \"Message\"\ntype = \"textarea\"\nrequired = true\n",
    )
    .unwrap();
    dir
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        if p.is_dir() {
            copy(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

pub fn app() -> App {
    App::new()
        .route(
            "/hello/",
            axum::routing::get(|| async { "hello from the site crate" }),
        )
        .job("test.ping", |_cx| async { Ok(()) })
}
