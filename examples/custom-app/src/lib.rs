//! Custom App: a Hammerwright site as its own Rust crate.
//!
//! The library registers everything in [`app`]; the binary
//! (`src/main.rs`) is the whole `engine` command line (`new`, `dev`, `build`,
//! `serve`, `migrate`, `doctor`...) plus what this site registers:
//!
//! * a handler: `POST /signups/` takes `{"email": "..."}`, stores it and
//!   queues the welcome job; `GET /signups/{id}/` shows it, rendered with
//!   the site's templates;
//! * named queries: `recent_signups`, which the home page lists (tagged
//!   `c:signups`, so a signup re-publishes the page), `signup_count` and
//!   `signup` (used by the handler too);
//! * a job, `signup.welcome`, on the engine's PostgreSQL queue;
//! * a hook after each publish batch, logging the pages it wrote;
//! * a seed function for `db seed` (one signup to work with) and a
//!   factory for tests (`tests/test_client.rs`);
//! * a command, `signups`, printing the latest signups;
//! * the site's own tables, as migrations embedded in the binary, and a
//!   data migration in Rust that fills a new column in batches (with a
//!   down step, so `migrate rollback` can undo it);
//! * the model lifecycle: `signup` is a model (its rules, the audit log,
//!   webhooks), notes get a validator and a before hook, and each
//!   published note queues a job in the publish's own transaction.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use engine_cli::app::{Context, HandlerResult, JobContext, TaskContext};
use engine_cli::lifecycle::model::{Model, SaveError};
use engine_cli::lifecycle::{Action, Actor, Rules};
use engine_cli::{App, anyhow, clap, engine_db, minijinja, serde_json};

/// Everything this site adds to the engine (`src/main.rs` runs it; the
/// tests drive it with the test client).
pub fn app() -> App {
    App::new()
        .migration("0001_signups", include_str!("migrations/0001_signups.sql"))
        .migration(
            "0002_note_events",
            include_str!("migrations/0002_note_events.sql"),
        )
        // Fill the new column of existing signups, 500 rows per
        // transaction (progress kept: an interrupted run resumes).
        .data_migration_with_down(
            "0003_signup_source",
            |cx| async move {
                cx.batches("app_signups", "id", 500, |b| async move {
                    engine_db::query(
                        "UPDATE app_signups SET source = 'web'
                         WHERE id > $1 AND id <= $2 AND source IS NULL",
                    )
                    .bind(b.from)
                    .bind(b.to)
                    .execute(&mut *b.tx().await)
                    .await?;
                    Ok(())
                })
                .await?;
                Ok(())
            },
            |cx| async move {
                engine_db::query("UPDATE app_signups SET source = NULL")
                    .execute(&mut *cx.tx().await)
                    .await?;
                Ok(())
            },
        )
        // Signups are saved through the lifecycle: these rules, the audit
        // log and `model.signup.*` webhooks, wherever they come from.
        .model(
            Model::new("signup", "app_signups").field(
                "email",
                Rules::new()
                    .required()
                    .max_length(254)
                    .pattern("[^@\\s]+@[^@\\s]+\\.[^@\\s]+")
                    .pattern_message("is not an email address")
                    .unique(),
            ),
        )
        // Notes: a rule only code can say, a tidy-up before every save,
        // and a job for every publish (queued with the change itself).
        .validate("note", |r, errors| {
            if r.text("title").is_some_and(|t| t.contains("TODO")) {
                errors.push("title", "still says TODO");
            }
        })
        .before("note", Action::SAVES, |mut ch| async move {
            if let Some(t) = ch.text("title") {
                let tidy = t.split_whitespace().collect::<Vec<_>>().join(" ");
                ch.set("title", tidy);
            }
            Ok(ch)
        })
        .after_job("note", &[Action::Create, Action::Publish], "note.published")
        .job("note.published", note_published)
        .route("/signups/", post(add_signup))
        .route("/signups/{id}/", get(show_signup))
        .query(
            "recent_signups",
            "SELECT id, email, welcomed_at IS NOT NULL AS welcomed
             FROM app_signups ORDER BY id DESC LIMIT $1",
            &["c:signups"],
        )
        .query(
            "signup",
            "SELECT id, email, welcomed_at IS NOT NULL AS welcomed FROM app_signups WHERE id = $1",
            &["c:signups"],
        )
        .query(
            "signup_count",
            "SELECT count(*) AS n FROM app_signups",
            &["c:signups"],
        )
        .job("signup.welcome", welcome)
        // Development data for `db seed`; safe to run again.
        .seed("signups", |cx| async move {
            engine_db::query(
                "INSERT INTO app_signups (email) VALUES ($1) ON CONFLICT (email) DO NOTHING",
            )
            .bind("seed@example.org")
            .execute(cx.db())
            .await?;
            Ok(())
        })
        // How tests make a valid signup (the test client's factories).
        .factory("signup", |cx| async move {
            let email = cx.string("email", |n| format!("signup{n}@example.org"));
            // Through the model, so a factory's rows pass its rules too.
            let row = cx
                .models()
                .create(
                    "signup",
                    serde_json::json!({ "email": email }),
                    &Actor::system("factory"),
                )
                .await?;
            Ok(serde_json::Value::Object(row))
        })
        .on_publish(|cx: Context, report| async move {
            for path in &report.rendered {
                engine_db::query("INSERT INTO app_publish_log (path, reason) VALUES ($1, $2)")
                    .bind(path.as_str())
                    .bind(report.reason.as_str())
                    .execute(cx.db())
                    .await?;
            }
            Ok(())
        })
        .command(
            clap::Command::new("signups")
                .about("List the latest signups")
                .arg(
                    clap::Arg::new("limit")
                        .long("limit")
                        .default_value("10")
                        .value_parser(clap::value_parser!(i64)),
                ),
            list_signups,
        )
}

#[derive(serde::Deserialize)]
struct NewSignup {
    email: String,
}

/// `POST /signups/` with `{"email": "..."}`: `201` and the new id, `409`
/// if the address signed up before.
async fn add_signup(
    State(cx): State<Context>,
    headers: HeaderMap,
    Json(body): Json<NewSignup>,
) -> HandlerResult<impl IntoResponse> {
    // A browser's cross-site post is refused (a JSON API without cookies
    // would not need it; it costs nothing).
    if !engine_cli::engine_core::web::same_origin(&headers) {
        return Ok((StatusCode::FORBIDDEN, Json(serde_json::json!({}))));
    }
    // Through the model: its rules decide, and the audit log records it.
    let saved = cx
        .models()
        .create(
            "signup",
            serde_json::json!({ "email": body.email.trim().to_lowercase(), "source": "web" }),
            &Actor::app("signups"),
        )
        .await;
    let row = match saved {
        Ok(row) => row,
        Err(SaveError::Invalid(e)) if e.get("email") == Some("is already used") => {
            return Ok((
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": "already signed up" })),
            ));
        }
        Err(SaveError::Invalid(e)) => {
            let fields: serde_json::Map<String, serde_json::Value> =
                e.0.into_iter()
                    .map(|(f, m)| (f, serde_json::Value::String(m)))
                    .collect();
            return Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": "not saved", "fields": fields })),
            ));
        }
        Err(e) => return Err(anyhow::Error::from(e).into()),
    };
    let id = row["id"].as_i64().unwrap_or_default();
    cx.enqueue("signup.welcome", serde_json::json!({ "id": id }))
        .await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": id }))))
}

/// `GET /signups/{id}/`: the signup, in the site's layout.
async fn show_signup(
    State(cx): State<Context>,
    Path(id): Path<i64>,
) -> HandlerResult<axum::response::Response> {
    let rows = cx.query("signup", vec![id.into()]).await?;
    let Some(signup) = rows.into_iter().next() else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let page = cx
        .render(
            "signup.html",
            minijinja::context! { signup => minijinja::Value::from_serialize(&signup) },
        )
        .await?;
    Ok(page.into_response())
}

/// The `signup.welcome` job: mark the signup welcomed (a real site would
/// send the welcome email here, through `cx.mailer`).
async fn welcome(cx: JobContext) -> anyhow::Result<()> {
    let id = cx.job.payload["id"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("payload without an id"))?;
    engine_db::query("UPDATE app_signups SET welcomed_at = now() WHERE id = $1")
        .bind(id)
        .execute(&cx.db)
        .await?;
    Ok(())
}

/// The `note.published` job: queued by `after_job` in the transaction of
/// each note created or published, with the event as its payload.
async fn note_published(cx: JobContext) -> anyhow::Result<()> {
    let p = &cx.job.payload;
    engine_db::query("INSERT INTO app_note_events (event, note_id, title) VALUES ($1, $2, $3)")
        .bind(p["event"].as_str().unwrap_or(""))
        .bind(p["object"]["id"].as_str().unwrap_or(""))
        .bind(p["data"]["title"].as_str())
        .execute(&cx.db)
        .await?;
    Ok(())
}

/// `custom-app signups [--limit N]`.
fn list_signups(cx: &TaskContext) -> anyhow::Result<()> {
    let limit = *cx.args.get_one::<i64>("limit").expect("has a default");
    let c = cx.connect()?;
    let (total, emails) = c.rt.block_on(async {
        let total: i64 = engine_db::query("SELECT count(*) FROM app_signups")
            .scalar(&c.db)
            .await?;
        let emails: Vec<String> =
            engine_db::query("SELECT email FROM app_signups ORDER BY id DESC LIMIT $1")
                .bind(limit)
                .scalars(&c.db)
                .await?;
        anyhow::Ok((total, emails))
    })?;
    println!("{total} signup(s)");
    for e in emails {
        println!("  {e}");
    }
    Ok(())
}
