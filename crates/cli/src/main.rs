//! `marquee` CLI. `list`/`stats` read only the DB; `scan` touches the disk.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use marquee_core::config::{self, Config};
use marquee_core::db::{self, queries};
use marquee_core::scanner;

const USAGE: &str = "\
marquee — local media library

USAGE:
    marquee [--config PATH] [--db PATH] <COMMAND>

COMMANDS:
    scan                       Scan library folders and update the database
    list [movies|shows|episodes|unknown]
                               Print the library from the database (default: movies + shows)
    stats                      Library counts
    paths                      Show config / database / cache locations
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
    if !path.exists() {
        if args.config.is_none() {
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, config::EXAMPLE)?;
            bail!("no config found; wrote an example to {}\nedit the library paths, then run again", path.display());
        }
        bail!("config file {} does not exist", path.display());
    }
    let mut cfg = Config::load(&path).with_context(|| format!("reading {}", path.display()))?;
    if let Some(db) = &args.db {
        cfg.db_path = Some(db.clone());
    }
    Ok((cfg, path))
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
    if args.command == "help" {
        print!("{USAGE}");
        return Ok(());
    }
    let (cfg, cfg_path) = load_config(&args)?;
    let db_path = cfg.db_path()?;

    match args.command.as_str() {
        "paths" => {
            println!("config: {}", cfg_path.display());
            println!("db:     {}", db_path.display());
            println!("cache:  {}", config::project_dirs()?.cache_dir().display());
        }
        "scan" => {
            if cfg.libraries.is_empty() {
                bail!("no [[library]] entries in {}", cfg_path.display());
            }
            let mut conn = db::open(&db_path)?;
            let t = Instant::now();
            let report = scanner::scan(&mut conn, &cfg)?;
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
        }
        "list" => {
            let conn = db::open(&db_path)?;
            let what = args.rest.first().map(String::as_str).unwrap_or("all");
            match what {
                "movies" | "all" | "shows" | "episodes" | "unknown" => {}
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
        other => bail!("unknown command '{other}'\n\n{USAGE}"),
    }
    Ok(())
}
