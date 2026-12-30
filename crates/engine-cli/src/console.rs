//! `engine console`: a query and content shell on the site's PostgreSQL.
//!
//! * **SQL**, ended by `;` at the end of a line, runs on one connection
//!   held for the session (so `SET`, temporary tables and transactions
//!   last between inputs) and is printed as a table with its time.
//! * **Content**: `\content list|show|create|set|publish|unpublish|delete|
//!   revisions|terms|seed ...` takes the arguments of `engine content` and
//!   runs through the same store as the admin (validation, optimistic
//!   locking, revisions; the change log feeds publish and live regions as
//!   for any save). The queries each one ran are listed with their time,
//!   from the same log as `engine dev`'s.
//! * **Named queries** of an app crate: `\query <name> [args...]`, `\queries`.
//! * `--read-only`: each SQL input is one statement, run in a `READ ONLY`
//!   transaction that is rolled back; content changes are refused; named
//!   queries run read-only too.
//!
//! Interactive on a terminal (a prompt, history in
//! `.engine/console_history`, 0600, git-ignored; inputs starting with a
//! space or mentioning a password, secret or token are not kept); otherwise each `-c` input or the lines of
//! standard input run in order and the first error stops it with status 1.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use engine_core::dev::{QueryRecord, RequestLog};
use engine_db::sql::Outcome;

/// The history file, `.engine/console_history`: the folder is created
/// owner-only (0700) with a `.gitignore` of `*` so it is never committed,
/// and the file is created 0600 (it can hold SQL with data in it).
fn history_path(site: &Path) -> Option<PathBuf> {
    let dir = site.join(".engine");
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(&dir).ok()?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(&ignore, "*\n");
    }
    Some(dir.join("console_history"))
}

/// Whether an input goes into the history: not when it starts with a
/// space (as with `HISTCONTROL=ignorespace`) or mentions a password,
/// secret or token.
fn keep_in_history(input: &str) -> bool {
    if input.starts_with(' ') {
        return false;
    }
    let l = input.to_ascii_lowercase();
    !["password", "passwd", "secret", "token"]
        .iter()
        .any(|w| l.contains(w))
}

/// Options of `engine console`.
pub struct ConsoleOptions {
    /// Inputs to run instead of reading them (`-c`, repeatable).
    pub commands: Vec<String>,
    pub read_only: bool,
    /// Act as this account (`--as`, `roles`).
    pub as_user: Option<String>,
}

const HELP: &str = "\
SQL                 any statement; it runs when a line ends with `;`
\\content ARGS       the `engine content` commands, through the admin's store:
                    list TYPE [--all] [--limit N] [--order X], show TYPE [KEY],
                    create TYPE --set FIELD=VALUE... [--slug S] [--publish],
                    set TYPE [KEY] --set FIELD=VALUE... [--publish|--unpublish],
                    publish TYPE KEY, unpublish TYPE KEY, delete TYPE KEY,
                    revisions TYPE [KEY], terms VOCABULARY, seed
\\types              the site's content types
\\tables             the database's tables
\\query NAME [ARG..] run a named query of the app crate (App::query)
\\queries            list the named queries
\\timing [on|off]    show the time of each input (on)
\\history            the inputs of earlier sessions
\\q                  quit
";

pub fn run(site: &Path, o: ConsoleOptions) -> Result<ExitCode> {
    // The query log of `engine dev`, for the content commands' timing
    // (only this process; nothing is served).
    engine_core::dev::enable_for_console();
    let conn = crate::db::connect(site)?;
    let held = conn
        .rt
        .block_on(conn.db.acquire())
        .context("connecting to the site's database")?;
    #[cfg(all(feature = "roles", feature = "content"))]
    let acting = match &o.as_user {
        Some(email) => Some(crate::contrib::ActingAs::load(
            &crate::user::auth_for(site, &conn.pools)?,
            &conn.rt,
            email,
        )?),
        None => None,
    };
    #[cfg(not(all(feature = "roles", feature = "content")))]
    if o.as_user.is_some() {
        anyhow::bail!("--as needs the `roles` and `content` features, which this build lacks");
    }
    let mut sh = Shell {
        site: site.to_path_buf(),
        conn,
        held: Some(held),
        #[cfg(all(feature = "roles", feature = "content"))]
        acting,
        read_only: o.read_only,
        timing: true,
        #[cfg(feature = "content")]
        content: None,
        history: None,
    };
    if !o.commands.is_empty() {
        for c in &o.commands {
            if let Err(e) = sh.input(c) {
                eprintln!("error: {e:#}");
                return Ok(ExitCode::FAILURE);
            }
            if sh.quit() {
                break;
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    if interactive {
        sh.history = history_path(site);
        println!(
            "engine console on {} ({}). \\? for help, \\q to quit.",
            site.display(),
            if o.read_only {
                "read-only"
            } else {
                "read-write"
            }
        );
    }
    let mut buf = String::new();
    let mut lines = stdin.lock().lines();
    loop {
        if interactive {
            print!(
                "{}",
                if buf.is_empty() {
                    "engine> "
                } else {
                    "   ...> "
                }
            );
            let _ = std::io::stdout().flush();
        }
        let Some(line) = lines.next() else { break };
        let line = line?;
        let complete = if buf.is_empty() && line.trim_start().starts_with('\\') {
            buf = line;
            true
        } else {
            if !buf.is_empty() {
                buf.push('\n');
            }
            buf.push_str(&line);
            buf.trim_end().ends_with(';')
        };
        if !complete {
            continue;
        }
        let input = std::mem::take(&mut buf);
        if input.trim().is_empty() {
            continue;
        }
        sh.remember(&input);
        if let Err(e) = sh.input(&input) {
            eprintln!("error: {e:#}");
            if !interactive {
                return Ok(ExitCode::FAILURE);
            }
        }
        if sh.quit() {
            return Ok(ExitCode::SUCCESS);
        }
    }
    if !buf.trim().is_empty()
        && let Err(e) = sh.input(&buf)
    {
        eprintln!("error: {e:#}");
        return Ok(ExitCode::FAILURE);
    }
    if interactive {
        println!();
    }
    Ok(ExitCode::SUCCESS)
}

struct Shell {
    site: PathBuf,
    conn: crate::db::Conn,
    /// The session's connection (`Some` until the shell is dropped).
    held: Option<engine_db::sql::Conn>,
    /// `--as`: the account content commands are checked against.
    #[cfg(all(feature = "roles", feature = "content"))]
    acting: Option<crate::contrib::ActingAs>,
    read_only: bool,
    timing: bool,
    #[cfg(feature = "content")]
    content: Option<engine_content::ContentApp>,
    history: Option<PathBuf>,
}

impl Drop for Shell {
    fn drop(&mut self) {
        // A pool connection is given back on the runtime.
        let _rt = self.conn.rt.enter();
        self.held.take();
    }
}

/// Set by `\q`.
static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Shell {
    fn quit(&self) -> bool {
        QUIT.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn remember(&self, input: &str) {
        let Some(p) = &self.history else { return };
        if !keep_in_history(input) {
            return;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        if let Ok(mut f) = opts.open(p) {
            let _ = writeln!(f, "{}", input.replace('\n', " "));
        }
    }

    /// Run one input: a `\` command or SQL.
    fn input(&mut self, input: &str) -> Result<()> {
        let t = input.trim();
        match t.strip_prefix('\\') {
            Some(cmd) => self.command(cmd),
            None => self.sql(t),
        }
    }

    /// `--as` refuses what it cannot check.
    fn as_account(&self) -> bool {
        #[cfg(all(feature = "roles", feature = "content"))]
        {
            self.acting.is_some()
        }
        #[cfg(not(all(feature = "roles", feature = "content")))]
        {
            false
        }
    }

    fn sql(&mut self, sql: &str) -> Result<()> {
        if self.as_account() {
            bail!("SQL is refused with --as: it would bypass the account's rights (use \\content)");
        }
        let started = Instant::now();
        let outcomes = self.conn.rt.block_on(engine_db::sql::console(
            self.held.as_mut().expect("held until dropped"),
            sql,
            self.read_only,
        ))?;
        let elapsed = started.elapsed();
        let n = outcomes.len();
        for (i, o) in outcomes.iter().enumerate() {
            print!("{}", table(o));
            let what = if o.columns.is_empty() {
                format!(
                    "{} row{} affected",
                    o.rows_affected,
                    plural(o.rows_affected)
                )
            } else {
                let r = o.rows.len() as u64;
                format!("{r} row{}", plural(r))
            };
            if self.timing && i + 1 == n {
                println!("({what}, {})", ms(elapsed));
            } else {
                println!("({what})");
            }
        }
        Ok(())
    }

    fn command(&mut self, line: &str) -> Result<()> {
        let words = split(line)?;
        let Some((cmd, args)) = words.split_first() else {
            bail!("an empty command; \\? lists them");
        };
        match cmd.as_str() {
            "?" | "h" | "help" => print!("{HELP}"),
            "q" | "quit" | "exit" => QUIT.store(true, std::sync::atomic::Ordering::Relaxed),
            "timing" => {
                self.timing = match args.first().map(String::as_str) {
                    None => !self.timing,
                    Some("on") => true,
                    Some("off") => false,
                    Some(x) => bail!("\\timing on or off, not `{x}`"),
                };
                println!("Timing is {}.", if self.timing { "on" } else { "off" });
            }
            "history" => {
                let p = self.site.join(".engine/console_history");
                print!("{}", std::fs::read_to_string(p).unwrap_or_default());
            }
            "tables" => self.sql(
                "SELECT table_name AS table, table_type AS kind FROM information_schema.tables \
                 WHERE table_schema = current_schema() ORDER BY table_name",
            )?,
            "queries" => {
                let names = crate::app::query_names();
                if names.is_empty() {
                    println!("No named queries (an app crate registers them with App::query).");
                }
                for (name, sql) in names {
                    println!(
                        "{name}: {}",
                        sql.split_whitespace().collect::<Vec<_>>().join(" ")
                    );
                }
            }
            "query" => {
                if self.as_account() {
                    bail!(
                        "named queries are refused with --as: they are not checked against an account's rights"
                    );
                }
                let Some((name, rest)) = args.split_first() else {
                    bail!("\\query NAME [ARG...]");
                };
                let args = rest.iter().map(|a| arg(a)).collect();
                let log = RequestLog::new();
                let started = Instant::now();
                let rows = engine_core::dev::on_thread(log.clone(), || {
                    self.conn.rt.block_on(crate::app::run_named(
                        &self.conn.db,
                        name,
                        args,
                        self.read_only,
                    ))
                })?;
                print!("{}", json_table(&rows));
                let n = rows.len() as u64;
                self.footer(&format!("{n} row{}", plural(n)), started.elapsed(), &log);
            }
            "types" | "content" => self.content(cmd, args)?,
            other => bail!("no command \\{other}; \\? lists them"),
        }
        Ok(())
    }

    /// `(what, time)` and, with timing on, the queries that ran.
    fn footer(&self, what: &str, elapsed: Duration, log: &RequestLog) {
        if !self.timing {
            println!("({what})");
            return;
        }
        let q = log.queries();
        let total: Duration = q.iter().map(|q| q.duration).sum();
        println!(
            "({what}, {}; {} quer{} in {})",
            ms(elapsed),
            q.len(),
            if q.len() == 1 { "y" } else { "ies" },
            ms(total)
        );
        for r in &q {
            println!("  {:>9}  {}", ms(r.duration), one_line(r));
        }
    }

    #[cfg(feature = "content")]
    fn content(&mut self, cmd: &str, args: &[String]) -> Result<()> {
        if self.content.is_none() {
            let migrations = crate::db::migrations_for(&self.site)?;
            let app = self.conn.rt.block_on(engine_content::ContentApp::open(
                &self.site,
                self.conn.db.clone(),
                self.conn.rt.handle().clone(),
                &migrations,
            ))?;
            self.content = Some(app);
        }
        let app = self.content.as_ref().expect("just opened");
        if cmd == "types" {
            return crate::cms::print_types(app.store.registry());
        }
        #[allow(unused_mut)]
        let mut parsed = crate::cms::parse_content_args(args)?;
        if self.read_only && parsed.writes() {
            bail!("the console is read-only (--read-only): content changes are refused");
        }
        #[allow(unused_mut)]
        let mut reach = crate::contrib::Reach::default();
        #[cfg(feature = "roles")]
        if let Some(acting) = &self.acting {
            reach = acting.check(app, &parsed)?;
            if let (crate::cms::ContentCmd::List { .. }, Some(granted)) = (&parsed, &reach.granted)
            {
                return crate::contrib::list_granted(app, &parsed, granted.clone());
            }
            parsed.act_as(&acting.email);
        }
        let log = RequestLog::new();
        let started = Instant::now();
        engine_core::dev::on_thread(log.clone(), || {
            let kind = engine_content::store::ActorKind::Console;
            crate::cms::content_with(app, parsed, kind, reach)
        })?;
        self.footer("done", started.elapsed(), &log);
        Ok(())
    }

    #[cfg(not(feature = "content"))]
    fn content(&mut self, _cmd: &str, _args: &[String]) -> Result<()> {
        bail!("content commands need the `content` feature, which is not in this build")
    }
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

fn one_line(q: &QueryRecord) -> String {
    let s = q.shape();
    let s = if s.chars().count() > 110 {
        format!("{}...", s.chars().take(110).collect::<String>())
    } else {
        s
    };
    match &q.error {
        Some(e) => format!("{s}  (failed: {e})"),
        None => s,
    }
}

/// A console argument as a bound value: integers, numbers, `true`/`false`,
/// `null`, else text.
fn arg(a: &str) -> engine_db::Arg {
    use engine_db::Arg;
    if let Ok(i) = a.parse::<i64>() {
        return Arg::I64(Some(i));
    }
    if let Ok(f) = a.parse::<f64>()
        && f.is_finite()
    {
        return Arg::F64(Some(f));
    }
    match a {
        "true" => Arg::Bool(Some(true)),
        "false" => Arg::Bool(Some(false)),
        "null" => Arg::Text(None),
        _ => Arg::Text(Some(a.to_string())),
    }
}

/// Split a command line into words: whitespace separates, `'...'` and
/// `"..."` quote (a backslash escapes in double quotes).
fn split(line: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                has = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => bail!("an unclosed ' in: {line}"),
                    }
                }
            }
            '"' => {
                has = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c) => cur.push(c),
                            None => bail!("a \\ at the end of: {line}"),
                        },
                        Some(c) => cur.push(c),
                        None => bail!("an unclosed \" in: {line}"),
                    }
                }
            }
            c if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

/// A value for a table cell: one line.
fn cell(v: &str) -> String {
    v.replace('\n', "\\n").replace('\t', "\\t")
}

/// psql's aligned format: a header, a rule, the rows.
fn render(columns: &[String], rows: &[Vec<String>]) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let mut w: Vec<usize> = columns.iter().map(|c| c.chars().count()).collect();
    for r in rows {
        for (i, v) in r.iter().enumerate() {
            if let Some(x) = w.get_mut(i) {
                *x = (*x).max(v.chars().count());
            }
        }
    }
    let line = |cells: &[String]| {
        let parts: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!(" {c:<width$} ", width = w[i]))
            .collect();
        format!("{}\n", parts.join("|").trim_end())
    };
    let mut out = line(columns);
    let rule: Vec<String> = w.iter().map(|n| "-".repeat(n + 2)).collect();
    out.push_str(&rule.join("+"));
    out.push('\n');
    for r in rows {
        out.push_str(&line(r));
    }
    out
}

fn table(o: &Outcome) -> String {
    let rows: Vec<Vec<String>> = o
        .rows
        .iter()
        .map(|r| r.iter().map(|v| cell(v.as_deref().unwrap_or(""))).collect())
        .collect();
    render(&o.columns, &rows)
}

/// Rows of a named query (JSON objects) as a table; columns in the order
/// of the first row.
fn json_table(rows: &[serde_json::Value]) -> String {
    let mut columns: Vec<String> = Vec::new();
    for r in rows {
        if let Some(m) = r.as_object() {
            for k in m.keys() {
                if !columns.contains(k) {
                    columns.push(k.clone());
                }
            }
        }
    }
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            columns
                .iter()
                .map(|c| match r.get(c) {
                    None | Some(serde_json::Value::Null) => String::new(),
                    Some(serde_json::Value::String(s)) => cell(s),
                    Some(v) => cell(&v.to_string()),
                })
                .collect()
        })
        .collect();
    if columns.is_empty() && !rows.is_empty() {
        return "(rows without columns)\n".into();
    }
    render(&columns, &cells)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_skips_secrets_and_is_private() {
        assert!(keep_in_history("SELECT 1"));
        assert!(!keep_in_history(" SELECT 1"));
        assert!(!keep_in_history("ALTER ROLE x PASSWORD 'y'"));
        assert!(!keep_in_history("UPDATE t SET api_token = 'z'"));
        let dir = std::env::temp_dir().join(format!("engine-console-{}", std::process::id()));
        let p = history_path(&dir).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(".engine/.gitignore")).unwrap(),
            "*\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(dir.join(".engine"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o777, 0o700);
        }
        let _ = p;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn words_and_quotes() {
        assert_eq!(
            split("content set article hello --set 'title=Hi there' --set \"body=a \\\"b\\\"\" ''")
                .unwrap(),
            [
                "content",
                "set",
                "article",
                "hello",
                "--set",
                "title=Hi there",
                "--set",
                "body=a \"b\"",
                ""
            ]
        );
        assert!(split("x 'open").is_err());
    }

    #[test]
    fn tables_are_aligned() {
        let o = Outcome {
            columns: vec!["id".into(), "title".into()],
            rows: vec![
                vec![Some("1".into()), Some("Hello\nworld".into())],
                vec![Some("22".into()), None],
            ],
            rows_affected: 2,
        };
        assert_eq!(
            table(&o),
            " id | title\n----+--------------\n 1  | Hello\\nworld\n 22 |\n"
        );
        let j = json_table(&[
            serde_json::json!({"n": 3, "s": "x"}),
            serde_json::json!({"n": null}),
        ]);
        assert_eq!(j, " n | s\n---+---\n 3 | x\n   |\n");
    }

    #[test]
    fn arguments_take_their_types() {
        use engine_db::Arg;
        assert_eq!(arg("5"), Arg::I64(Some(5)));
        assert_eq!(arg("1.5"), Arg::F64(Some(1.5)));
        assert_eq!(arg("true"), Arg::Bool(Some(true)));
        assert_eq!(arg("null"), Arg::Text(None));
        assert_eq!(arg("ann@x.test"), Arg::Text(Some("ann@x.test".into())));
        assert_eq!(arg("nan"), Arg::Text(Some("nan".into())));
    }
}
