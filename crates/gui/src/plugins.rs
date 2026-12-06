//! Lua plugins in the app (a stub without the `scripting` feature). The host
//! loads plugins on its own thread; nothing here blocks the UI.

use std::path::Path;
use std::sync::Arc;
#[cfg(feature = "scripting")]
use std::time::Duration;

use marquee_core::config::Config;
use marquee_core::hooks::SharedHooks;
use marquee_meta::provider::MetadataProvider;

/// A plugin as Settings > Plugins shows it.
#[derive(Clone, Debug)]
pub struct PluginRow {
    pub name: String,
    pub version: String,
    pub description: String,
    /// "enabled", "disabled", "needs approval: …", …
    pub status: String,
    pub ok: bool,
    /// "provider anilist · 2 events · parser daily"
    pub registered: String,
}

/// A plugin view: an extra grid tab.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginView {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
}

/// A plugin filter for the movie or show grid.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginFilter {
    pub id: String,
    pub name: String,
    pub shows: bool,
}

/// A plugin theme (colours as RGB).
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: String,
    pub plugin: String,
    pub dark: bool,
    pub accent: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
    pub panel: Option<[u8; 3]>,
    pub text: Option<[u8; 3]>,
    pub rounding: Option<u8>,
}

/// One entry of a view: a movie or a show id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewItem {
    pub show: bool,
    pub id: i64,
}

/// Everything plugins add to the app's look and grid.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginUi {
    pub views: Vec<PluginView>,
    pub filters: Vec<PluginFilter>,
    pub themes: Vec<Theme>,
}

/// Handle to the running plugins (cheap to clone).
#[derive(Clone, Default)]
pub struct Plugins {
    #[cfg(feature = "scripting")]
    host: Option<marquee_scripting::PluginHost>,
}

impl Plugins {
    /// Start enabled plugins in the background. `report` gets every plugin
    /// warning/error; `changed` runs when a plugin edits the library.
    #[cfg_attr(not(feature = "scripting"), allow(unused_variables))]
    pub fn start(
        cfg: &Config,
        db_path: &Path,
        report: impl Fn(String) + Send + Sync + 'static,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Plugins {
        #[cfg(feature = "scripting")]
        {
            if !cfg.plugins.entries.values().any(|e| e.enabled) {
                return Plugins::default();
            }
            let mut opts = marquee_scripting::HostOptions::new(cfg.clone(), db_path.to_owned());
            opts.log = Arc::new(move |l| {
                if l.level >= marquee_scripting::Level::Warn {
                    eprintln!("{l}");
                    report(l.to_string());
                }
            });
            opts.print = Arc::new(|s| eprintln!("{s}"));
            opts.library_changed = Arc::new(changed);
            Plugins { host: Some(marquee_scripting::PluginHost::start(opts)) }
        }
        #[cfg(not(feature = "scripting"))]
        Plugins {}
    }

    /// Hooks for the scanner and players (events queue until plugins load).
    pub fn hooks(&self) -> SharedHooks {
        #[cfg(feature = "scripting")]
        if let Some(h) = &self.host {
            return h.hooks();
        }
        SharedHooks::default()
    }

    /// Metadata providers (waits for plugins to finish loading).
    pub fn providers(&self) -> Vec<Arc<dyn MetadataProvider>> {
        #[cfg(feature = "scripting")]
        if let Some(h) = &self.host {
            h.wait_loaded(Duration::from_secs(30));
            return h.providers();
        }
        Vec::new()
    }

    /// Every plugin in the plugin folder (waits for loading).
    #[cfg_attr(not(feature = "scripting"), allow(unused_variables))]
    pub fn rows(&self, cfg: &Config) -> Vec<PluginRow> {
        #[cfg(feature = "scripting")]
        {
            use marquee_scripting::Status;
            let reports = match &self.host {
                Some(h) => {
                    h.wait_loaded(Duration::from_secs(30));
                    h.reports()
                }
                // Nothing enabled: still list what's installed.
                None => marquee_scripting::manifest::discover(cfg)
                    .into_iter()
                    .map(|f| marquee_scripting::PluginReport {
                        name: f.name,
                        dir: f.dir,
                        manifest: f.manifest,
                        status: f.status,
                        providers: Vec::new(),
                        parsers: Vec::new(),
                        commands: Vec::new(),
                        events: Vec::new(),
                        views: Vec::new(),
                        filters: Vec::new(),
                        themes: Vec::new(),
                    })
                    .collect(),
            };
            reports
                .into_iter()
                .map(|r| {
                    let mut parts: Vec<String> = Vec::new();
                    let mut add = |what: &str, names: &[String]| {
                        if !names.is_empty() {
                            parts.push(format!("{what} {}", names.join(", ")));
                        }
                    };
                    add("provider", &r.providers);
                    add("parser", &r.parsers);
                    add("command", &r.commands);
                    add("events:", &r.events);
                    add("view", &r.views);
                    add("filter", &r.filters);
                    add("theme", &r.themes);
                    PluginRow {
                        version: r.manifest.as_ref().map(|m| m.version.clone()).unwrap_or_default(),
                        description: r.manifest.as_ref().and_then(|m| m.description.clone()).unwrap_or_default(),
                        ok: matches!(r.status, Status::Ready | Status::Disabled),
                        status: r.status.describe(),
                        registered: parts.join(" · "),
                        name: r.name,
                    }
                })
                .collect()
        }
        #[cfg(not(feature = "scripting"))]
        Vec::new()
    }

    /// Views, filters and themes (waits for loading).
    pub fn ui(&self) -> PluginUi {
        #[cfg(feature = "scripting")]
        if let Some(h) = &self.host {
            use marquee_scripting::UiKind;
            h.wait_loaded(Duration::from_secs(30));
            return PluginUi {
                views: h.views().into_iter().map(|v| PluginView { id: v.id, name: v.name, icon: v.icon }).collect(),
                filters: h
                    .filters()
                    .into_iter()
                    .map(|f| PluginFilter { id: f.id, name: f.name, shows: f.kind == UiKind::Show })
                    .collect(),
                themes: h
                    .themes()
                    .into_iter()
                    .map(|t| Theme {
                        name: t.name,
                        plugin: t.plugin,
                        dark: t.dark,
                        accent: t.accent,
                        background: t.background,
                        panel: t.panel,
                        text: t.text,
                        rounding: t.rounding,
                    })
                    .collect(),
            };
        }
        PluginUi::default()
    }

    /// The items of view `id`, in the plugin's order.
    #[cfg_attr(not(feature = "scripting"), allow(unused_variables))]
    pub fn view_items(&self, id: &str) -> Result<Vec<ViewItem>, String> {
        #[cfg(feature = "scripting")]
        if let Some(h) = &self.host {
            return h.view_items(id).map(|items| {
                items
                    .into_iter()
                    .map(|i| ViewItem { show: i.kind == marquee_scripting::UiKind::Show, id: i.id })
                    .collect()
            });
        }
        Err("plugins are not running".into())
    }

    /// Ids that pass filter `id`.
    #[cfg_attr(not(feature = "scripting"), allow(unused_variables))]
    pub fn filter_matches(&self, id: &str) -> Result<Vec<i64>, String> {
        #[cfg(feature = "scripting")]
        if let Some(h) = &self.host {
            return h.filter_matches(id);
        }
        Err("plugins are not running".into())
    }

    /// Built with plugin support.
    pub fn supported() -> bool {
        cfg!(feature = "scripting")
    }
}
