//! The UI: a poster grid per tab and a detail page. Pure presentation — every
//! byte of data arrives from `backend` or `images` over channels.

use std::path::PathBuf;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Key as KeyCode, Layout, Mesh, PointerButton, Rect,
    RichText, ScrollArea, Sense, Stroke, StrokeKind, TextureHandle, UiBuilder, Vec2, pos2, vec2,
};
use marquee_core::images::{FANART_WIDTHS, POSTER_WIDTHS, STILL_WIDTHS, best_width};
use marquee_core::db::watch::WatchTarget;
use marquee_core::model::{EpisodeDetail, FileRow, MovieDetail, ShowDetail, WatchState};
use marquee_core::player::format_time;

use crate::backend::{Backend, FromBackend, Library, Overrides, PlayerSetup, SyncJob, ToReader};
use crate::player::{Embedded, GetProcFn};
use crate::player_ui::{self, PlayerUi};
use marquee_core::config::PlayerMode;
use marquee_core::player::PlayRequest;
use crate::browse::{self, Browse, Filter, Sort};
use crate::fix::{FixAction, FixDialog};
use crate::folders::{FolderAction, FoldersDialog};
use crate::settings::{Section, SettingsAction, SettingsDialog};
use marquee_core::config::Library as LibraryFolder;
use crate::images::{ImageLoader, Key, TextureCache};
use crate::shots::{Shots, Step};

const CARD_MIN_W: f32 = 150.0;
const GAP: f32 = 18.0;
const CARD_TEXT_H: f32 = 40.0;
const RADIUS: u8 = 6;
const MARGIN: f32 = 28.0;
/// ~240 KB of GPU memory per 200px poster; 300 covers several screens of grid.
const TEXTURE_CAPACITY: usize = 300;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Movies,
    Shows,
}

enum View {
    Grid,
    Movie { id: i64, detail: Loading<MovieDetail> },
    Show { id: i64, detail: Loading<ShowDetail>, season: usize },
}

/// Something a page asked for; carried out after drawing.
enum Action {
    Play { file_id: i64, from_start: bool },
    SetWatched { target: WatchTarget, watched: bool },
    Fix { shows: bool, id: i64, title: String, year: Option<u16>, current: Option<u32> },
}

/// Grid rows passing the current search/filter, cached until an input changes.
struct Visible {
    key: (Tab, Browse, u64),
    rows: Vec<usize>,
    genres: Vec<String>,
}

/// Corner decoration on a grid card.
#[derive(Clone, Copy)]
enum Badge {
    None,
    Watched,
    Progress(f32),
    Unwatched(i64),
}

struct Card<'a> {
    id: i64,
    title: &'a str,
    sub: String,
    poster: Option<&'a str>,
    badge: Badge,
}

enum Loading<T> {
    Pending,
    Missing,
    Ready(Box<T>),
}

/// Artwork lookups for one frame: cache hits are returned, misses are collected
/// and handed to the loader at the end of the frame.
struct Art {
    textures: TextureCache,
    wants: Vec<Key>,
    pixels_per_point: f32,
}

impl Art {
    fn get(&mut self, stem: Option<&str>, widths: &[u32], points: f32) -> Option<TextureHandle> {
        let stem = stem?;
        let key: Key = (stem.to_owned(), best_width(widths, (points * self.pixels_per_point) as u32));
        if let Some(t) = self.textures.get(&key) {
            return Some(t);
        }
        if !self.textures.is_failed(&key) && !self.wants.contains(&key) {
            self.wants.push(key);
        }
        None
    }
}

pub struct MarqueeApp {
    backend: Backend,
    loader: ImageLoader,
    art: Art,
    library: Option<Library>,
    no_config: Option<(PathBuf, String)>,
    tab: Tab,
    view: View,
    status: String,
    syncing: bool,
    /// Live playback line while mpv is open.
    playing: Option<String>,
    /// Search / filter / sort, per tab.
    browse: [Browse; 2],
    visible: Option<Visible>,
    /// Bumped on every library reload (invalidates `visible`).
    generation: u64,
    focus_search: bool,
    fix: Option<FixDialog>,
    fix_seq: u64,
    /// Folder-watcher status for the Sync button's tooltip.
    watching: String,
    /// GL loader from eframe, for libmpv's renderer.
    gpa: Option<std::sync::Arc<GetProcFn>>,
    player_setup: Option<PlayerSetup>,
    /// Created on the first embedded Play; an error is remembered (no retries).
    embedded: Option<Result<Embedded, String>>,
    player_ui: PlayerUi,
    /// The player covers the window (the page underneath stays as it was).
    in_player: bool,
    /// Configured library folders (None until the backend has loaded the config).
    libraries: Option<Vec<LibraryFolder>>,
    folders: Option<FoldersDialog>,
    settings_info: Option<crate::backend::SettingsInfo>,
    settings: Option<SettingsDialog>,
    /// mpv options changed: recreate the built-in player before the next play.
    reset_player: bool,
    shots: Option<Shots>,
}

impl MarqueeApp {
    pub fn new(cc: &eframe::CreationContext<'_>, overrides: Overrides) -> Self {
        let ctx = cc.egui_ctx.clone();
        ctx.set_visuals(egui::Visuals::dark());
        // Only computes a path (XDG lookup); no disk access on the UI thread.
        let images_dir = marquee_core::images::images_dir().unwrap_or_else(|_| PathBuf::from("/nonexistent"));
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
        MarqueeApp {
            backend: Backend::start(ctx.clone(), overrides),
            loader: ImageLoader::new(ctx, images_dir, threads),
            art: Art { textures: TextureCache::new(TEXTURE_CAPACITY), wants: Vec::new(), pixels_per_point: 1.0 },
            library: None,
            no_config: None,
            tab: Tab::Movies,
            view: View::Grid,
            status: String::new(),
            syncing: false,
            playing: None,
            browse: Default::default(),
            visible: None,
            generation: 0,
            focus_search: false,
            fix: None,
            fix_seq: 0,
            watching: String::new(),
            gpa: cc.get_proc_address.clone(),
            player_setup: None,
            embedded: None,
            player_ui: PlayerUi::default(),
            in_player: false,
            libraries: None,
            folders: None,
            settings_info: None,
            settings: None,
            reset_player: false,
            shots: Shots::from_env(),
        }
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        for (key, image) in self.loader.drain() {
            self.art.textures.insert(ctx, key, image);
        }
        while let Ok(msg) = self.backend.rx.try_recv() {
            match msg {
                FromBackend::NoConfig { path, message } => self.no_config = Some((path, message)),
                FromBackend::Library(lib) => {
                    self.library = Some(lib);
                    self.generation += 1;
                    self.art.textures.clear_failed(); // a sync may have cached new art
                }
                FromBackend::Movie(d) => {
                    if let View::Movie { id, detail } = &mut self.view
                        && d.as_ref().is_none_or(|d| d.id == *id)
                    {
                        *detail = d.map_or(Loading::Missing, Loading::Ready);
                    }
                }
                FromBackend::Show(d) => {
                    if let View::Show { id, detail, season } = &mut self.view
                        && d.as_ref().is_none_or(|d| d.id == *id)
                    {
                        if let Some(d) = &d {
                            *season = (*season).min(d.seasons.len().saturating_sub(1));
                        }
                        *detail = d.map_or(Loading::Missing, Loading::Ready);
                    }
                }
                FromBackend::Status(s) => {
                    self.syncing = true;
                    self.status = s;
                }
                FromBackend::ScanDone => self.backend.send(ToReader::LoadLibrary),
                FromBackend::SyncDone(summary) => {
                    self.syncing = false;
                    self.status = summary;
                    self.art.textures.clear_failed();
                    self.reload();
                }
                FromBackend::PlayerSetup(setup) => {
                    if self.player_setup.as_ref().is_some_and(|old| old.mpv_args != setup.mpv_args) {
                        self.reset_player = true;
                    }
                    self.player_setup = Some(setup);
                }
                FromBackend::Settings(info) => {
                    if let Some(d) = &mut self.settings {
                        d.refresh((*info).clone());
                    }
                    self.settings_info = Some(*info);
                }
                FromBackend::SettingsSaved(result) => {
                    if result.is_ok() {
                        self.status = "Settings saved".into();
                    }
                    if let Some(d) = &mut self.settings {
                        d.save_result(result);
                    }
                }
                FromBackend::KeyTest(result) => {
                    if let Some(d) = &mut self.settings {
                        d.key_result(result);
                    }
                }
                FromBackend::Libraries(libs) => {
                    // First run (no folders yet): go straight to choosing one.
                    if self.libraries.is_none() && libs.is_empty() && self.shots.is_none() {
                        self.folders = Some(FoldersDialog::new(true));
                    }
                    if let Some(d) = &mut self.folders {
                        d.applied();
                    }
                    self.libraries = Some(libs);
                }
                FromBackend::FolderError(e) => match &mut self.folders {
                    Some(d) => {
                        d.busy = false;
                        d.error = Some(e);
                    }
                    None => self.status = format!("Error: {e}"),
                },
                FromBackend::PlayEmbedded(req) => self.play_embedded(ctx, req),
                FromBackend::Playing(line) => self.playing = Some(line),
                FromBackend::PlaybackEnded(summary) => {
                    self.playing = None;
                    self.status = summary;
                    self.reload();
                }
                FromBackend::WatchChanged => self.reload(),
                FromBackend::SearchResults { seq, result } => {
                    if let Some(f) = &mut self.fix {
                        f.results(seq, result);
                    }
                }
                FromBackend::Fixed { shows, old_id, title, result } => match result {
                    Ok(new_id) => {
                        self.fix = None;
                        self.status = format!("Re-matched as {title}");
                        let showing_old = match &self.view {
                            View::Movie { id, .. } => !shows && *id == old_id,
                            View::Show { id, .. } => shows && *id == old_id,
                            View::Grid => false,
                        };
                        self.art.textures.clear_failed();
                        if showing_old && new_id != old_id {
                            if shows { self.open_show(new_id) } else { self.open_movie(new_id) }
                        }
                        self.reload();
                    }
                    Err(e) => match &mut self.fix {
                        Some(f) if f.id == old_id => f.failed(format!("Could not re-match: {e}")),
                        _ => self.status = format!("Fix match failed: {e}"),
                    },
                },
                FromBackend::Watching { dirs, warnings } => {
                    self.watching = if dirs > 0 { format!("Watching {dirs} folders for changes") } else { String::new() };
                    if let Some(w) = warnings.first() {
                        self.status = format!("Warning: {w}");
                        self.watching = format!("{}\n{}", self.watching, warnings.join("\n")).trim().to_owned();
                    }
                }
                FromBackend::Error(e) => {
                    self.syncing = false;
                    self.status = format!("Error: {e}");
                }
            }
        }
    }

    /// Re-query the library and whatever detail page is open.
    fn reload(&self) {
        self.backend.send(ToReader::LoadLibrary);
        match &self.view {
            View::Movie { id, .. } => self.backend.send(ToReader::Movie(*id)),
            View::Show { id, .. } => self.backend.send(ToReader::Show(*id)),
            View::Grid => {}
        }
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::Play { file_id, from_start } => {
                if self.in_player || self.embedded_active() {
                    return;
                }
                self.status = "Starting playback…".into();
                self.backend.send(ToReader::Play { file_id, from_start });
            }
            Action::SetWatched { target, watched } => self.backend.send(ToReader::SetWatched { target, watched }),
            Action::Fix { shows, id, title, year, current } => {
                self.fix_seq += 1;
                let (dialog, search) = FixDialog::open(shows, id, &title, year, current, self.fix_seq);
                self.fix = Some(dialog);
                self.fix_action(search);
            }
        }
    }

    fn embedded_active(&self) -> bool {
        matches!(&self.embedded, Some(Ok(e)) if e.state().active)
    }

    fn open_settings(&mut self, section: Section) {
        match &self.settings_info {
            Some(info) => self.settings = Some(SettingsDialog::new(info.clone(), section)),
            None => self.status = "Settings are still loading".into(),
        }
    }

    /// Open the embedded player (creating it on first use) and load `req`; if
    /// libmpv can't be used and the config allows it, hand over to external mpv.
    fn play_embedded(&mut self, ctx: &egui::Context, req: PlayRequest) {
        let Some(setup) = self.player_setup.clone() else { return };
        if self.embedded.is_none() {
            let created = match &self.gpa {
                Some(gpa) => Embedded::new(ctx, std::sync::Arc::clone(gpa), setup.db_path.clone(), &setup.mpv_args),
                None => Err("no OpenGL context".into()),
            };
            self.embedded = Some(created);
        }
        match self.embedded.as_ref().expect("set above") {
            Ok(player) => {
                if let Some(w) = player.warnings.first() {
                    self.status = format!("Warning: {w}");
                }
                player.load(req);
                self.player_ui.reset();
                self.in_player = true;
            }
            Err(e) if setup.mode == PlayerMode::Auto => {
                self.status = format!("Embedded player unavailable ({e}) — using mpv");
                self.playing = Some("Starting mpv…".into());
                self.backend.send(ToReader::PlayExternal(req));
            }
            Err(e) => self.status = format!("Embedded player unavailable: {e}"),
        }
    }

    fn leave_player(&mut self, ctx: &egui::Context) {
        self.in_player = false;
        if ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
    }

    fn fix_action(&mut self, action: FixAction) {
        match action {
            FixAction::Search { shows, query, year, seq } => self.backend.send(ToReader::Search { shows, query, year, seq }),
            FixAction::Apply { shows, id, tmdb_id, title } => self.backend.fix(shows, id, tmdb_id, title),
            FixAction::Close => self.fix = None,
        }
    }

    fn tab_index(&self) -> usize {
        match self.tab {
            Tab::Movies => 0,
            Tab::Shows => 1,
        }
    }

    /// Rows of the current tab that pass its search/filter (recomputed only
    /// when the library, tab or browse settings change).
    fn refresh_visible(&mut self) {
        let Some(lib) = &self.library else { return };
        let b = &self.browse[self.tab_index()];
        let key = (self.tab, b.clone(), self.generation);
        if self.visible.as_ref().is_some_and(|v| v.key == key) {
            return;
        }
        let (rows, genres) = match self.tab {
            Tab::Movies => (browse::select(&lib.movies, b), browse::all_genres(&lib.movies)),
            Tab::Shows => (browse::select(&lib.shows, b), browse::all_genres(&lib.shows)),
        };
        self.visible = Some(Visible { key, rows, genres });
    }

    fn open_movie(&mut self, id: i64) {
        self.view = View::Movie { id, detail: Loading::Pending };
        self.backend.send(ToReader::Movie(id));
    }

    fn open_show(&mut self, id: i64) {
        self.view = View::Show { id, detail: Loading::Pending, season: 0 };
        self.backend.send(ToReader::Show(id));
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add_space(MARGIN - 8.0);
            if matches!(self.view, View::Grid) {
                ui.label(RichText::new("marquee").size(18.0).strong());
                ui.add_space(16.0);
                let (movies, shows) =
                    self.library.as_ref().map_or((0, 0), |l| (l.movies.len(), l.shows.len()));
                ui.selectable_value(&mut self.tab, Tab::Movies, format!("Movies  {movies}"));
                ui.selectable_value(&mut self.tab, Tab::Shows, format!("Shows  {shows}"));
                ui.add_space(16.0);
                let i = self.tab_index();
                let search = ui.add(
                    egui::TextEdit::singleline(&mut self.browse[i].query)
                        .hint_text("Search  ( / )")
                        .desired_width(220.0),
                );
                if std::mem::take(&mut self.focus_search) {
                    search.request_focus();
                }
                if !self.browse[i].query.is_empty() && ui.small_button("x").on_hover_text("Clear search").clicked() {
                    self.browse[i].query.clear();
                }
            } else if ui.button("‹  Back").clicked() {
                self.view = View::Grid;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(MARGIN - 8.0);
                let sync = ui.add_enabled(!self.syncing, egui::Button::new("Sync"));
                if ui.button("Settings").on_hover_text("All settings: folders, metadata, playback… (Ctrl+,)").clicked() {
                    self.open_settings(Section::Library);
                }
                let pick = egui::Button::new(RichText::new("Choose media folder…").strong().color(Color32::WHITE))
                    .fill(ui.visuals().selection.bg_fill);
                if ui.add(pick).on_hover_text("Pick the folder your movies and shows are in").clicked() {
                    self.folders = Some(FoldersDialog::new(true));
                }
                let tip = format!("Scan folders and fetch metadata for new items\n{}", self.watching);
                if sync.on_hover_text(tip.trim()).clicked() {
                    self.syncing = true;
                    self.status = "Starting sync…".into();
                    self.backend.sync();
                }
                if self.syncing {
                    ui.spinner();
                }
                match &self.playing {
                    Some(line) => ui.add(egui::Label::new(RichText::new(line).color(ui.visuals().selection.stroke.color)).truncate()),
                    None => ui.add(egui::Label::new(RichText::new(&self.status).weak()).truncate()),
                };
            });
        });
    }
}

impl eframe::App for MarqueeApp {
    /// Stop embedded playback (saving progress) and free libmpv's GL renderer
    /// while the GL context is still current.
    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Some(Ok(player)) = &mut self.embedded {
            player.shutdown(gl);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.art.textures.begin_frame();
        self.art.pixels_per_point = ctx.pixels_per_point();
        self.art.wants.clear();
        self.handle_messages(&ctx);

        if let Some(dialog) = &mut self.fix
            && let Some(a) = dialog.show(&ctx, &mut self.fix_seq)
        {
            self.fix_action(a);
        }
        if self.reset_player && !self.in_player {
            self.reset_player = false;
            if let Some(Ok(mut player)) = self.embedded.take() {
                player.shutdown(frame.gl().map(|gl| &**gl));
            }
        }
        if let Some(dialog) = &mut self.settings {
            let counts = self.library.as_ref().map_or((0, 0), |l| (l.movies.len(), l.shows.len()));
            if let Some(a) = dialog.show(&ctx, self.libraries.as_deref().unwrap_or_default(), counts) {
                match a {
                    SettingsAction::Save(cfg) => self.backend.send(ToReader::SaveSettings(cfg)),
                    SettingsAction::TestKey(key) => self.backend.send(ToReader::TestKey(key)),
                    SettingsAction::ChooseFolder => self.folders = Some(FoldersDialog::new(true)),
                    SettingsAction::ManageFolders => self.folders = Some(FoldersDialog::new(false)),
                    SettingsAction::Sync => {
                        self.syncing = true;
                        self.backend.sync();
                    }
                    SettingsAction::RetryFailed => {
                        self.syncing = true;
                        self.backend.job(SyncJob::RetryFailed);
                    }
                    SettingsAction::RefreshShows => {
                        self.syncing = true;
                        self.backend.job(SyncJob::RefreshShows);
                    }
                    SettingsAction::Close => self.settings = None,
                }
            }
        }
        if let Some(dialog) = &mut self.folders
            && let Some(a) = dialog.show(&ctx, self.libraries.as_deref().unwrap_or_default())
        {
            match a {
                FolderAction::Add(path, kind) => self.backend.send(ToReader::AddLibrary { path, kind }),
                FolderAction::Remove(path) => self.backend.send(ToReader::RemoveLibrary(path)),
                FolderAction::Close => self.folders = None,
            }
        }
        // Embedded playback ended (EOF, error, or after Back): report and refresh.
        if let Some(Ok(player)) = &self.embedded
            && let Some(summary) = player.take_ended()
        {
            self.status = summary;
            if self.in_player {
                self.leave_player(&ctx);
            }
            self.reload();
        }
        if !self.in_player {
            let typing = ctx.memory(|m| m.focused().is_some());
            let back = ui.input(|i| i.key_pressed(KeyCode::Escape) || i.pointer.button_pressed(PointerButton::Extra1));
            if ui.input(|i| i.modifiers.command && i.key_pressed(KeyCode::Comma)) && self.settings.is_none() {
                self.open_settings(Section::Library);
            }
            if self.fix.is_none() && self.folders.is_none() && self.settings.is_none() && back {
                match self.view {
                    View::Grid => self.browse[self.tab_index()].query.clear(),
                    _ => self.view = View::Grid,
                }
            }
            let find = ui.input(|i| (i.modifiers.command && i.key_pressed(KeyCode::F)) || (!typing && i.key_pressed(KeyCode::Slash)));
            if find && self.fix.is_none() {
                self.view = View::Grid;
                self.focus_search = true;
            }
        }
        self.refresh_visible();

        if self.in_player
            && let Some(Ok(player)) = &self.embedded
        {
            let mut back = false;
            let ui_state = &mut self.player_ui;
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(Color32::BLACK))
                .show(ui, |ui| back = player_ui::show(ui, player, ui_state));
            if back {
                player.stop();
                self.leave_player(&ctx);
            }
        } else {
            egui::Panel::top("top_bar")
                .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(0, 10)))
                .show(ui, |ui| self.top_bar(ui));

            egui::CentralPanel::default()
                .frame(egui::Frame::central_panel(ui.style()).inner_margin(0.0))
                .show(ui, |ui| {
                    if let Some((path, message)) = &self.no_config {
                        welcome(ui, path, message);
                        return;
                    }
                    let Some(library) = &self.library else {
                        centered(ui, |ui| {
                            ui.spinner();
                            ui.label("Loading library…");
                        });
                        return;
                    };
                    let mut open: Option<(Tab, i64)> = None;
                    let mut action: Option<Action> = None;
                    match &mut self.view {
                        View::Grid => {
                            let tab_i = match self.tab {
                                Tab::Movies => 0,
                                Tab::Shows => 1,
                            };
                            let total = if self.tab == Tab::Movies { library.movies.len() } else { library.shows.len() };
                            let empty: (Vec<usize>, Vec<String>) = Default::default();
                            let (rows, genres) = self.visible.as_ref().map_or((&empty.0, &empty.1), |v| (&v.rows, &v.genres));
                            if total > 0 {
                                filter_bar(ui, &mut self.browse[tab_i], genres, rows.len(), total);
                            }
                            let clicked = match self.tab {
                                Tab::Movies => grid(ui, &mut self.art, "movies", rows.len(), |i| {
                                    let m = &library.movies[rows[i]];
                                    let badge = match (m.watched, m.progress) {
                                        (_, Some(p)) => Badge::Progress(p),
                                        (true, None) => Badge::Watched,
                                        _ => Badge::None,
                                    };
                                    Card {
                                        id: m.id,
                                        title: &m.title,
                                        sub: m.year.map(|y| y.to_string()).unwrap_or_default(),
                                        poster: m.poster_cache.as_deref(),
                                        badge,
                                    }
                                }),
                                Tab::Shows => grid(ui, &mut self.art, "shows", rows.len(), |i| {
                                    let s = &library.shows[rows[i]];
                                    let seasons = if s.season_count == 1 { "1 season".into() } else { format!("{} seasons", s.season_count) };
                                    let sub = match s.year {
                                        Some(y) => format!("{y} · {seasons}"),
                                        None => seasons,
                                    };
                                    let badge = if s.unwatched_count == 0 { Badge::Watched } else { Badge::Unwatched(s.unwatched_count) };
                                    Card { id: s.id, title: &s.title, sub, poster: s.poster_cache.as_deref(), badge }
                                }),
                            };
                            if let Some(id) = clicked {
                                open = Some((self.tab, id));
                            }
                            if total == 0 {
                                let libs = self.libraries.as_deref().unwrap_or_default();
                                let missing: Vec<String> =
                                    libs.iter().filter(|l| !l.path.is_dir()).map(|l| l.path.display().to_string()).collect();
                                centered(ui, |ui| {
                                    if libs.is_empty() {
                                        ui.label(RichText::new("Welcome to marquee").size(22.0));
                                        ui.label(RichText::new("Choose the folder your movies and shows are in.").weak());
                                    } else {
                                        ui.label(RichText::new("Nothing here yet").size(18.0));
                                        if missing.is_empty() {
                                            ui.label(RichText::new("No videos found in your library folders yet — scanning may still be running.").weak());
                                        } else {
                                            ui.label(RichText::new(format!("These library folders don't exist: {}", missing.join(", "))).weak());
                                        }
                                    }
                                    ui.add_space(10.0);
                                    let b = egui::Button::new(RichText::new("Choose media folder…").size(16.0).strong().color(Color32::WHITE))
                                        .fill(ui.visuals().selection.bg_fill)
                                        .min_size(vec2(220.0, 38.0));
                                    if ui.add(b).clicked() {
                                        self.folders = Some(FoldersDialog::new(true));
                                    }
                                });
                            } else if rows.is_empty() {
                                centered(ui, |ui| {
                                    ui.label(RichText::new("No matches").size(18.0));
                                    if ui.button("Clear search and filters").clicked() {
                                        let sort = self.browse[tab_i].sort;
                                        self.browse[tab_i] = Browse { sort, ..Default::default() };
                                    }
                                });
                            }
                        }
                        View::Movie { detail, .. } => match detail {
                            Loading::Ready(d) => movie_page(ui, &mut self.art, d, &mut action),
                            Loading::Pending => centered(ui, |ui| {
                                ui.spinner();
                            }),
                            Loading::Missing => centered(ui, |ui| {
                                ui.label("This item is no longer in the library.");
                            }),
                        },
                        View::Show { detail, season, .. } => match detail {
                            Loading::Ready(d) => show_page(ui, &mut self.art, d, season, &mut action),
                            Loading::Pending => centered(ui, |ui| {
                                ui.spinner();
                            }),
                            Loading::Missing => centered(ui, |ui| {
                                ui.label("This item is no longer in the library.");
                            }),
                        },
                    }
                    match open {
                        Some((Tab::Movies, id)) => self.open_movie(id),
                        Some((Tab::Shows, id)) => self.open_show(id),
                        None => {}
                    }
                    if let Some(a) = action {
                        self.act(a);
                    }
                });
        }

        let art_settled = self.art.wants.is_empty();
        self.loader.request(std::mem::take(&mut self.art.wants));

        if let Some(shots) = &mut self.shots {
            let view_ready = detail_state(&self.view) != Some(false);
            let fix_ready = self.fix.as_ref().is_none_or(|f| !matches!(f.state, crate::fix::FixState::Searching | crate::fix::FixState::Applying(_)));
            let player_ready = match &self.embedded {
                Some(Ok(_)) if self.in_player && shots.waiting_for_end => false,
                Some(Ok(p)) if self.in_player => {
                    let st = p.state();
                    st.loaded && st.position.unwrap_or(0.0) >= 2.0
                }
                Some(Ok(p)) => !p.state().active,
                _ => true,
            };
            self.player_ui.pin_controls = true;
            let folders_ready = self.folders.as_ref().is_none_or(|d| !d.busy) && self.settings.as_ref().is_none_or(|d| !d.is_saving());
            let ready = folders_ready
                && self.library.is_some()
                && (art_settled || self.in_player)
                && view_ready
                && self.playing.is_none()
                && fix_ready
                && !self.syncing
                && player_ready;
            match shots.frame(&ctx, self.library.is_some(), ready) {
                Some(Step::OpenFirstMovie) => {
                    if let Some(id) = self.library.as_ref().and_then(|l| l.movies.first()).map(|m| m.id) {
                        self.open_movie(id);
                    }
                }
                Some(Step::PlayFirstFile) => {
                    if let View::Movie { detail: Loading::Ready(d), .. } = &self.view
                        && let Some(f) = d.files.first()
                    {
                        let file_id = f.id;
                        self.act(Action::Play { file_id, from_start: false });
                    }
                }
                Some(Step::WaitEnd) => {}
                Some(Step::OpenFolders) => {
                    let mut d = FoldersDialog::new(true);
                    if let Some(dir) = std::env::var_os("MARQUEE_SCREENSHOTS_FOLDER") {
                        d.browse_to(dir.into());
                    }
                    self.folders = Some(d);
                }
                Some(Step::AddFolder) => {
                    if let Some(d) = &mut self.folders
                        && let Some((path, kind)) = d.browsing()
                    {
                        d.busy = true;
                        self.backend.send(ToReader::AddLibrary { path, kind });
                    }
                }
                Some(Step::CloseFolders) => self.folders = None,
                Some(Step::Settings(i)) => match &mut self.settings {
                    Some(d) => d.section = Section::ALL[i],
                    None => self.open_settings(Section::ALL[i]),
                },
                Some(Step::EditSettings) => {
                    if let Some(d) = &mut self.settings {
                        d.section = Section::Metadata;
                        let mut c = self.settings_info.as_ref().map(|i| i.file.clone()).unwrap_or_default();
                        c.language = "de-DE".into();
                        c.tmdb_concurrency = 4;
                        c.mpv_args = vec!["--hwdec=auto".into(), "--title=a b".into()];
                        c.player = marquee_core::config::PlayerMode::External;
                        d.set_draft_for_test(c.clone());
                        d.start_saving();
                        self.backend.send(ToReader::SaveSettings(Box::new(c)));
                    }
                }
                Some(Step::StopPlayback) => {
                    if self.in_player
                        && let Some(Ok(p)) = &self.embedded
                    {
                        p.stop();
                        self.leave_player(&ctx);
                    }
                }
                Some(Step::ShowsGrid) => {
                    self.view = View::Grid;
                    self.tab = Tab::Shows;
                }
                Some(Step::OpenFirstShow) => {
                    if let Some(id) = self.library.as_ref().and_then(|l| l.shows.first()).map(|s| s.id) {
                        self.open_show(id);
                    }
                }
                Some(Step::Search(q)) => {
                    self.view = View::Grid;
                    self.tab = Tab::Movies;
                    self.browse[0].query = q.into();
                }
                Some(Step::OpenFix) => {
                    self.refresh_visible();
                    let first = self.visible.as_ref().and_then(|v| v.rows.first()).copied();
                    if let Some(m) = first.and_then(|i| self.library.as_ref()?.movies.get(i)) {
                        let a = Action::Fix { shows: false, id: m.id, title: m.title.clone(), year: m.year, current: m.tmdb_id };
                        self.act(a);
                    }
                }
                Some(Step::ApplyFix(tmdb_id)) => {
                    if let Some(f) = &self.fix {
                        let a = FixAction::Apply { shows: false, id: f.id, tmdb_id, title: format!("tmdb:{tmdb_id}") };
                        self.fix_action(a);
                        if let Some(f) = &mut self.fix {
                            f.state = crate::fix::FixState::Applying(format!("tmdb:{tmdb_id}"));
                        }
                    }
                    self.browse[0].query.clear();
                }
                Some(Step::AfterWatch) => {}
                Some(Step::Quit) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                None => {}
            }
        }
    }
}

/// For detail views: Some(true) once loaded (or missing), Some(false) while pending.
fn detail_state(view: &View) -> Option<bool> {
    match view {
        View::Grid => None,
        View::Movie { detail, .. } => Some(!matches!(detail, Loading::Pending)),
        View::Show { detail, .. } => Some(!matches!(detail, Loading::Pending)),
    }
}

// ---------------------------------------------------------------- grid

/// Filter / genre / sort controls above the grid.
fn filter_bar(ui: &mut egui::Ui, b: &mut Browse, genres: &[String], shown: usize, total: usize) {
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(MARGIN);
        for f in Filter::ALL {
            ui.selectable_value(&mut b.filter, f, f.label());
        }
        ui.add_space(12.0);
        if !genres.is_empty() {
            egui::ComboBox::from_id_salt("genre")
                .selected_text(b.genre.as_deref().unwrap_or("All genres"))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut b.genre, None, "All genres");
                    for g in genres {
                        ui.selectable_value(&mut b.genre, Some(g.clone()), g);
                    }
                });
        }
        egui::ComboBox::from_id_salt("sort").selected_text(format!("Sort: {}", b.sort.label())).show_ui(ui, |ui| {
            for s in Sort::ALL {
                ui.selectable_value(&mut b.sort, s, s.label());
            }
        });
        if !b.is_default() {
            ui.label(RichText::new(format!("{shown} of {total}")).weak());
        }
    });
    ui.add_space(2.0);
}

/// Virtualised poster grid: only visible rows are laid out, so only their
/// posters are requested. Returns the id of a clicked card.
fn grid<'a>(
    ui: &mut egui::Ui,
    art: &mut Art,
    id_salt: &str,
    count: usize,
    item: impl Fn(usize) -> Card<'a>,
) -> Option<i64> {
    if count == 0 {
        return None;
    }
    let width = ui.available_width() - 2.0 * MARGIN;
    let cols = (((width + GAP) / (CARD_MIN_W + GAP)).floor() as usize).max(1);
    let card_w = ((width - GAP * (cols - 1) as f32) / cols as f32).floor();
    let poster_h = (card_w * 1.5).round();
    let row_h = poster_h + CARD_TEXT_H;
    let rows = count.div_ceil(cols);

    let mut clicked = None;
    ui.spacing_mut().item_spacing = vec2(GAP, GAP);
    ScrollArea::vertical().id_salt(id_salt).auto_shrink([false, false]).show_rows(ui, row_h, rows, |ui, range| {
        if range.start == 0 {
            ui.add_space(8.0);
        }
        for row in range {
            ui.horizontal(|ui| {
                ui.add_space(MARGIN);
                for col in 0..cols {
                    let i = row * cols + col;
                    if i >= count {
                        break;
                    }
                    let c = item(i);
                    if card(ui, art, vec2(card_w, poster_h), &c) {
                        clicked = Some(c.id);
                    }
                }
            });
        }
    });
    clicked
}

fn card(ui: &mut egui::Ui, art: &mut Art, poster_size: Vec2, c: &Card<'_>) -> bool {
    let (title, sub, poster) = (c.title, c.sub.as_str(), c.poster);
    let (rect, resp) = ui.allocate_exact_size(vec2(poster_size.x, poster_size.y + CARD_TEXT_H), Sense::click());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let poster_rect = Rect::from_min_size(rect.min, poster_size);
    match art.get(poster, POSTER_WIDTHS, poster_size.x) {
        Some(tex) => paint_cover(ui, &tex, poster_rect, Color32::WHITE),
        None => placeholder(ui, poster_rect, title),
    }
    paint_badge(ui, poster_rect, c.badge);
    if resp.hovered() {
        ui.painter().rect_stroke(
            poster_rect,
            RADIUS,
            Stroke::new(2.0, ui.visuals().selection.stroke.color),
            StrokeKind::Outside,
        );
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let text = Rect::from_min_size(pos2(rect.min.x, poster_rect.max.y + 6.0), vec2(poster_size.x, 17.0));
    ui.put(text, egui::Label::new(RichText::new(title).strong()).truncate().selectable(false));
    let text2 = text.translate(vec2(0.0, 17.0));
    ui.put(text2, egui::Label::new(RichText::new(sub).weak().size(12.0)).truncate().selectable(false));
    resp.clicked()
}

fn accent(ui: &egui::Ui) -> Color32 {
    ui.visuals().selection.bg_fill
}

/// Watched check / unwatched count in the top-right corner, progress along the bottom.
fn paint_badge(ui: &egui::Ui, rect: Rect, badge: Badge) {
    let painter = ui.painter();
    let corner = pos2(rect.max.x - 16.0, rect.min.y + 16.0);
    match badge {
        Badge::None => {}
        Badge::Watched => paint_check(ui, corner, 11.0),
        Badge::Unwatched(n) => {
            let galley = painter.layout_no_wrap(n.to_string(), FontId::proportional(13.0), Color32::WHITE);
            let w = (galley.size().x + 12.0).max(22.0);
            let pill = Rect::from_center_size(pos2(rect.max.x - 8.0 - w / 2.0, corner.y), vec2(w, 22.0));
            painter.rect_filled(pill, 11, accent(ui));
            painter.galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);
        }
        Badge::Progress(p) => paint_progress(ui, rect, p),
    }
}

fn paint_check(ui: &egui::Ui, center: egui::Pos2, r: f32) {
    let painter = ui.painter();
    painter.circle_filled(center, r, accent(ui));
    let stroke = Stroke::new(2.2, Color32::WHITE);
    let (a, b, c) = (
        center + vec2(-r * 0.45, 0.0),
        center + vec2(-r * 0.12, r * 0.35),
        center + vec2(r * 0.48, -r * 0.35),
    );
    painter.line_segment([a, b], stroke);
    painter.line_segment([b, c], stroke);
}

fn paint_progress(ui: &egui::Ui, rect: Rect, progress: f32) {
    let bar = Rect::from_min_max(pos2(rect.min.x, rect.max.y - 5.0), rect.max);
    ui.painter().rect_filled(bar, CornerRadius { nw: 0, ne: 0, sw: RADIUS, se: RADIUS }, Color32::from_black_alpha(170));
    let fill = Rect::from_min_max(bar.min, pos2(bar.min.x + bar.width() * progress.clamp(0.0, 1.0), bar.max.y));
    ui.painter().rect_filled(fill, CornerRadius { nw: 0, ne: 0, sw: RADIUS, se: 0 }, accent(ui));
}

/// Primary + secondary play buttons and the watched toggle.
fn play_controls(ui: &mut egui::Ui, file_id: Option<i64>, label: &str, watch: Option<&WatchState>, target: WatchTarget, action: &mut Option<Action>) {
    let resume = watch.and_then(|w| w.resume_point());
    let watched = watch.is_some_and(|w| w.watched);
    ui.horizontal(|ui| {
        if let Some(file_id) = file_id {
            let text = match resume {
                Some(r) => format!("Resume {label}from {}", format_time(r)),
                None => format!("Play {label}").trim_end().to_owned(),
            };
            let play = egui::Button::new(RichText::new(text).size(16.0).strong().color(Color32::WHITE))
                .fill(accent(ui))
                .min_size(vec2(110.0, 34.0));
            if ui.add(play).clicked() {
                *action = Some(Action::Play { file_id, from_start: false });
            }
            if resume.is_some() && ui.add(egui::Button::new("Play from start").min_size(vec2(0.0, 34.0))).clicked() {
                *action = Some(Action::Play { file_id, from_start: true });
            }
        }
        let toggle = if watched { "Mark unwatched" } else { "Mark watched" };
        if ui.add(egui::Button::new(toggle).min_size(vec2(0.0, 34.0))).clicked() {
            *action = Some(Action::SetWatched { target, watched: !watched });
        }
        if watched {
            let (r, _) = ui.allocate_exact_size(vec2(22.0, 34.0), Sense::hover());
            paint_check(ui, r.center(), 9.0);
            ui.label(RichText::new("Watched").weak());
        }
    });
    if let Some(p) = watch.and_then(|w| w.progress()) {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width().min(360.0), 5.0), Sense::hover());
        ui.painter().rect_filled(r, 2, Color32::from_white_alpha(30));
        ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width() * p, r.height())), 2, accent(ui));
    }
}

/// Draw `tex` filling `rect`, cropping (not stretching) to keep its aspect ratio.
fn paint_cover(ui: &egui::Ui, tex: &TextureHandle, rect: Rect, tint: Color32) {
    let img = tex.resolution_vec2();
    let (ia, ra) = (img.x / img.y, rect.width() / rect.height());
    let uv = if ia > ra {
        let w = ra / ia;
        Rect::from_min_max(pos2((1.0 - w) / 2.0, 0.0), pos2((1.0 + w) / 2.0, 1.0))
    } else {
        let h = ia / ra;
        Rect::from_min_max(pos2(0.0, (1.0 - h) / 2.0), pos2(1.0, (1.0 + h) / 2.0))
    };
    egui::Image::from_texture(tex).uv(uv).tint(tint).corner_radius(RADIUS).paint_at(ui, rect);
}

fn placeholder(ui: &egui::Ui, rect: Rect, title: &str) {
    let painter = ui.painter();
    painter.rect_filled(rect, RADIUS, ui.visuals().faint_bg_color.gamma_multiply(2.5));
    let galley = painter.layout(
        title.to_owned(),
        FontId::proportional(15.0),
        ui.visuals().weak_text_color(),
        rect.width() - 24.0,
    );
    let pos = rect.center() - galley.size() / 2.0;
    painter.galley(pos, galley, Color32::GRAY);
}

fn centered(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.with_layout(Layout::centered_and_justified(egui::Direction::TopDown), |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() / 3.0);
            add(ui);
        });
    });
}

fn welcome(ui: &mut egui::Ui, path: &std::path::Path, message: &str) {
    centered(ui, |ui| {
        ui.label(RichText::new("Welcome to marquee").size(26.0).strong());
        ui.add_space(8.0);
        ui.label(message);
        ui.add_space(8.0);
        ui.label(RichText::new(path.display().to_string()).monospace());
    });
}

// ---------------------------------------------------------------- detail pages

/// Fanart backdrop, darkened and faded into the page, with the poster and title on top.
fn hero(ui: &mut egui::Ui, art: &mut Art, fanart: Option<&str>, poster: Option<&str>, title: &str, meta: &str) {
    let width = ui.available_width();
    let height = (width * 0.42).clamp(300.0, 460.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let bg = ui.visuals().panel_fill;

    if let Some(tex) = art.get(fanart, FANART_WIDTHS, width) {
        let img = tex.resolution_vec2();
        // Cover, anchored to the top third (faces usually sit high in backdrops).
        let ra = rect.width() / rect.height();
        let ia = img.x / img.y;
        let uv = if ia > ra {
            let w = ra / ia;
            Rect::from_min_max(pos2((1.0 - w) / 2.0, 0.0), pos2((1.0 + w) / 2.0, 1.0))
        } else {
            let h = ia / ra;
            Rect::from_min_max(pos2(0.0, (1.0 - h) / 3.0), pos2(1.0, (1.0 - h) / 3.0 + h))
        };
        egui::Image::from_texture(&tex).uv(uv).tint(Color32::from_gray(120)).paint_at(ui, rect);
    }
    // Fade the bottom 60% into the panel colour.
    let fade = Rect::from_min_max(pos2(rect.min.x, rect.min.y + rect.height() * 0.4), rect.max);
    let mut mesh = Mesh::default();
    mesh.colored_vertex(fade.left_top(), Color32::TRANSPARENT);
    mesh.colored_vertex(fade.right_top(), Color32::TRANSPARENT);
    mesh.colored_vertex(fade.left_bottom(), bg);
    mesh.colored_vertex(fade.right_bottom(), bg);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    ui.painter().add(mesh);

    let poster_w = 180.0;
    let poster_rect = Rect::from_min_size(
        pos2(rect.min.x + MARGIN, rect.max.y - poster_w * 1.5 - 8.0),
        vec2(poster_w, poster_w * 1.5),
    );
    match art.get(poster, POSTER_WIDTHS, poster_w) {
        Some(tex) => paint_cover(ui, &tex, poster_rect, Color32::WHITE),
        None => placeholder(ui, poster_rect, title),
    }

    let text_rect = Rect::from_min_max(
        pos2(poster_rect.max.x + 28.0, rect.min.y + 24.0),
        pos2(rect.max.x - MARGIN, rect.max.y - 12.0),
    );
    ui.scope_builder(UiBuilder::new().max_rect(text_rect).layout(Layout::bottom_up(Align::Min)), |ui| {
        ui.label(RichText::new(meta).color(Color32::from_gray(200)));
        ui.add(egui::Label::new(RichText::new(title).size(34.0).strong().color(Color32::WHITE)).wrap());
    });
}

fn body(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .inner_margin(egui::Margin { left: MARGIN as i8, right: MARGIN as i8, top: 12, bottom: 32 })
        .show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(1000.0));
            add(ui);
        });
}

fn meta_line(parts: &[Option<String>]) -> String {
    parts.iter().flatten().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("  ·  ")
}

fn runtime(min: Option<u32>) -> Option<String> {
    min.map(|m| if m >= 60 { format!("{}h {:02}m", m / 60, m % 60) } else { format!("{m} min") })
}

fn rating(r: Option<f64>) -> Option<String> {
    r.map(|r| format!("{r:.1} / 10"))
}

fn fmt_size(bytes: i64) -> String {
    let b = bytes as f64;
    if b >= 1e9 { format!("{:.1} GB", b / 1e9) } else { format!("{:.0} MB", b / 1e6) }
}

/// Match status line plus the "Fix match…" button.
fn match_note(ui: &mut egui::Ui, state: &str, tmdb_id: Option<u32>, action: &mut Option<Action>, fix: impl FnOnce() -> Action) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        let (note, button) = match (state, tmdb_id) {
            ("failed", _) => ("Not found on TMDB.".to_owned(), "Identify…"),
            ("unmatched", _) => ("Metadata not fetched yet — it will be on the next sync.".to_owned(), "Identify…"),
            ("manual", Some(id)) => (format!("tmdb:{id} · matched by hand"), "Fix match…"),
            (_, Some(id)) => (format!("tmdb:{id}"), "Fix match…"),
            _ => (String::new(), "Fix match…"),
        };
        if ui.button(button).on_hover_text("Search TMDB and pick the right entry").clicked() {
            *action = Some(fix());
        }
        ui.label(RichText::new(note).weak().small());
    });
}

fn files_section(ui: &mut egui::Ui, files: &[FileRow], action: &mut Option<Action>) {
    ui.add_space(18.0);
    ui.label(RichText::new(if files.len() == 1 { "File" } else { "Versions" }).strong());
    for f in files {
        ui.horizontal(|ui| {
            if files.len() > 1 && ui.small_button("Play").clicked() {
                *action = Some(Action::Play { file_id: f.id, from_start: false });
            }
            ui.label(RichText::new(fmt_size(f.size)).weak().monospace());
            ui.add(egui::Label::new(RichText::new(&f.path).monospace().small()).truncate())
                .on_hover_text(&f.path);
        });
    }
}

fn movie_page(ui: &mut egui::Ui, art: &mut Art, d: &MovieDetail, action: &mut Option<Action>) {
    ScrollArea::vertical().id_salt(("movie", d.id)).auto_shrink([false, false]).show(ui, |ui| {
        let meta = meta_line(&[d.year.map(|y| y.to_string()), runtime(d.runtime_min), d.genres.clone(), rating(d.rating)]);
        hero(ui, art, d.fanart_cache.as_deref(), d.poster_cache.as_deref(), &d.title, &meta);
        body(ui, |ui| {
            play_controls(ui, d.files.first().map(|f| f.id), "", d.watch.as_ref(), WatchTarget::Movie(d.id), action);
            ui.add_space(14.0);
            if let Some(o) = &d.original_title {
                ui.label(RichText::new(o).weak());
            }
            if let Some(t) = &d.tagline {
                ui.label(RichText::new(t).italics().size(16.0));
                ui.add_space(6.0);
            }
            if let Some(o) = &d.overview {
                ui.label(RichText::new(o).size(15.0));
            }
            files_section(ui, &d.files, action);
            match_note(ui, &d.match_state, d.tmdb_id, action, || Action::Fix {
                shows: false,
                id: d.id,
                title: d.title.clone(),
                year: d.year,
                current: d.tmdb_id,
            });
        });
    });
}

/// First unwatched episode, specials last (seasons are already ordered that way).
fn next_up(d: &ShowDetail) -> Option<(u32, &EpisodeDetail)> {
    d.seasons
        .iter()
        .flat_map(|s| s.episodes.iter().map(move |e| (s.number, e)))
        .find(|(_, e)| !e.watch.as_ref().is_some_and(|w| w.watched))
}

fn show_page(ui: &mut egui::Ui, art: &mut Art, d: &ShowDetail, season: &mut usize, action: &mut Option<Action>) {
    ScrollArea::vertical().id_salt(("show", d.id)).auto_shrink([false, false]).show(ui, |ui| {
        let meta = meta_line(&[
            d.year.map(|y| y.to_string()),
            d.status.clone(),
            d.genres.clone(),
            rating(d.rating),
        ]);
        hero(ui, art, d.fanart_cache.as_deref(), d.poster_cache.as_deref(), &d.title, &meta);
        body(ui, |ui| {
            if let Some((s, e)) = next_up(d) {
                let label = format!("S{s:02}E{:02} ", e.number);
                play_controls(
                    ui,
                    e.files.first().map(|f| f.id),
                    &label,
                    e.watch.as_ref(),
                    WatchTarget::Episodes(vec![e.id]),
                    action,
                );
                ui.add_space(14.0);
            }
            if let Some(o) = &d.original_title {
                ui.label(RichText::new(o).weak());
            }
            if let Some(o) = &d.overview {
                ui.label(RichText::new(o).size(15.0));
            }
            match_note(ui, &d.match_state, d.tmdb_id, action, || Action::Fix {
                shows: true,
                id: d.id,
                title: d.title.clone(),
                year: d.year,
                current: d.tmdb_id,
            });
            if d.seasons.is_empty() {
                return;
            }

            ui.add_space(20.0);
            ui.horizontal_wrapped(|ui| {
                for (i, s) in d.seasons.iter().enumerate() {
                    let name = match (&s.title, s.number) {
                        (_, 0) => "Specials".to_owned(),
                        (Some(t), _) if !t.is_empty() => t.clone(),
                        _ => format!("Season {}", s.number),
                    };
                    if ui.selectable_label(*season == i, RichText::new(name).size(15.0)).clicked() {
                        *season = i;
                    }
                }
            });
            let s = &d.seasons[(*season).min(d.seasons.len() - 1)];
            if let Some(o) = s.overview.as_deref().filter(|o| !o.is_empty()) {
                ui.add_space(6.0);
                ui.label(RichText::new(o).weak());
            }
            ui.add_space(12.0);
            for e in &s.episodes {
                episode_row(ui, art, e, action);
                ui.add_space(10.0);
            }
        });
    });
}

fn episode_row(ui: &mut egui::Ui, art: &mut Art, e: &EpisodeDetail, action: &mut Option<Action>) {
    let still = vec2(192.0, 108.0);
    let watched = e.watch.as_ref().is_some_and(|w| w.watched);
    let resume = e.watch.as_ref().and_then(|w| w.resume_point());
    let file = e.files.first().map(|f| f.id);
    let row = ui.horizontal_top(|ui| {
        let (rect, still_resp) = ui.allocate_exact_size(still, Sense::click());
        // Only rows on screen request their still.
        if ui.is_rect_visible(rect) {
            match art.get(e.still_cache.as_deref(), STILL_WIDTHS, still.x) {
                Some(tex) => paint_cover(ui, &tex, rect, Color32::WHITE),
                None => {
                    ui.painter().rect_filled(rect, CornerRadius::same(RADIUS), ui.visuals().faint_bg_color.gamma_multiply(2.5));
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        format!("E{:02}", e.number),
                        FontId::proportional(18.0),
                        ui.visuals().weak_text_color(),
                    );
                }
            }
            if watched {
                paint_check(ui, pos2(rect.max.x - 14.0, rect.min.y + 14.0), 10.0);
            }
            if let Some(p) = e.watch.as_ref().and_then(|w| w.progress()) {
                paint_progress(ui, rect, p);
            }
            if still_resp.hovered() && file.is_some() {
                ui.painter().rect_filled(rect, RADIUS, Color32::from_black_alpha(110));
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, "Play", FontId::proportional(18.0), Color32::WHITE);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
        if let Some(file_id) = file
            && still_resp.clicked()
        {
            *action = Some(Action::Play { file_id, from_start: false });
        }
        ui.add_space(8.0);
        ui.vertical(|ui| {
            let title = e.title.clone().unwrap_or_else(|| format!("Episode {}", e.number));
            ui.label(RichText::new(format!("{}.  {title}", e.number)).strong().size(15.0));
            let resume_text = resume.map(|r| format!("resume at {}", format_time(r)));
            let mut meta = meta_line(&[e.air_date.clone(), runtime(e.runtime_min), resume_text]);
            if e.files.len() > 1 {
                meta = meta_line(&[Some(meta), Some(format!("{} versions", e.files.len()))]);
            }
            if !meta.is_empty() {
                ui.label(RichText::new(meta).weak().small());
            }
            if let Some(o) = &e.overview {
                ui.add(egui::Label::new(o.as_str()).wrap());
            }
        })
        .response
        .on_hover_text(e.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>().join("\n"));
    });
    // Right-click anywhere on the row.
    row.response.interact(Sense::click()).context_menu(|ui| {
        if let Some(file_id) = file {
            if ui.button(if resume.is_some() { "Resume" } else { "Play" }).clicked() {
                *action = Some(Action::Play { file_id, from_start: false });
            }
            if resume.is_some() && ui.button("Play from start").clicked() {
                *action = Some(Action::Play { file_id, from_start: true });
            }
        }
        if ui.button(if watched { "Mark unwatched" } else { "Mark watched" }).clicked() {
            *action = Some(Action::SetWatched { target: WatchTarget::Episodes(vec![e.id]), watched: !watched });
        }
    });
}
