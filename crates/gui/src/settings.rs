//! Settings window: every option in config.toml, grouped into sections, plus
//! the maintenance actions (sync, retry failed matches, refresh shows) and
//! where marquee keeps its files. Edits are a draft until Save; saving writes
//! only the changed lines of the config file and applies them right away.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, RichText, ScrollArea, vec2};
use marquee_core::config::{self, Config, Library, PlayerMode};

use crate::backend::SettingsInfo;
use crate::plugins::{PluginRow, Plugins, Theme};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Library,
    Metadata,
    Playback,
    Advanced,
    Plugins,
    About,
}

impl Section {
    pub const ALL: [Section; 6] =
        [Section::Library, Section::Metadata, Section::Playback, Section::Advanced, Section::Plugins, Section::About];

    fn label(self) -> &'static str {
        match self {
            Section::Library => "Library",
            Section::Metadata => "Metadata",
            Section::Playback => "Playback",
            Section::Advanced => "Advanced",
            Section::Plugins => "Plugins",
            Section::About => "About",
        }
    }
}

pub enum SettingsAction {
    Save(Box<Config>),
    TestKey(String),
    ChooseFolder,
    ManageFolders,
    Sync,
    RetryFailed,
    RefreshShows,
    Close,
}

/// TMDB languages offered in the picker (any code TMDB accepts can be typed).
const LANGUAGES: &[(&str, &str)] = &[
    ("en-US", "English (US)"),
    ("en-GB", "English (UK)"),
    ("de-DE", "Deutsch"),
    ("es-ES", "Español (España)"),
    ("es-MX", "Español (México)"),
    ("fr-FR", "Français"),
    ("it-IT", "Italiano"),
    ("nl-NL", "Nederlands"),
    ("pl-PL", "Polski"),
    ("pt-BR", "Português (Brasil)"),
    ("pt-PT", "Português (Portugal)"),
    ("sv-SE", "Svenska"),
    ("da-DK", "Dansk"),
    ("fi-FI", "Suomi"),
    ("nb-NO", "Norsk"),
    ("tr-TR", "Türkçe"),
    ("ru-RU", "Русский"),
    ("ja-JP", "日本語"),
    ("ko-KR", "한국어"),
    ("zh-CN", "中文 (简体)"),
];

pub struct SettingsDialog {
    pub section: Section,
    info: SettingsInfo,
    draft: Config,
    key_text: String,
    omdb_text: String,
    show_key: bool,
    args_text: String,
    db_text: String,
    saving: bool,
    saved: bool,
    error: Option<String>,
    testing: bool,
    key_test: Option<Result<String, String>>,
}

fn expand_tilde(text: &str) -> PathBuf {
    match (text.strip_prefix('~'), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(format!("{}{rest}", home.to_string_lossy())),
        _ => PathBuf::from(text),
    }
}

/// Open a file or folder in the desktop's default app.
pub fn open_path(path: &Path) {
    if let Ok(mut child) = std::process::Command::new("xdg-open")
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || child.wait());
    }
}

fn warn(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).color(Color32::from_rgb(230, 170, 90)));
}

fn note(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).weak().small());
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(text).strong());
    ui.add_space(2.0);
}

impl SettingsDialog {
    pub fn new(info: SettingsInfo, section: Section) -> Self {
        let mut d = SettingsDialog {
            section,
            draft: info.file.clone(),
            info,
            key_text: String::new(),
            omdb_text: String::new(),
            show_key: false,
            args_text: String::new(),
            db_text: String::new(),
            saving: false,
            saved: false,
            error: None,
            testing: false,
            key_test: None,
        };
        d.reset_draft();
        d
    }

    fn reset_draft(&mut self) {
        let f = &self.info.file;
        self.draft = f.clone();
        self.key_text = f.tmdb_api_key.clone().unwrap_or_default();
        self.omdb_text = f.omdb_api_key.clone().unwrap_or_default();
        self.args_text = config::join_args(&f.mpv_args);
        self.db_text = f.db_path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    }

    /// The draft with the text fields applied.
    fn built(&self) -> Config {
        let mut c = self.draft.clone();
        c.tmdb_api_key = Some(self.key_text.trim().to_owned()).filter(|k| !k.is_empty());
        c.omdb_api_key = Some(self.omdb_text.trim().to_owned()).filter(|k| !k.is_empty());
        c.mpv_args = config::split_args(&self.args_text);
        c.db_path = Some(self.db_text.trim()).filter(|t| !t.is_empty()).map(expand_tilde);
        c.language = c.language.trim().to_owned();
        c.mpv_path = c.mpv_path.trim().to_owned();
        c.libraries = self.info.file.libraries.clone();
        c
    }

    fn dirty(&self) -> bool {
        self.built() != self.info.file
    }

    /// New settings from the backend (after a save, or folders changed).
    pub fn refresh(&mut self, info: SettingsInfo) {
        let was_dirty = self.dirty();
        let unsaved = self.built();
        self.info = info;
        if was_dirty && !self.saving {
            // Keep the user's edits; only the folders come from the backend.
            self.draft = unsaved;
            self.draft.libraries = self.info.file.libraries.clone();
        } else {
            self.reset_draft();
        }
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    /// Screenshot mode: pretend the user typed these values.
    pub fn set_draft_for_test(&mut self, c: Config) {
        self.key_text = c.tmdb_api_key.clone().unwrap_or_default();
        self.omdb_text = c.omdb_api_key.clone().unwrap_or_default();
        self.args_text = config::join_args(&c.mpv_args);
        self.db_text = c.db_path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        self.draft = c;
    }

    pub fn start_saving(&mut self) {
        self.saving = true;
        self.saved = false;
    }

    pub fn save_result(&mut self, result: Result<(), String>) {
        self.saving = false;
        match result {
            Ok(()) => {
                self.saved = true;
                self.error = None;
                self.reset_draft();
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub fn key_result(&mut self, result: Result<String, String>) {
        self.testing = false;
        self.key_test = Some(result);
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        libraries: &[Library],
        counts: (usize, usize),
        plugins: Option<&[PluginRow]>,
        themes: &[Theme],
    ) -> Option<SettingsAction> {
        let mut action = None;
        let modal = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            let width = 760.0_f32.min(ctx.content_rect().width() - 60.0);
            let height = 470.0_f32.min(ctx.content_rect().height() - 160.0).max(200.0);
            ui.set_width(width);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Settings").size(20.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new(RichText::new("×").size(20.0)).frame(false))
                        .on_hover_text("Close")
                        .clicked()
                    {
                        action = Some(SettingsAction::Close);
                    }
                });
            });
            ui.separator();
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(130.0);
                    ui.add_space(4.0);
                    for s in Section::ALL {
                        let text = RichText::new(s.label()).size(15.0);
                        let r = ui.add_sized([126.0, 30.0], egui::Button::selectable(self.section == s, text));
                        if r.clicked() {
                            self.section = s;
                        }
                    }
                });
                // A fixed-height divider (a Separator would stretch the modal).
                let (rect, _) = ui.allocate_exact_size(vec2(9.0, height), egui::Sense::hover());
                ui.painter().vline(rect.center().x, rect.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
                ui.vertical(|ui| {
                    ScrollArea::vertical()
                        .id_salt(self.section as u8)
                        .max_height(height)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let a = match self.section {
                                Section::Library => self.library(ui, libraries),
                                Section::Metadata => self.metadata(ui),
                                Section::Playback => self.playback(ui),
                                Section::Advanced => self.advanced(ui),
                                Section::Plugins => self.plugins(ui, plugins, themes),
                                Section::About => self.about(ui, counts),
                            };
                            if a.is_some() {
                                action = a;
                            }
                        });
                });
            });
            ui.separator();
            let dirty = self.dirty();
            ui.horizontal(|ui| {
                if let Some(e) = &self.error {
                    ui.colored_label(Color32::from_rgb(230, 120, 110), e);
                } else if dirty {
                    ui.label(RichText::new("Unsaved changes").weak());
                } else if self.saved {
                    ui.label(RichText::new("Saved").color(Color32::from_rgb(120, 200, 130)));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let save = egui::Button::new(RichText::new("Save").strong().color(Color32::WHITE))
                        .fill(ui.visuals().selection.bg_fill)
                        .min_size(vec2(80.0, 0.0));
                    if ui.add_enabled(dirty && !self.saving, save).clicked() {
                        self.saving = true;
                        self.saved = false;
                        self.error = None;
                        action = Some(SettingsAction::Save(Box::new(self.built())));
                    }
                    if dirty {
                        if ui.button("Discard changes").clicked() {
                            self.reset_draft();
                            self.error = None;
                        }
                    } else if ui.button("Close").clicked() {
                        action = Some(SettingsAction::Close);
                    }
                    if self.saving {
                        ui.spinner();
                    }
                });
            });
        });
        // Esc / click outside: close only if nothing would be lost.
        if modal.should_close() && action.is_none() && !self.dirty() {
            action = Some(SettingsAction::Close);
        }
        action
    }

    fn library(&mut self, ui: &mut egui::Ui, libraries: &[Library]) -> Option<SettingsAction> {
        let mut action = None;
        heading(ui, "Media folders");
        if libraries.is_empty() {
            ui.label("No folders yet.");
        }
        for lib in libraries {
            ui.horizontal(|ui| {
                let exists = lib.path.is_dir();
                ui.label(RichText::new(lib.path.display().to_string()).strong());
                ui.label(RichText::new(lib.kind.label()).weak().small());
                if !exists {
                    warn(ui, "(doesn't exist)");
                }
            });
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button("Choose media folder…").clicked() {
                action = Some(SettingsAction::ChooseFolder);
            }
            if ui.button("Manage folders…").on_hover_text("Remove folders").clicked() {
                action = Some(SettingsAction::ManageFolders);
            }
            if ui.button("Sync now").on_hover_text("Scan the folders and fetch metadata for new items").clicked() {
                action = Some(SettingsAction::Sync);
            }
        });
        note(ui, "Folder changes are saved immediately.");

        heading(ui, "Scanning");
        ui.checkbox(&mut self.draft.watch, "Watch folders and sync automatically when files change");
        note(ui, "Uses inotify. Doesn't see changes made from other machines on network shares.");
        ui.checkbox(&mut self.draft.follow_symlinks, "Follow symbolic links");
        note(ui, "Off by default: links can create loops or show the same video twice.");
        action
    }

    fn metadata(&mut self, ui: &mut egui::Ui) -> Option<SettingsAction> {
        let mut action = None;
        heading(ui, "TMDB API key");
        note(ui, "Posters, descriptions and episode info come from The Movie Database. A free key is needed.");
        ui.horizontal(|ui| {
            let field = egui::TextEdit::singleline(&mut self.key_text)
                .password(!self.show_key)
                .hint_text("API key (v3) or read access token (v4)")
                .desired_width(360.0);
            if ui.add(field).changed() {
                self.key_test = None;
            }
            ui.checkbox(&mut self.show_key, "Show");
            if ui.add_enabled(!self.testing, egui::Button::new("Test key")).clicked() {
                self.testing = true;
                self.key_test = None;
                action = Some(SettingsAction::TestKey(self.key_text.clone()));
            }
            if self.testing {
                ui.spinner();
            }
        });
        match &self.key_test {
            Some(Ok(m)) => {
                ui.colored_label(Color32::from_rgb(120, 200, 130), m);
            }
            Some(Err(e)) => {
                ui.colored_label(Color32::from_rgb(230, 120, 110), e);
            }
            None => {}
        }
        if ui.link("Get a free key at themoviedb.org (Settings > API)").clicked() {
            open_path(Path::new("https://www.themoviedb.org/settings/api"));
        }
        if self.info.env_key {
            warn(ui, "The TMDB_API_KEY environment variable is set and is used instead of this key.");
        }

        heading(ui, "Critic scores (OMDb API key, optional)");
        note(ui, "Rotten Tomatoes, IMDb and Metacritic scores on movie pages come from OMDb. TMDB doesn't have them.");
        ui.add(
            egui::TextEdit::singleline(&mut self.omdb_text)
                .password(!self.show_key)
                .hint_text("OMDb API key")
                .desired_width(360.0),
        );
        if ui.link("Get a free key at omdbapi.com (1,000 movies a day)").clicked() {
            open_path(Path::new("https://www.omdbapi.com/apikey.aspx"));
        }
        note(ui, "Scores are fetched once per movie on the next sync.");

        heading(ui, "Language");
        ui.horizontal(|ui| {
            let current = LANGUAGES.iter().find(|(c, _)| *c == self.draft.language).map_or("Other", |(_, n)| *n);
            egui::ComboBox::from_id_salt("tmdb-language").selected_text(current).width(200.0).show_ui(ui, |ui| {
                for (code, name) in LANGUAGES {
                    ui.selectable_value(&mut self.draft.language, (*code).to_owned(), format!("{name}  ({code})"));
                }
            });
            ui.label("code:");
            ui.add(egui::TextEdit::singleline(&mut self.draft.language).desired_width(70.0));
        });
        note(ui, "Titles and descriptions in this language where TMDB has them. Applies to items matched from now on;");
        note(ui, "use Refresh show info below to update shows already in the library.");

        heading(ui, "Downloads");
        ui.checkbox(&mut self.draft.download_stills, "Download episode thumbnails");
        note(ui, "One small image per episode you have. Posters and backdrops are always downloaded.");
        ui.horizontal(|ui| {
            ui.label("Requests at once:");
            ui.add(egui::Slider::new(&mut self.draft.tmdb_concurrency, config::CONCURRENCY_RANGE));
        });
        note(ui, "Higher is faster for big libraries; TMDB allows about 40 requests per second.");

        heading(ui, "Update metadata");
        ui.horizontal(|ui| {
            if ui
                .button("Retry failed matches")
                .on_hover_text("Search TMDB again for items that couldn't be matched")
                .clicked()
            {
                action = Some(SettingsAction::RetryFailed);
            }
            if ui
                .button("Refresh show info")
                .on_hover_text("Re-fetch every matched show: new seasons, episodes and artwork")
                .clicked()
            {
                action = Some(SettingsAction::RefreshShows);
            }
        });
        note(
            ui,
            "To correct a wrong match, open the movie or show and use \"Fix match…\". Progress shows in the top bar.",
        );
        action
    }

    fn playback(&mut self, ui: &mut egui::Ui) -> Option<SettingsAction> {
        heading(ui, "Player");
        for mode in PlayerMode::ALL {
            ui.radio_value(&mut self.draft.player, mode, mode.label());
        }
        note(ui, "The built-in player uses libmpv inside this window. The mpv window option starts the mpv program.");

        heading(ui, "mpv program");
        ui.add(egui::TextEdit::singleline(&mut self.draft.mpv_path).hint_text("mpv").desired_width(360.0));
        note(ui, "Used for the separate mpv window and the command line. A name on PATH or a full path.");

        heading(ui, "mpv options");
        ui.add(
            egui::TextEdit::singleline(&mut self.args_text)
                .hint_text("e.g. --hwdec=auto --sub-scale=1.2")
                .desired_width(f32::INFINITY),
        );
        note(ui, "Passed to both players. Separate with spaces; quote values that contain spaces.");
        note(ui, "Your ~/.config/mpv/mpv.conf is read as well (subtitle/audio languages, hardware decoding…).");
        None
    }

    fn advanced(&mut self, ui: &mut egui::Ui) -> Option<SettingsAction> {
        heading(ui, "Database location");
        let default =
            config::project_dirs().map(|d| d.data_dir().join("library.db").display().to_string()).unwrap_or_default();
        ui.add(egui::TextEdit::singleline(&mut self.db_text).hint_text(&default).desired_width(f32::INFINITY));
        note(ui, "Leave empty for the default. Takes effect after restarting marquee (a new location starts empty).");
        if self.info.db_override {
            warn(ui, "marquee was started with --db, which overrides this.");
        }

        heading(ui, "Config file");
        note(ui, "All of these settings live in config.toml. Your own comments in it are kept when saving.");
        ui.horizontal(|ui| {
            if ui.button("Open config file").clicked() {
                open_path(&self.info.config_path);
            }
            if let Some(dir) = self.info.config_path.parent()
                && ui.button("Open its folder").clicked()
            {
                open_path(dir);
            }
        });
        note(ui, "If you edit the file by hand while marquee is running, restart marquee to load it.");
        None
    }

    fn plugins(&mut self, ui: &mut egui::Ui, rows: Option<&[PluginRow]>, themes: &[Theme]) -> Option<SettingsAction> {
        if !Plugins::supported() {
            note(ui, "This build of marquee has no plugin support.");
            return None;
        }
        let dir = self.info.file.plugins_dir().map(|d| d.display().to_string()).unwrap_or_default();
        heading(ui, "Lua plugins");
        note(ui, format!("Each plugin is a folder in {dir} with plugin.toml and init.lua."));
        match rows {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading plugins…");
                });
            }
            Some([]) => {
                ui.label("No plugins installed.");
            }
            Some(rows) => {
                for row in rows {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&row.name).strong());
                        ui.label(RichText::new(&row.version).weak());
                        let dark = ui.visuals().dark_mode;
                        let color = match (row.ok, dark) {
                            (true, true) => Color32::from_rgb(120, 200, 130),
                            (true, false) => Color32::from_rgb(30, 120, 50),
                            (false, true) => Color32::from_rgb(230, 170, 90),
                            (false, false) => Color32::from_rgb(170, 95, 0),
                        };
                        ui.label(RichText::new(&row.status).color(color));
                    });
                    if !row.description.is_empty() {
                        ui.label(&row.description);
                    }
                    if !row.registered.is_empty() {
                        note(ui, &row.registered);
                    }
                }
            }
        }
        heading(ui, "Theme");
        let current = self.draft.plugins.theme.clone();
        let label = match &current {
            None => "marquee (built in)".to_owned(),
            Some(name) if themes.iter().any(|t| &t.name == name) => name.clone(),
            Some(name) => format!("{name} (not available)"),
        };
        egui::ComboBox::from_id_salt("theme").selected_text(label).width(260.0).show_ui(ui, |ui| {
            ui.selectable_value(&mut self.draft.plugins.theme, None, "marquee (built in)");
            for t in themes {
                ui.selectable_value(
                    &mut self.draft.plugins.theme,
                    Some(t.name.clone()),
                    format!("{}  · {}", t.name, t.plugin),
                );
            }
        });
        if themes.is_empty() {
            note(ui, "Plugins can add themes with marquee.theme{…}. None of the enabled plugins has one.");
        } else if current.as_ref().is_some_and(|n| !themes.iter().any(|t| &t.name == n)) {
            warn(ui, "The plugin with this theme is not enabled; marquee's own look is used.");
        } else {
            note(ui, "Applies when you save.");
        }

        heading(ui, "Managing plugins");
        note(
            ui,
            "Approve and enable plugins from a terminal: `marquee plugins approve NAME` shows what a plugin asks \
             for (network hosts, folders, library changes) before turning it on. `marquee plugins disable NAME` \
             turns it off. Restart marquee after changes. Errors are logged to ~/.local/state/marquee/plugins.log.",
        );
        if let Ok(d) = self.info.file.plugins_dir()
            && d.is_dir()
            && ui.button("Open plugin folder").clicked()
        {
            open_path(&d);
        }
        None
    }

    fn about(&mut self, ui: &mut egui::Ui, (movies, shows): (usize, usize)) -> Option<SettingsAction> {
        heading(ui, &format!("marquee {}", env!("CARGO_PKG_VERSION")));
        ui.label(format!("{movies} movies · {shows} shows"));
        note(
            ui,
            "Metadata and images provided by TMDB. This product uses the TMDB API but is not endorsed or certified by TMDB.",
        );

        heading(ui, "Files");
        let rows: Vec<(&str, PathBuf, bool)> = [
            Some(("Config", self.info.config_path.clone(), false)),
            Some(("Database", self.info.db_path.clone(), false)),
            self.info.images_dir.clone().map(|p| ("Image cache", p, true)),
        ]
        .into_iter()
        .flatten()
        .collect();
        egui::Grid::new("paths").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
            for (name, path, is_dir) in rows {
                ui.label(name);
                ui.label(RichText::new(path.display().to_string()).monospace().small());
                let target = if is_dir { Some(path.as_path()) } else { path.parent() };
                if let Some(t) = target
                    && ui.small_button("Show").clicked()
                {
                    open_path(t);
                }
                ui.end_row();
            }
        });
        heading(ui, "Keyboard");
        egui::Grid::new("keys").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
            for (k, what) in [
                ("/ or Ctrl+F", "Search"),
                ("Ctrl+,", "Settings"),
                ("Esc / mouse back", "Back, clear search"),
                ("Space / K", "Play / pause (player)"),
                ("Left / Right (Shift: 60 s)", "Seek 10 s (player)"),
                ("Up / Down, M", "Volume, mute (player)"),
                ("S / F", "Subtitles / fullscreen (player)"),
            ] {
                ui.label(RichText::new(k).monospace());
                ui.label(what);
                ui.end_row();
            }
        });
        None
    }
}
