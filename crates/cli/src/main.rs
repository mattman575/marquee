//! `marquee` CLI. `list`/`stats` read only the DB; `scan` touches the disk.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use marquee_core::config::{self, Config};
use marquee_core::db::{self, matching, queries, watch};
use marquee_core::player;
use marquee_core::rusqlite::Connection;
use marquee_core::scanner;
use marquee_meta::{Ctx, Event, Outcome, Summary};

mod plugins;
use plugins::Plugins;

const USAGE: &str = "\
marquee — local media library

USAGE:
    marquee [--config PATH] [--db PATH] <COMMAND>

COMMANDS:
    folders                    List library folders
    add <FOLDER> [--kind movies|tv|mixed]
                               Add a library folder (kind guessed from its name if omitted)
    remove <FOLDER>            Remove a library folder (its items are hidden; progress is kept)
    scan                       Scan library folders and update the database
    match [--retry-failed]     Fetch TMDB metadata + artwork for unmatched items and new episodes
    sync                       scan, then match
    watch                      sync, then keep watching the library folders and sync on changes
    fix <movie|show> <TITLE> [--search QUERY] [--year YEAR] [--tmdb ID]
                               Correct a wrong/missing match. Without --tmdb, lists TMDB
                               candidates (searching for TITLE or QUERY); with it, re-matches.
                               QUERY may also be tmdb:ID or a themoviedb.org URL
    play <PATH|TITLE> [--from-start]
                               Play with mpv, resuming where you left off; tracks progress
    refresh [TITLE] [--all]    Re-fetch matched shows: ongoing ones by default, all with --all,
                               or those whose title contains TITLE (movies never refresh)
    list [movies|shows|episodes|unknown|unmatched]
                               Print the library from the database (default: movies + shows)
    stats                      Library counts
    paths                      Show config / database / cache locations
    plugins [list]             List Lua plugins and their state
    plugins approve <NAME> [--yes]
                               Show what a plugin asks for; allow it and enable it
    plugins enable|disable <NAME>
                               Turn an approved plugin on or off
    help                       This message
";

struct Args {
    config: Option<PathBuf>,
    db: Option<PathBuf>,
    command: String,
    rest: Vec<String>,
}

fn parse_args() -> Result<Args> {
    let mut args = std::env::args().skip(1);
    let mut out = Args { config: None, db: None, command: String::new(), rest: Vec::new() };
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" | "-c" => out.config = Some(args.next().context("--config needs a path")?.into()),
            "--db" => out.db = Some(args.next().context("--db needs a path")?.into()),
            "-h" | "--help" => out.command = "help".into(),
            _ if a.starts_with('-') && out.command.is_empty() => bail!("unknown option {a}\n\n{USAGE}"),
            _ if out.command.is_empty() => out.command = a,
            _ => out.rest.push(a),
        }
    }
    if out.command.is_empty() {
        out.command = "help".into();
    }
    Ok(out)
}

fn load_config(args: &Args) -> Result<(Config, PathBuf)> {
    let path = match &args.config {
        Some(p) => p.clone(),
        None => config::default_config_path()?,
    };
    if config::ensure_exists(&path)? {
        eprintln!("created {}", path.display());
    }
    let mut cfg = Config::load(&path).with_context(|| format!("reading {}", path.display()))?;
    if let Some(db) = &args.db {
        cfg.db_path = Some(db.clone());
    }
    Ok((cfg, path))
}

fn print_event(e: &Event) {
    let (kind, title, y, outcome) = match e {
        Event::Planned { movies, shows } => {
            if movies + shows == 0 {
                println!("nothing to match");
            } else {
                println!("matching {movies} movie(s), {shows} show(s)…");
            }
            return;
        }
        Event::Movie { title, year, outcome } => ("movie", title, *year, outcome),
        Event::Show { title, year, outcome } => ("show ", title, *year, outcome),
    };
    let what = format!("{title}{}", year(y));
    match outcome {
        Outcome::Matched { id, title, year: matched_year } => {
            println!("  ✓ {kind} {what} → {title}{} [{id}]", year(*matched_year))
        }
        Outcome::Updated { episodes } => println!("  ↻ {kind} {what}: {episodes} episode(s) updated"),
        Outcome::NotFound => println!("  ✗ {kind} {what}: no confident match (see `list unmatched`)"),
        Outcome::Error(err) => println!("  ! {kind} {what}: {err} (will retry next run)"),
    }
}

fn print_summary(s: &Summary, t: Instant) {
    println!(
        "{} matched, {} updated, {} not found, {} errors in {:.1?}",
        s.matched,
        s.updated,
        s.not_found,
        s.errors,
        t.elapsed()
    );
}

fn run_match(conn: &mut Connection, cfg: &Config, retry_failed: bool, plugins: &Plugins) -> Result<()> {
    let ctx = Ctx::with_providers(cfg, plugins.providers())?;
    let t = Instant::now();
    let summary = marquee_meta::block_on(marquee_meta::match_pending(conn, &ctx, retry_failed, print_event))?;
    print_summary(&summary, t);
    Ok(())
}

fn run_scan(conn: &mut Connection, cfg: &Config, cfg_path: &std::path::Path, plugins: &Plugins) -> Result<()> {
    if cfg.libraries.is_empty() {
        bail!("no library folders yet — add one with `marquee add <FOLDER>` (config: {})", cfg_path.display());
    }
    let t = Instant::now();
    let report = scanner::scan_with(conn, cfg, &*plugins.hooks())?;
    for w in &report.warnings {
        eprintln!("warning: {w}");
    }
    for l in &report.libraries {
        if l.skipped.is_some() {
            println!("{}: skipped", l.root.display());
            continue;
        }
        println!(
            "{} [{}]: {} files — {} new, {} changed, {} unchanged, {} missing, {} restored, {} unrecognized",
            l.root.display(),
            l.kind.map_or("?", |k| k.as_str()),
            l.found,
            l.added,
            l.updated,
            l.unchanged,
            l.missing,
            l.restored,
            l.unknown
        );
    }
    println!("scan finished in {:.2?}", t.elapsed());
    Ok(())
}

/// Value of `--name VALUE` in `rest`.
fn flag<'a>(rest: &'a [String], name: &str) -> Option<&'a str> {
    rest.iter().position(|a| a == name).and_then(|i| rest.get(i + 1)).map(String::as_str)
}

/// Positional arguments: everything that isn't a flag or a flag's value.
fn positional<'a>(rest: &'a [String], valued: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in rest {
        if std::mem::take(&mut skip) {
            continue;
        }
        if valued.contains(&a.as_str()) {
            skip = true;
        } else if !a.starts_with("--") {
            out.push(a.as_str());
        }
    }
    out
}

fn run_fix(db_path: &std::path::Path, cfg: &Config, rest: &[String]) -> Result<()> {
    let pos = positional(rest, &["--search", "--year", "--tmdb"]);
    let shows = match pos.first().copied() {
        Some("movie") => false,
        Some("show") => true,
        _ => bail!("usage: marquee fix <movie|show> <TITLE> [--search QUERY] [--year YEAR] [--tmdb ID]"),
    };
    let title = pos.get(1..).map(|t| t.join(" ")).filter(|t| !t.is_empty()).context("fix needs a TITLE")?;
    let year_arg = flag(rest, "--year").map(|y| y.parse::<u16>().context("--year must be a number")).transpose()?;
    let tmdb = flag(rest, "--tmdb").map(|t| t.parse::<u32>().context("--tmdb must be a number")).transpose()?;

    let mut conn = db::open(db_path)?;
    let kind = if shows { "show" } else { "movie" };
    let items = matching::find_items(&conn, shows, &title)?;
    let item = match items.as_slice() {
        [] => bail!("no {kind} in the library matches '{title}'"),
        [one] => one.clone(),
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|i| {
                    format!(
                        "  {}{}  ({}{})",
                        i.title,
                        year(i.year),
                        i.match_state,
                        i.tmdb_id.map(|t| format!(", tmdb:{t}")).unwrap_or_default()
                    )
                })
                .collect();
            bail!("'{title}' matches {} {kind}s — be more specific:\n{}", many.len(), list.join("\n"));
        }
    };
    let ctx = Ctx::from_config(cfg)?;
    let current = item
        .tmdb_id
        .map(|t| format!(" [currently tmdb:{t}, {}]", item.match_state))
        .unwrap_or_else(|| format!(" [{}]", item.match_state));

    if let Some(tmdb_id) = tmdb {
        let fix = async {
            if shows {
                marquee_meta::fix_show(&mut conn, &ctx, item.id, tmdb_id).await
            } else {
                marquee_meta::fix_movie(&mut conn, &ctx, item.id, tmdb_id).await
            }
        };
        let kept = marquee_meta::block_on(fix)?;
        let now = if shows {
            queries::show_detail(&conn, kept)?.map(|d| (d.title, d.year))
        } else {
            queries::movie_detail(&conn, kept)?.map(|d| (d.title, d.year))
        };
        let (t, y) = now.context("re-matched row disappeared")?;
        let merged = if kept != item.id { " (merged with the existing entry)" } else { "" };
        println!("✓ {}{}{current} → {t}{} [tmdb:{tmdb_id}, manual]{merged}", item.title, year(item.year), year(y));
        return Ok(());
    }

    let query = flag(rest, "--search").map(str::to_owned).unwrap_or_else(|| item.title.clone());
    let year_q = year_arg.or(if flag(rest, "--search").is_some() { None } else { item.year });
    let hits = marquee_meta::block_on(marquee_meta::search(&ctx, shows, &query, year_q))?;
    println!("{}{}{current}", item.title, year(item.year));
    if hits.is_empty() {
        println!("no TMDB results for '{query}'{} — try --search with another title", year(year_q));
        return Ok(());
    }
    for h in hits.iter().take(10) {
        let orig = h.original_title.as_ref().map(|o| format!(" / {o}")).unwrap_or_default();
        println!("  tmdb:{:<8} {}{}{orig}", h.tmdb_id, h.title, year(h.year));
        if let Some(o) = &h.overview {
            let short: String = o.chars().take(110).collect();
            println!("                 {}{}", short, if o.chars().count() > 110 { "…" } else { "" });
        }
    }
    let quoted = if title.contains(' ') { format!("\"{title}\"") } else { title.clone() };
    println!("\napply with: marquee fix {kind} {quoted} --tmdb <ID>");
    Ok(())
}

fn run_watch(db_path: &std::path::Path, cfg: &Config, cfg_path: &std::path::Path, plugins: Plugins) -> Result<()> {
    let mut conn = db::open(db_path)?;
    run_scan(&mut conn, cfg, cfg_path, &plugins)?;
    let has_key = cfg.tmdb_api_key.is_some();
    if has_key {
        run_match(&mut conn, cfg, false, &plugins)?;
    }
    let roots: Vec<PathBuf> = cfg.libraries.iter().map(|l| l.path.clone()).collect();
    let (c, p) = (cfg.clone(), cfg_path.to_owned());
    let w = marquee_core::watcher::spawn(roots, cfg.follow_symlinks, marquee_core::watcher::DEBOUNCE, move |ch| {
        let what = if ch.overflow { "many changes".to_owned() } else { format!("{} change(s)", ch.events) };
        let first = ch.paths.first().map(|p| format!(", e.g. {}", p.display())).unwrap_or_default();
        println!("\n— {what}{first}");
        let result = run_scan(&mut conn, &c, &p, &plugins)
            .and_then(|()| if has_key { run_match(&mut conn, &c, false, &plugins) } else { Ok(()) });
        if let Err(e) = result {
            eprintln!("error: {e:#}");
        }
    })?;
    for warning in &w.warnings {
        eprintln!("warning: {warning}");
    }
    println!("watching {} folder(s) — Ctrl+C to stop", w.dirs);
    loop {
        std::thread::park();
    }
}

fn year(y: Option<u16>) -> String {
    y.map(|y| format!(" ({y})")).unwrap_or_default()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args = parse_args()?;
    if args.command == "help" && args.config.is_none() && !config::default_config_path().is_ok_and(|p| p.exists()) {
        print!("{USAGE}");
        return Ok(());
    }
    let (cfg, cfg_path) = load_config(&args)?;
    let db_path = cfg.db_path()?;
    let needs_plugins =
        matches!(args.command.as_str(), "scan" | "match" | "sync" | "watch" | "play" | "refresh" | "help")
            || !plugins::RESERVED.contains(&args.command.as_str());
    let plugins = if needs_plugins { Plugins::start(&cfg, &db_path) } else { Plugins::none() };

    match args.command.as_str() {
        "folders" => {
            if cfg.libraries.is_empty() {
                println!("no library folders — add one with `marquee add <FOLDER>`");
            }
            for l in &cfg.libraries {
                println!("{}  [{}]", l.path.display(), l.kind.as_str());
            }
        }
        "add" => {
            let folder = positional(&args.rest, &["--kind"]).first().copied().context("add needs a FOLDER")?;
            let folder = std::fs::canonicalize(folder).with_context(|| folder.to_string())?;
            let kind = match flag(&args.rest, "--kind") {
                None => config::LibraryKind::guess(&folder),
                Some("movies") => config::LibraryKind::Movies,
                Some("tv") => config::LibraryKind::Tv,
                Some("mixed") => config::LibraryKind::Mixed,
                Some(other) => bail!("unknown kind '{other}' (movies, tv or mixed)"),
            };
            for gone in config::add_library(&cfg_path, &folder, kind)? {
                println!("replaced {} (doesn't exist)", gone.display());
            }
            println!("added {} [{}] — run `marquee sync` to scan it", folder.display(), kind.as_str());
        }
        "remove" => {
            let folder = positional(&args.rest, &[]).first().copied().context("remove needs a FOLDER")?;
            let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| PathBuf::from(folder));
            if !config::remove_library(&cfg_path, &folder)? {
                bail!("{} is not a library folder (see `marquee folders`)", folder.display());
            }
            let conn = db::open(&db_path)?;
            let hidden = folder.to_str().map_or(Ok(0), |root| queries::hide_library_root(&conn, root))?;
            println!("removed {} ({hidden} file(s) hidden; re-adding the folder restores them)", folder.display());
        }
        "paths" => {
            println!("config: {}", cfg_path.display());
            println!("db:     {}", db_path.display());
            println!("cache:  {}", config::project_dirs()?.cache_dir().display());
        }
        "help" => {
            print!("{USAGE}");
            let extra = plugins.command_help();
            if !extra.is_empty() {
                println!("\nPLUGIN COMMANDS:");
                for line in extra {
                    println!("{line}");
                }
            }
        }
        "plugins" => plugins::command(&cfg, &cfg_path, &args.rest)?,
        "scan" => {
            let mut conn = db::open(&db_path)?;
            run_scan(&mut conn, &cfg, &cfg_path, &plugins)?;
        }
        "match" => {
            let retry = args.rest.iter().any(|a| a == "--retry-failed");
            let mut conn = db::open(&db_path)?;
            run_match(&mut conn, &cfg, retry, &plugins)?;
        }
        "sync" => {
            let mut conn = db::open(&db_path)?;
            run_scan(&mut conn, &cfg, &cfg_path, &plugins)?;
            run_match(&mut conn, &cfg, false, &plugins)?;
        }
        "watch" => return run_watch(&db_path, &cfg, &cfg_path, plugins),
        "fix" => run_fix(&db_path, &cfg, &args.rest)?,
        "play" => {
            let from_start = args.rest.iter().any(|a| a == "--from-start");
            let query =
                args.rest.iter().find(|a| !a.starts_with("--")).context("play needs a file path or movie title")?;
            let conn = db::open(&db_path)?;
            let item = watch::find_playable(&conn, query)?
                .with_context(|| format!("nothing in the library matches '{query}'"))?;
            let start = if from_start { None } else { item.state.as_ref().and_then(|s| s.resume_point()) };
            match start {
                Some(s) => println!("Playing {} (resuming at {})", item.title, player::format_time(s)),
                None => println!("Playing {}", item.title),
            }
            let req = player::PlayRequest { source: item.path, title: item.title, target: item.target, start };
            let stop = std::sync::atomic::AtomicBool::new(false);
            let mut mpv = player::Player::from_config(&cfg);
            mpv.hooks = plugins.hooks();
            mpv.play(&conn, &req, &stop, |e| {
                if let player::PlayerEvent::Finished { position, duration, watched } = e {
                    let total = duration.map(|d| format!(" / {}", player::format_time(d))).unwrap_or_default();
                    let state = if *watched { "watched" } else { "progress saved" };
                    println!("Stopped at {}{total} — {state}", player::format_time(*position));
                }
            })?;
        }
        "refresh" => {
            let all = args.rest.iter().any(|a| a == "--all");
            let filter = args.rest.iter().find(|a| !a.starts_with("--")).map(String::as_str);
            let mut conn = db::open(&db_path)?;
            let ctx = Ctx::with_providers(&cfg, plugins.providers())?;
            let t = Instant::now();
            let summary =
                marquee_meta::block_on(marquee_meta::refresh_shows(&mut conn, &ctx, filter, all, print_event))?;
            print_summary(&summary, t);
        }
        "list" => {
            let conn = db::open(&db_path)?;
            let what = args.rest.first().map(String::as_str).unwrap_or("all");
            match what {
                "movies" | "all" | "shows" | "episodes" | "unknown" | "unmatched" => {}
                other => bail!("unknown list target '{other}'\n\n{USAGE}"),
            }
            if matches!(what, "movies" | "all") {
                let movies = queries::list_movies(&conn)?;
                println!("Movies ({})", movies.len());
                for m in movies {
                    let files = if m.file_count > 1 { format!("  [{} versions]", m.file_count) } else { String::new() };
                    let tmdb = m.tmdb_id.map(|t| format!("  tmdb:{t}")).unwrap_or_default();
                    println!("  {}{}{}{}", m.title, year(m.year), files, tmdb);
                }
            }
            if matches!(what, "shows" | "all" | "episodes") {
                let shows = queries::list_shows(&conn)?;
                if what == "all" {
                    println!();
                }
                println!("Shows ({})", shows.len());
                for s in shows {
                    println!(
                        "  {}{}  — {} season{}, {} episode{}",
                        s.title,
                        year(s.year),
                        s.season_count,
                        if s.season_count == 1 { "" } else { "s" },
                        s.episode_count,
                        if s.episode_count == 1 { "" } else { "s" }
                    );
                    if what == "episodes" {
                        for e in queries::list_episodes(&conn, s.id)? {
                            let title = e.title.map(|t| format!("  {t}")).unwrap_or_default();
                            println!("      S{:02}E{:02}{}", e.season, e.episode, title);
                        }
                    }
                }
            }
            if what == "unmatched" {
                let rows = matching::list_unmatched(&conn)?;
                println!("Unmatched ({})", rows.len());
                for r in rows {
                    let err = r.error.map(|e| format!("  — {e}")).unwrap_or_default();
                    println!("  [{}] {}{}  ({}){}", r.kind, r.title, year(r.year), r.state, err);
                }
            }
            if what == "unknown" {
                let files = queries::list_unknown_files(&conn)?;
                println!("Unrecognized files ({})", files.len());
                for f in files {
                    println!("  {f}");
                }
            }
        }
        "stats" => {
            let conn = db::open(&db_path)?;
            let s = queries::stats(&conn)?;
            println!("movies:          {} ({} unmatched)", s.movies, s.unmatched_movies);
            println!("shows:           {} ({} unmatched)", s.shows, s.unmatched_shows);
            println!("seasons:         {}", s.seasons);
            println!("episodes:        {}", s.episodes);
            println!("files:           {}", s.files);
            println!("missing files:   {}", s.missing_files);
            println!("unrecognized:    {}", s.unknown_files);
        }
        other => match plugins.run_command(other, &args.rest) {
            None => bail!("unknown command '{other}'\n\n{USAGE}"),
            Some(result) => {
                let code = result?;
                plugins.finish();
                if code != 0 {
                    std::process::exit(code);
                }
                return Ok(());
            }
        },
    }
    plugins.finish();
    Ok(())
}
