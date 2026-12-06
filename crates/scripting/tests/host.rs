//! The plugin host end to end: real plugin folders, a real library database.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use marquee_core::config::Config;
use marquee_core::db;
use marquee_core::db::plugins;
use marquee_core::hooks::{Event, ItemKind as HookKind, ParseOverride};
use marquee_core::parse::Parsed;
use marquee_meta::provider::{ItemKind, Query};
use marquee_scripting::{HostOptions, Level, PluginHost, Status};

struct Env {
    root: PathBuf,
    logs: Arc<Mutex<Vec<String>>>,
    printed: Arc<Mutex<Vec<String>>>,
}

impl Env {
    fn new(name: &str) -> Env {
        let root = std::env::temp_dir().join(format!("marquee-host-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        std::fs::create_dir_all(root.join("media")).unwrap();
        Env { root, logs: Arc::default(), printed: Arc::default() }
    }

    fn plugin(&self, name: &str, permissions: &str, init: &str) -> PathBuf {
        let dir = self.root.join("plugins").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            format!("name = \"{name}\"\nversion = \"1.0.0\"\napi_version = 1\n\n[permissions]\n{permissions}\n"),
        )
        .unwrap();
        std::fs::write(dir.join("init.lua"), init).unwrap();
        dir
    }

    fn touch(&self, rel: &str) {
        let p = self.root.join("media").join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"").unwrap();
    }

    fn db(&self) -> PathBuf {
        self.root.join("library.db")
    }

    /// `entries` is extra TOML for `[plugins.*]` tables.
    fn config(&self, entries: &str) -> Config {
        Config::parse(&format!(
            "db_path = \"{db}\"\n\n[[library]]\npath = \"{media}\"\nkind = \"mixed\"\n\n[plugins]\ndir = \"{dir}\"\n\n{entries}",
            db = self.db().display(),
            media = self.root.join("media").display(),
            dir = self.root.join("plugins").display(),
        ))
        .unwrap()
    }

    fn start(&self, entries: &str) -> PluginHost {
        let cfg = self.config(entries);
        let mut opts = HostOptions::new(cfg, self.db());
        let logs = Arc::clone(&self.logs);
        opts.log = Arc::new(move |l| {
            if l.level >= Level::Info {
                logs.lock().unwrap().push(l.to_string());
            }
        });
        let printed = Arc::clone(&self.printed);
        opts.print = Arc::new(move |s| printed.lock().unwrap().push(s.to_owned()));
        opts.log_file = false;
        opts.allow_local_http = true;
        opts.reserved_commands = vec!["scan".into()];
        let host = PluginHost::start(opts);
        assert!(host.wait_loaded(Duration::from_secs(10)));
        host
    }

    fn logs(&self) -> String {
        self.logs.lock().unwrap().join("\n")
    }
}

fn status(host: &PluginHost, name: &str) -> Status {
    host.reports().into_iter().find(|r| r.name == name).unwrap().status
}

#[test]
fn events_parsers_commands_and_library_writes() {
    let env = Env::new("events");
    env.touch("Heat (1995).mkv");
    env.touch("Daily/2024.01.05.mkv");
    env.plugin(
        "tester",
        "library_write = [\"tags\", \"watched\"]\ncommands = true",
        r#"
        local util = require "util"
        marquee.on("item_added", function(e)
            local kinds = marquee.storage.get("kinds") or {}
            for _, it in ipairs(e.items) do
                kinds[#kinds + 1] = it.kind
                if it.kind == "movie" then
                    marquee.library.add_tag("movie", it.id, util.tag)
                    marquee.library.set_watched("movie", it.id, true)
                end
            end
            marquee.storage.set("kinds", kinds)
        end)
        marquee.on("scan_complete", function(e)
            marquee.log.info("scan done, added " .. e.libraries[1].added)
        end)
        marquee.parser {
            name = "daily",
            pattern = [[^Daily/\d{4}\.\d\d\.\d\d\.mkv$]],
            parse = function(rel, kind)
                local y, m, d = rel:match("(%d+)%.(%d+)%.(%d+)")
                return { type = "episode", show = "The Daily", show_dir = "Daily",
                         season = tonumber(y), episode = tonumber(m) * 100 + tonumber(d) }
            end,
        }
        marquee.command {
            name = "hello", help = "Say hi",
            run = function(args)
                marquee.print("hi " .. (args[1] or "?") .. " api " .. marquee.api_version)
                return 3
            end,
        }
        marquee.command { name = "scan", run = function() end }
        "#,
    );
    std::fs::write(env.root.join("plugins/tester/util.lua"), "return { tag = 'fresh' }").unwrap();
    let host = env.start(
        "[plugins.tester]\nenabled = true\napproved = { library_write = [\"tags\", \"watched\"], commands = true }\n",
    );
    assert_eq!(status(&host, "tester"), Status::Ready, "{}", env.logs());

    let hooks = host.hooks();
    assert_eq!(hooks.parser_fingerprint(), "tester@1.0.0:daily");
    let mut conn = db::open(&env.db()).unwrap();
    marquee_core::scanner::scan_with(&mut conn, &env.config(""), &*hooks).unwrap();
    assert_eq!(
        conn.query_row("SELECT season_number FROM seasons", [], |r| r.get::<_, i64>(0)).unwrap(),
        2024,
        "the plugin parser read the daily show"
    );

    // Commands: plugin ones run; one that clashes with marquee's own is dropped.
    let names: Vec<String> = host.commands().into_iter().map(|c| c.name).collect();
    assert_eq!(names, ["hello"]);
    assert_eq!(host.run_command("hello", vec!["you".into()]), Some(Ok(3)));
    assert_eq!(*env.printed.lock().unwrap(), ["hi you api 1"]);
    assert_eq!(host.run_command("nope", vec![]), None);

    host.shutdown(Duration::from_secs(10));
    let movie: i64 = conn.query_row("SELECT id FROM movies", [], |r| r.get(0)).unwrap();
    assert_eq!(plugins::tags(&conn, "movie", movie).unwrap(), ["fresh"]);
    let watched: bool =
        conn.query_row("SELECT watched FROM watch_state WHERE movie_id = ?1", [movie], |r| r.get(0)).unwrap();
    assert!(watched);
    let kinds = plugins::storage_get(&conn, "tester", "kinds").unwrap().unwrap();
    assert_eq!(kinds, r#"["movie","show","episode"]"#);
    assert!(env.logs().contains("scan done, added 2"), "{}", env.logs());
    assert!(env.logs().contains("command 'scan' already exists"), "{}", env.logs());
}

#[test]
fn permissions_are_enforced() {
    let env = Env::new("perms");
    env.plugin("asks", "network = [\"api.example.org\"]", "marquee.log.info('loaded')");
    env.plugin("off", "", "marquee.log.info('should not load')");
    env.plugin(
        "sneaky",
        "",
        r#"
        local ok, e = pcall(marquee.http.get, "https://api.example.org/")
        marquee.log.info("http: " .. tostring(e))
        ok, e = pcall(marquee.command, { name = "x", run = function() end })
        marquee.log.info("command: " .. tostring(e))
        ok, e = pcall(marquee.fs.read, "/etc/hostname")
        marquee.log.info("fs: " .. tostring(e))
        ok, e = pcall(marquee.library.add_tag, "movie", 1, "x")
        marquee.log.info("tag: " .. tostring(e))
        marquee.on("watched", function()
            local ok, e = pcall(marquee.on, "watched", function() end)
            marquee.log.info("late: " .. tostring(e))
        end)
        "#,
    );
    let host = env.start("[plugins.asks]\nenabled = true\n[plugins.sneaky]\nenabled = true\n");
    assert!(matches!(status(&host, "asks"), Status::NeedsApproval(_)));
    assert_eq!(status(&host, "off"), Status::Disabled);
    assert_eq!(status(&host, "sneaky"), Status::Ready);
    host.hooks().emit(Event::Watched { kind: HookKind::Movie, id: 1, watched: true });
    host.shutdown(Duration::from_secs(10));
    let logs = env.logs();
    assert!(!logs.contains("should not load") && !logs.contains("] loaded"), "{logs}");
    assert!(logs.contains("http: ") && logs.contains("network permission not granted"), "{logs}");
    assert!(logs.contains("command: ") && logs.contains("permission 'commands' not granted"), "{logs}");
    assert!(logs.contains("outside the folders this plugin may read"), "{logs}");
    assert!(logs.contains("permission 'tags' not granted"), "{logs}");
    assert!(logs.contains("can only be called while the plugin loads"), "{logs}");
}

#[test]
fn failing_plugins_are_turned_off() {
    let env = Env::new("errors");
    env.plugin("flaky", "", r#"marquee.on("watched", function(e) error("boom " .. e.id) end)"#);
    env.plugin(
        "spinner",
        "",
        r#"
        marquee.on("watched", function() while true do end end)
        marquee.parser { name = "slow", pattern = ".", parse = function() while true do end end }
        "#,
    );
    env.plugin("broken", "", "this is not lua");
    let host = env.start(
        "[plugins.flaky]\nenabled = true\n[plugins.spinner]\nenabled = true\n[plugins.broken]\nenabled = true\n",
    );
    assert!(matches!(status(&host, "broken"), Status::Failed(_)));
    let hooks = host.hooks();
    // The spinning parser times out once and is turned off; the scanner gets no answer.
    assert_eq!(hooks.parse_override(Path::new("a.mkv"), marquee_core::config::LibraryKind::Movies), None);
    for id in 1..=5 {
        hooks.emit(Event::Watched { kind: HookKind::Movie, id, watched: true });
    }
    host.shutdown(Duration::from_secs(20));
    let logs = env.logs();
    assert!(logs.contains("boom 3") && !logs.contains("boom 4"), "three strikes: {logs}");
    assert!(logs.contains("time limit exceeded"), "{logs}");
    assert!(matches!(status(&host, "flaky"), Status::Failed(_)));
    assert!(matches!(status(&host, "spinner"), Status::Failed(_)));
}

/// A one-shot HTTP server answering every request with `body`.
fn serve(body: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let mut s = &stream;
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

#[test]
fn lua_providers_answer_searches_and_details() {
    let port = serve(r#"{"hits":[{"id":21,"name":"Attack on Titan","year":2013}]}"#);
    let env = Env::new("provider");
    env.plugin(
        "anime",
        "network = [\"127.0.0.1\"]",
        &format!(
            r#"
        local base = "http://127.0.0.1:{port}"
        marquee.provider {{
            name = "anime", kinds = {{ "show" }}, priority = 5,
            applies = function(q) return q.title ~= "skip me" end,
            search = function(q)
                local r, err = marquee.http.get(base .. "/search", {{ timeout = 5 }})
                if not r then error(err) end
                local out = {{}}
                for _, h in ipairs(marquee.json.decode(r.body).hits) do
                    out[#out + 1] = {{ id = h.id, title = h.name, year = h.year, score = 0.95 }}
                end
                return out
            end,
            details = function(id, kind)
                return {{ title = "Attack on Titan " .. id, year = 2013, tmdb_id = 1429,
                         seasons = {{ {{ number = 1, episodes = {{ {{ number = 1, title = "To You" }} }} }} }} }}
            end,
        }}
        "#
        ),
    );
    let host = env.start("[plugins.anime]\nenabled = true\napproved = { network = [\"127.0.0.1\"] }\n");
    let providers = host.providers();
    assert_eq!(providers.len(), 1, "{}", env.logs());
    let p = &providers[0];
    assert_eq!(
        (p.name(), p.priority(), p.handles(ItemKind::Show), p.handles(ItemKind::Movie)),
        ("anime", 5, true, false)
    );
    let q = |title: &str| Query { kind: ItemKind::Show, title: title.into(), year: None, path: None, imdb_id: None };
    let hits = p.search(&q("aot")).unwrap();
    assert_eq!((hits[0].id.as_str(), hits[0].title.as_str(), hits[0].year), ("21", "Attack on Titan", Some(2013)));
    assert!(p.search(&q("skip me")).unwrap().is_empty());
    let d = p.details(ItemKind::Show, "21").unwrap();
    assert_eq!((d.title.as_deref(), d.tmdb_id), (Some("Attack on Titan 21"), Some(1429)));
    assert_eq!(d.seasons[0].episodes[0].title.as_deref(), Some("To You"));
    host.shutdown(Duration::from_secs(5));
}

#[test]
fn parse_override_types() {
    // `ignore` from a plugin keeps the file out of the library.
    let env = Env::new("ignore");
    env.plugin(
        "hider",
        "",
        r#"marquee.parser { name = "samples", pattern = "(?i)sample", parse = function() return { type = "ignore" } end }"#,
    );
    let host = env.start("[plugins.hider]\nenabled = true\n");
    let hooks = host.hooks();
    let kind = marquee_core::config::LibraryKind::Movies;
    assert_eq!(hooks.parse_override(Path::new("Heat/Sample.mkv"), kind), Some(ParseOverride::Ignore));
    assert_eq!(hooks.parse_override(Path::new("Heat (1995).mkv"), kind), None);
    assert!(!matches!(hooks.parse_override(Path::new("x.mkv"), kind), Some(ParseOverride::Parsed(Parsed::Unknown))));
    host.shutdown(Duration::from_secs(5));
}

#[test]
fn shipped_examples_load() {
    let env = Env::new("examples");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins");
    let mut entries = String::new();
    for dir in std::fs::read_dir(&src).unwrap().flatten() {
        let name = dir.file_name().into_string().unwrap();
        let to = env.root.join("plugins").join(&name);
        std::fs::create_dir_all(&to).unwrap();
        for f in std::fs::read_dir(dir.path()).unwrap().flatten() {
            std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
        let m = std::fs::read_to_string(to.join("plugin.toml")).unwrap();
        let perms = marquee_scripting::manifest::Manifest::parse(&m, &name).unwrap().permissions;
        entries += &format!("[plugins.{name}]\nenabled = true\napproved = {}\n", perms.to_inline_toml());
    }
    let host = env.start(&entries);
    let reports = host.reports();
    assert!(reports.len() >= 2);
    for r in &reports {
        assert_eq!(r.status, Status::Ready, "{}: {}", r.name, env.logs());
    }
    assert!(host.providers().iter().any(|p| p.name() == "anilist"));
    host.shutdown(Duration::from_secs(5));
}

#[test]
fn views_filters_and_themes() {
    let env = Env::new("ui");
    env.touch("Heat (1995).mkv");
    env.touch("Alien (1979).mkv");
    env.touch("Some Show/S01E01.mkv");
    env.plugin(
        "lists",
        "",
        r##"
        marquee.view { name = "Everything", icon = "★", items = function()
            local out = {}
            for _, s in ipairs(marquee.library.shows()) do out[#out + 1] = s end
            for _, m in ipairs(marquee.library.movies()) do out[#out + 1] = m.id end
            return out
        end }
        marquee.view { name = "Broken", items = function() return { { kind = "episode", id = 1 } } end }
        marquee.filter { name = "Nineties", test = function(m) return m.year and m.year >= 1990 and m.year < 2000 end }
        marquee.filter { name = "Has tags", kind = "show", test = function(s) return #s.tags > 0 end }
        marquee.theme { name = "Amber", accent = "#e5a00d", background = "#111", rounding = 8 }
        "##,
    );
    env.plugin("zz-copycat", "", r##"marquee.theme { name = "Amber", accent = "#00f" }"##);
    env.plugin("badtheme", "", r##"marquee.theme { name = "Oops", accent = "orange" }"##);
    let host = env.start(
        "[plugins.lists]\nenabled = true\n[plugins.zz-copycat]\nenabled = true\n[plugins.badtheme]\nenabled = true\n",
    );
    let mut conn = db::open(&env.db()).unwrap();
    marquee_core::scanner::scan(&mut conn, &env.config("")).unwrap();
    let (heat, alien): (i64, i64) = (
        conn.query_row("SELECT id FROM movies WHERE title = 'Heat'", [], |r| r.get(0)).unwrap(),
        conn.query_row("SELECT id FROM movies WHERE title = 'Alien'", [], |r| r.get(0)).unwrap(),
    );
    let show: i64 = conn.query_row("SELECT id FROM shows", [], |r| r.get(0)).unwrap();

    assert!(matches!(status(&host, "badtheme"), Status::Failed(e) if e.contains("not a colour")));
    let views = host.views();
    assert_eq!(views.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["lists/Everything", "lists/Broken"]);
    assert_eq!(views[0].icon.as_deref(), Some("★"));
    let items = host.view_items("lists/Everything").unwrap();
    use marquee_scripting::{ItemRef, UiKind};
    assert_eq!(
        items,
        [
            ItemRef { kind: UiKind::Show, id: show },
            ItemRef { kind: UiKind::Movie, id: alien },
            ItemRef { kind: UiKind::Movie, id: heat }
        ]
    );
    assert!(host.view_items("lists/Broken").unwrap_err().contains("episode"));
    assert!(host.view_items("nope").is_err());

    let filters = host.filters();
    assert_eq!(filters.len(), 2);
    assert_eq!((filters[1].id.as_str(), filters[1].kind), ("lists/show/Has tags", UiKind::Show));
    assert_eq!(host.filter_matches("lists/movie/Nineties").unwrap(), [heat]);
    assert!(host.filter_matches("lists/show/Has tags").unwrap().is_empty());
    plugins::add_tag(&conn, "show", show, "cozy").unwrap();
    assert_eq!(host.filter_matches("lists/show/Has tags").unwrap(), [show]);

    let themes = host.themes();
    assert_eq!(themes.len(), 1, "the second Amber (plugins load in folder order) is dropped");
    assert_eq!(
        (themes[0].plugin.as_str(), themes[0].accent, themes[0].background),
        ("lists", Some([0xe5, 0xa0, 0x0d]), Some([0x11; 3]))
    );
    host.shutdown(Duration::from_secs(5));
}
