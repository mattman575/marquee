//! The UI: a poster grid per tab and a detail page. Pure presentation — every
//! byte of data arrives from `backend` or `images` over channels.

use std::path::PathBuf;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Key as KeyCode, Layout, Mesh, PointerButton, Rect, RichText,
    ScrollArea, Sense, Stroke, StrokeKind, TextureHandle, UiBuilder, Vec2, pos2, vec2,
};
use marquee_core::db::watch::WatchTarget;
use marquee_core::images::{FANART_WIDTHS, POSTER_WIDTHS, STILL_WIDTHS, best_width};
use marquee_core::model::{EpisodeDetail, FileRow, MovieDetail, PlaylistDetail, PlaylistRow, ShowDetail, WatchState};
use marquee_core::player::format_time;
use marquee_core::quality;

use crate::backend::{Backend, FromBackend, Library, Overrides, PlayerSetup, SyncJob, ToReader};
use crate::browse::{self, Browse, Filter, Sort};
use crate::fix::{FixAction, FixDialog};
use crate::folders::{FolderAction, FoldersDialog};
use crate::images::{ImageLoader, Key, TextureCache};
use crate::player::{Embedded, GetProcFn};
use crate::player_ui::{self, PlayerUi};
use crate::settings::{Section, SettingsAction, SettingsDialog};
use crate::shots::{Shots, Step};
use marquee_core::config::Library as LibraryFolder;
use marquee_core::config::PlayerMode;
use marquee_core::player::PlayRequest;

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
    Playlists,
}

enum View {
    Grid,
    Movie { id: i64, detail: Loading<MovieDetail> },
    Show { id: i64, detail: Loading<ShowDetail>, season: usize },
    Playlist { id: i64, detail: Loading<PlaylistDetail> },
}

/// Something a page asked for; carried out after drawing.
enum Action {
    Play {
        file_id: i64,
        from_start: bool,
    },
    SetWatched {
        target: WatchTarget,
        watched: bool,
    },
    Fix {
        shows: bool,
        id: i64,
        title: String,
        year: Option<u16>,
        current: Option<u32>,
    },
    Favorite {
        show: bool,
        id: i64,
        favorite: bool,
    },
    /// Playlist edits and other plain backend requests.
    Send(ToReader),
    /// Ask for a name, then create a playlist (with this movie in it).
    NewPlaylist {
        movie: Option<i64>,
    },
    RenamePlaylist {
        id: i64,
        name: String,
    },
    DeletePlaylist {
        id: i64,
        name: String,
    },
    OpenMovie(i64),
    OpenPlaylist(i64),
    /// Play these files one after another (each only if the one before was finished).
    PlayAll(Vec<i64>),
    /// Movies grid narrowed to a tag, or searched for a name.
    Browse {
        tag: Option<String>,
        query: Option<String>,
    },
}

/// Small name prompt for new / renamed playlists.
struct NameDialog {
    name: String,
    target: NameTarget,
}

enum NameTarget {
    New { movie: Option<i64> },
    Rename(i64),
}

/// Grid rows passing the current search/filter, cached until an input changes.
struct Visible {
    key: (Tab, Browse, u64),
    rows: Vec<usize>,
    genres: Vec<String>,
    ratings: Vec<String>,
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
    favorite: bool,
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
    browse: [Browse; 3],
    playlists: Vec<PlaylistRow>,
    name_dialog: Option<NameDialog>,
    /// Playlist waiting for "Delete?" to be confirmed: (id, name).
    confirm_delete: Option<(i64, String)>,
    /// "Play all": the file playing now, and the ones still to come.
    queue_current: Option<i64>,
    queue: Vec<i64>,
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
    /// Installed plugins (None until they've loaded).
    plugin_rows: Option<Vec<crate::plugins::PluginRow>>,
    settings: Option<SettingsDialog>,
    /// mpv options changed: recreate the built-in player before the next play.
    reset_player: bool,
    shots: Option<Shots>,
    /// Screenshot mode: scroll the detail page to this offset on the next frame.
    scroll_to: Option<f32>,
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
            playlists: Vec::new(),
            name_dialog: None,
            confirm_delete: None,
            queue_current: None,
            queue: Vec::new(),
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
            plugin_rows: None,
            settings: None,
            reset_player: false,
            shots: Shots::from_env(),
            scroll_to: None,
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
                FromBackend::Playlists(p) => self.playlists = p,
                FromBackend::Playlist(d) => {
                    if let View::Playlist { id, detail } = &mut self.view
                        && d.as_ref().is_none_or(|d| d.id == *id)
                    {
                        *detail = d.map_or(Loading::Missing, Loading::Ready);
                    }
                }
                FromBackend::PlaylistCreated(id) => {
                    if matches!(self.view, View::Grid) && self.tab == Tab::Playlists {
                        self.open_playlist(id);
                    }
                }
                FromBackend::QueueStopped => {
                    self.stop_queue();
                    self.status = "Playlist stopped: the last movie wasn't watched to the end".into();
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
                FromBackend::Plugins(rows) => self.plugin_rows = Some(rows),
                FromBackend::PluginMessage(msg) => self.status = msg,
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
                    self.continue_queue();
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
                            View::Grid | View::Playlist { .. } => false,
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
                    self.watching =
                        if dirs > 0 { format!("Watching {dirs} folders for changes") } else { String::new() };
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
        self.backend.send(ToReader::LoadPlaylists);
        match &self.view {
            View::Movie { id, .. } => self.backend.send(ToReader::Movie(*id)),
            View::Show { id, .. } => self.backend.send(ToReader::Show(*id)),
            View::Playlist { id, .. } => self.backend.send(ToReader::Playlist(*id)),
            View::Grid => {}
        }
    }

    /// After a playlist item ends: play the next one if this one was finished.
    fn continue_queue(&mut self) {
        let Some(after) = self.queue_current else { return };
        if self.queue.is_empty() {
            self.stop_queue();
            return;
        }
        let next = self.queue.remove(0);
        self.queue_current = Some(next);
        self.status = format!("Up next ({} left after this)…", self.queue.len());
        self.backend.send(ToReader::ContinueQueue { after, next });
    }

    fn stop_queue(&mut self) {
        self.queue.clear();
        self.queue_current = None;
    }

    fn open_playlist(&mut self, id: i64) {
        self.view = View::Playlist { id, detail: Loading::Pending };
        self.backend.send(ToReader::Playlist(id));
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::Play { file_id, from_start } => {
                if self.in_player || self.embedded_active() {
                    return;
                }
                self.stop_queue();
                self.status = "Starting playback…".into();
                self.backend.send(ToReader::Play { file_id, from_start });
            }
            Action::PlayAll(files) => {
                if self.in_player || self.embedded_active() {
                    return;
                }
                let Some((&first, rest)) = files.split_first() else {
                    self.status = "Nothing in this playlist can be played".into();
                    return;
                };
                self.queue = rest.to_vec();
                self.queue_current = Some(first);
                self.status = format!("Playing playlist ({} movies)…", files.len());
                self.backend.send(ToReader::Play { file_id: first, from_start: false });
            }
            Action::Favorite { show, id, favorite } => self.backend.send(ToReader::SetFavorite { show, id, favorite }),
            Action::Send(cmd) => self.backend.send(cmd),
            Action::NewPlaylist { movie } => {
                self.name_dialog = Some(NameDialog { name: String::new(), target: NameTarget::New { movie } });
            }
            Action::RenamePlaylist { id, name } => {
                self.name_dialog = Some(NameDialog { name, target: NameTarget::Rename(id) });
            }
            Action::DeletePlaylist { id, name } => self.confirm_delete = Some((id, name)),
            Action::OpenMovie(id) => self.open_movie(id),
            Action::OpenPlaylist(id) => self.open_playlist(id),
            Action::Browse { tag, query } => {
                self.tab = Tab::Movies;
                self.view = View::Grid;
                let sort = self.browse[0].sort;
                self.browse[0] = Browse { tag, query: query.unwrap_or_default(), sort, ..Default::default() };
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
                Some(gpa) => Embedded::new(
                    ctx,
                    std::sync::Arc::clone(gpa),
                    setup.db_path.clone(),
                    &setup.mpv_args,
                    setup.hooks.clone(),
                ),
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
            FixAction::Search { shows, query, year, seq } => {
                self.backend.send(ToReader::Search { shows, query, year, seq })
            }
            FixAction::Apply { shows, id, tmdb_id, title } => self.backend.fix(shows, id, tmdb_id, title),
            FixAction::Close => self.fix = None,
        }
    }

    fn tab_index(&self) -> usize {
        match self.tab {
            Tab::Movies => 0,
            Tab::Shows => 1,
            Tab::Playlists => 2,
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
        let (rows, genres, ratings) = match self.tab {
            Tab::Movies => {
                (browse::select(&lib.movies, b), browse::all_genres(&lib.movies), browse::all_ratings(&lib.movies))
            }
            Tab::Shows => (browse::select(&lib.shows, b), browse::all_genres(&lib.shows), Vec::new()),
            Tab::Playlists => (Vec::new(), Vec::new(), Vec::new()),
        };
        self.visible = Some(Visible { key, rows, genres, ratings });
    }

    fn open_movie(&mut self, id: i64) {
        self.view = View::Movie { id, detail: Loading::Pending };
        self.backend.send(ToReader::Movie(id));
    }

    fn open_show(&mut self, id: i64) {
        self.view = View::Show { id, detail: Loading::Pending, season: 0 };
        self.backend.send(ToReader::Show(id));
    }

    /// "Name this playlist" and "Delete playlist?" prompts.
    fn playlist_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(d) = &mut self.name_dialog {
            let mut close = false;
            let mut submit = false;
            egui::Modal::new(egui::Id::unique("playlist-name")).show(ctx, |ui| {
                ui.set_width(340.0);
                let title = match d.target {
                    NameTarget::New { .. } => "New playlist",
                    NameTarget::Rename(_) => "Rename playlist",
                };
                ui.label(RichText::new(title).size(18.0).strong());
                ui.add_space(8.0);
                let field =
                    ui.add(egui::TextEdit::singleline(&mut d.name).hint_text("Name").desired_width(f32::INFINITY));
                if !field.has_focus() && !field.lost_focus() {
                    field.request_focus();
                }
                submit = field.lost_focus() && ui.input(|i| i.key_pressed(KeyCode::Enter));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let ok = !d.name.trim().is_empty();
                    let label = if matches!(d.target, NameTarget::New { .. }) { "Create" } else { "Rename" };
                    submit |= ui.add_enabled(ok, egui::Button::new(label)).clicked();
                    submit &= ok;
                    close = ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(KeyCode::Escape));
                });
            });
            if submit {
                let name = d.name.trim().to_owned();
                match d.target {
                    NameTarget::New { movie } => {
                        self.status = match movie {
                            Some(_) => format!("Created playlist {name} and added the movie"),
                            None => format!("Created playlist {name}"),
                        };
                        self.backend.send(ToReader::CreatePlaylist { name, movie });
                        close = true;
                    }
                    NameTarget::Rename(id) => {
                        self.backend.send(ToReader::RenamePlaylist { id, name });
                        close = true;
                    }
                }
            }
            if close {
                self.name_dialog = None;
            }
        }
        if let Some((id, name)) = self.confirm_delete.clone() {
            let mut close = false;
            egui::Modal::new(egui::Id::unique("playlist-delete")).show(ctx, |ui| {
                ui.set_width(340.0);
                ui.label(RichText::new(format!("Delete “{name}”?")).size(18.0).strong());
                ui.label("The movies stay in your library.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let delete = egui::Button::new(RichText::new("Delete").color(Color32::WHITE))
                        .fill(Color32::from_rgb(180, 60, 60));
                    if ui.add(delete).clicked() {
                        self.backend.send(ToReader::DeletePlaylist(id));
                        if matches!(self.view, View::Playlist { id: open, .. } if open == id) {
                            self.view = View::Grid;
                        }
                        close = true;
                    }
                    close |= ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(KeyCode::Escape));
                });
            });
            if close {
                self.confirm_delete = None;
            }
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add_space(MARGIN - 8.0);
            if matches!(self.view, View::Grid) {
                ui.label(RichText::new("marquee").size(18.0).strong());
                ui.add_space(16.0);
                let (movies, shows) = self.library.as_ref().map_or((0, 0), |l| (l.movies.len(), l.shows.len()));
                ui.selectable_value(&mut self.tab, Tab::Movies, format!("Movies  {movies}"));
                ui.selectable_value(&mut self.tab, Tab::Shows, format!("Shows  {shows}"));
                ui.selectable_value(&mut self.tab, Tab::Playlists, format!("Playlists  {}", self.playlists.len()));
                ui.add_space(16.0);
                let i = self.tab_index();
                if self.tab != Tab::Playlists {
                    let search = ui.add(
                        egui::TextEdit::singleline(&mut self.browse[i].query)
                            .hint_text("Search titles, people  ( / )")
                            .desired_width(240.0),
                    );
                    if std::mem::take(&mut self.focus_search) {
                        search.request_focus();
                    }
                    if !self.browse[i].query.is_empty() && ui.small_button("x").on_hover_text("Clear search").clicked()
                    {
                        self.browse[i].query.clear();
                    }
                }
            } else if ui.button("‹  Back").clicked() {
                self.view = View::Grid;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(MARGIN - 8.0);
                let sync = ui.add_enabled(!self.syncing, egui::Button::new("Sync"));
                if ui.button("Settings").on_hover_text("All settings: folders, metadata, playback… (Ctrl+,)").clicked()
                {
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
                    Some(line) => ui.add(
                        egui::Label::new(RichText::new(line).color(ui.visuals().selection.stroke.color)).truncate(),
                    ),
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
            if let Some(a) =
                dialog.show(&ctx, self.libraries.as_deref().unwrap_or_default(), counts, self.plugin_rows.as_deref())
            {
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
        self.playlist_dialogs(&ctx);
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
            self.continue_queue();
        }
        if !self.in_player {
            let typing = ctx.memory(|m| m.focused().is_some());
            let back = ui.input(|i| i.key_pressed(KeyCode::Escape) || i.pointer.button_pressed(PointerButton::Extra1));
            if ui.input(|i| i.modifiers.command && i.key_pressed(KeyCode::Comma)) && self.settings.is_none() {
                self.open_settings(Section::Library);
            }
            let dialog_open = self.name_dialog.is_some() || self.confirm_delete.is_some();
            if self.fix.is_none() && self.folders.is_none() && self.settings.is_none() && !dialog_open && back {
                match self.view {
                    View::Grid => self.browse[self.tab_index()].query.clear(),
                    _ => self.view = View::Grid,
                }
            }
            let find = ui.input(|i| {
                (i.modifiers.command && i.key_pressed(KeyCode::F)) || (!typing && i.key_pressed(KeyCode::Slash))
            });
            if find && self.fix.is_none() {
                if self.tab == Tab::Playlists {
                    self.tab = Tab::Movies;
                }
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
                self.stop_queue(); // Back ends "Play all" too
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
                        View::Grid if self.tab == Tab::Playlists => {
                            if let Some(id) = playlists_grid(ui, &mut self.art, &self.playlists, &mut action) {
                                action = Some(Action::OpenPlaylist(id));
                            }
                        }
                        View::Grid => {
                            let tab_i = self.tab_index();
                            let total = if self.tab == Tab::Movies { library.movies.len() } else { library.shows.len() };
                            let empty: (Vec<usize>, Vec<String>) = Default::default();
                            let (rows, genres, ratings) = self
                                .visible
                                .as_ref()
                                .map_or((&empty.0, &empty.1, &empty.1), |v| (&v.rows, &v.genres, &v.ratings));
                            if total > 0 {
                                filter_bar(ui, &mut self.browse[tab_i], genres, ratings, rows.len(), total);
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
                                        sub: meta_line(&[m.year.map(|y| y.to_string()), m.certification.clone(), m.rt_score.map(|r| format!("RT {r}%"))]),
                                        poster: m.poster_cache.as_deref(),
                                        badge,
                                        favorite: m.favorite,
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
                                    Card { id: s.id, title: &s.title, sub, poster: s.poster_cache.as_deref(), badge, favorite: s.favorite }
                                }),
                                Tab::Playlists => None,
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
                            Loading::Ready(d) => movie_page(ui, &mut self.art, d, &self.playlists, self.scroll_to.take(), &mut action),
                            Loading::Pending => centered(ui, |ui| {
                                ui.spinner();
                            }),
                            Loading::Missing => centered(ui, |ui| {
                                ui.label("This item is no longer in the library.");
                            }),
                        },
                        View::Playlist { detail, .. } => match detail {
                            Loading::Ready(d) => playlist_page(ui, &mut self.art, d, &mut action),
                            Loading::Pending => centered(ui, |ui| {
                                ui.spinner();
                            }),
                            Loading::Missing => centered(ui, |ui| {
                                ui.label("This playlist was deleted.");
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
                        Some((Tab::Playlists, id)) => self.open_playlist(id),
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
            let fix_ready = self.fix.as_ref().is_none_or(|f| {
                !matches!(f.state, crate::fix::FixState::Searching | crate::fix::FixState::Applying(_))
            });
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
            let folders_ready =
                self.folders.as_ref().is_none_or(|d| !d.busy) && self.settings.as_ref().is_none_or(|d| !d.is_saving());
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
                Some(Step::Scroll(y)) => self.scroll_to = Some(y),
                Some(Step::PlaylistsGrid) => {
                    self.view = View::Grid;
                    self.tab = Tab::Playlists;
                }
                Some(Step::OpenFirstPlaylist) => {
                    if let Some(id) = self.playlists.first().map(|p| p.id) {
                        self.open_playlist(id);
                    }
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
                        let a = Action::Fix {
                            shows: false,
                            id: m.id,
                            title: m.title.clone(),
                            year: m.year,
                            current: m.tmdb_id,
                        };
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
        View::Playlist { detail, .. } => Some(!matches!(detail, Loading::Pending)),
    }
}

// ---------------------------------------------------------------- grid

/// Filter / genre / sort controls above the grid.
fn filter_bar(ui: &mut egui::Ui, b: &mut Browse, genres: &[String], ratings: &[String], shown: usize, total: usize) {
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(MARGIN);
        for f in Filter::ALL {
            ui.selectable_value(&mut b.filter, f, f.label());
        }
        ui.add_space(12.0);
        if !genres.is_empty() {
            egui::ComboBox::from_id_salt("genre").selected_text(b.genre.as_deref().unwrap_or("All genres")).show_ui(
                ui,
                |ui| {
                    ui.selectable_value(&mut b.genre, None, "All genres");
                    for g in genres {
                        ui.selectable_value(&mut b.genre, Some(g.clone()), g);
                    }
                },
            );
        }
        if !ratings.is_empty() {
            egui::ComboBox::from_id_salt("rated")
                .selected_text(b.rated.as_deref().map_or("All ratings".to_owned(), |r| format!("Rated {r}")))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut b.rated, None, "All ratings");
                    for r in ratings {
                        ui.selectable_value(&mut b.rated, Some(r.clone()), r);
                    }
                });
        }
        egui::ComboBox::from_id_salt("sort").selected_text(format!("Sort: {}", b.sort.label())).show_ui(ui, |ui| {
            for s in Sort::ALL {
                ui.selectable_value(&mut b.sort, s, s.label());
            }
        });
        if let Some(t) = b.tag.clone()
            && ui.button(format!("Tag: {t}   x")).on_hover_text("Stop filtering by this tag").clicked()
        {
            b.tag = None;
        }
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
    if c.favorite {
        paint_heart(ui, pos2(poster_rect.min.x + 16.0, poster_rect.min.y + 16.0), 11.0);
    }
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

const HEART_RED: Color32 = Color32::from_rgb(235, 70, 90);

/// Favorite marker on a poster: a heart on a dark disc.
fn paint_heart(ui: &egui::Ui, center: egui::Pos2, r: f32) {
    ui.painter().circle_filled(center, r, Color32::from_black_alpha(150));
    heart_shape(ui.painter(), center, r * 0.62, HEART_RED);
}

/// A heart `s` wide either side of `center`, drawn as two circles and a
/// triangle (the default fonts have no heart glyph).
fn heart_shape(painter: &egui::Painter, center: egui::Pos2, s: f32, color: Color32) {
    let lobe = s * 0.5;
    let top = center.y - s * 0.25;
    painter.circle_filled(pos2(center.x - lobe * 0.95, top), lobe, color);
    painter.circle_filled(pos2(center.x + lobe * 0.95, top), lobe, color);
    painter.add(egui::Shape::convex_polygon(
        vec![
            pos2(center.x - s * 0.98, top + lobe * 0.35),
            pos2(center.x + s * 0.98, top + lobe * 0.35),
            pos2(center.x, center.y + s * 0.85),
        ],
        color,
        Stroke::NONE,
    ));
}

fn paint_check(ui: &egui::Ui, center: egui::Pos2, r: f32) {
    let painter = ui.painter();
    painter.circle_filled(center, r, accent(ui));
    let stroke = Stroke::new(2.2, Color32::WHITE);
    let (a, b, c) =
        (center + vec2(-r * 0.45, 0.0), center + vec2(-r * 0.12, r * 0.35), center + vec2(r * 0.48, -r * 0.35));
    painter.line_segment([a, b], stroke);
    painter.line_segment([b, c], stroke);
}

fn paint_progress(ui: &egui::Ui, rect: Rect, progress: f32) {
    let bar = Rect::from_min_max(pos2(rect.min.x, rect.max.y - 5.0), rect.max);
    ui.painter().rect_filled(
        bar,
        CornerRadius { nw: 0, ne: 0, sw: RADIUS, se: RADIUS },
        Color32::from_black_alpha(170),
    );
    let fill = Rect::from_min_max(bar.min, pos2(bar.min.x + bar.width() * progress.clamp(0.0, 1.0), bar.max.y));
    ui.painter().rect_filled(fill, CornerRadius { nw: 0, ne: 0, sw: RADIUS, se: 0 }, accent(ui));
}

/// Primary + secondary play buttons and the watched toggle.
fn play_controls(
    ui: &mut egui::Ui,
    file_id: Option<i64>,
    label: &str,
    watch: Option<&WatchState>,
    target: WatchTarget,
    action: &mut Option<Action>,
) {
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
    egui::Frame::NONE.inner_margin(egui::Margin { left: MARGIN as i8, right: MARGIN as i8, top: 12, bottom: 32 }).show(
        ui,
        |ui| {
            ui.set_max_width(ui.available_width().min(1000.0));
            add(ui);
        },
    );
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
fn match_note(
    ui: &mut egui::Ui,
    state: &str,
    tmdb_id: Option<u32>,
    action: &mut Option<Action>,
    fix: impl FnOnce() -> Action,
) {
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
            if files.len() > 1 {
                let q = quality::describe(&f.path, f.media.as_ref());
                if let Some(r) = &q.resolution {
                    ui.label(RichText::new(r).strong()).on_hover_text(q.summary());
                }
            }
            ui.add(egui::Label::new(RichText::new(&f.path).monospace().small()).truncate()).on_hover_text(&f.path);
        });
    }
}

fn movie_page(
    ui: &mut egui::Ui,
    art: &mut Art,
    d: &MovieDetail,
    playlists: &[PlaylistRow],
    scroll_to: Option<f32>,
    action: &mut Option<Action>,
) {
    let mut area = ScrollArea::vertical().id_salt(("movie", d.id)).auto_shrink([false, false]);
    if let Some(y) = scroll_to {
        area = area.vertical_scroll_offset(y);
    }
    area.show(ui, |ui| {
        let meta = meta_line(&[
            d.year.map(|y| y.to_string()),
            d.certification.clone(),
            runtime(d.runtime_min),
            d.genres.clone(),
        ]);
        hero(ui, art, d.fanart_cache.as_deref(), d.poster_cache.as_deref(), &d.title, &meta);
        body(ui, |ui| {
            play_controls(ui, d.files.first().map(|f| f.id), "", d.watch.as_ref(), WatchTarget::Movie(d.id), action);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                favorite_button(
                    ui,
                    d.favorite,
                    || Action::Favorite { show: false, id: d.id, favorite: !d.favorite },
                    action,
                );
                playlist_menu(ui, d, playlists, action);
            });
            scores(ui, d);
            ui.add_space(12.0);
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
            movie_facts(ui, d, action);
            cast_section(ui, d, action);
            tags_section(ui, d, action);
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

fn favorite_button(ui: &mut egui::Ui, favorite: bool, toggle: impl FnOnce() -> Action, action: &mut Option<Action>) {
    let (text, tip) =
        if favorite { ("Favorite", "Remove from favorites") } else { ("Add to favorites", "Mark as a favorite") };
    let mut label = RichText::new(format!("      {text}"));
    if favorite {
        label = label.color(HEART_RED);
    }
    let resp = ui.add(egui::Button::new(label).min_size(vec2(0.0, 30.0))).on_hover_text(tip);
    let color = if favorite { HEART_RED } else { ui.visuals().weak_text_color() };
    heart_shape(ui.painter(), pos2(resp.rect.min.x + 17.0, resp.rect.center().y), 7.0, color);
    if resp.clicked() {
        *action = Some(toggle());
    }
}

/// "Add to playlist" drop-down: tick to add/remove, or start a new playlist.
fn playlist_menu(ui: &mut egui::Ui, d: &MovieDetail, playlists: &[PlaylistRow], action: &mut Option<Action>) {
    let label = match d.playlists.len() {
        0 => "+  Add to playlist".to_owned(),
        1 => format!("In playlist: {}", d.playlists[0].1),
        n => format!("In {n} playlists"),
    };
    ui.menu_button(label, |ui| {
        for p in playlists {
            let mut inside = d.playlists.iter().any(|(id, _)| *id == p.id);
            if ui.checkbox(&mut inside, &p.name).clicked() {
                let cmd = if inside {
                    ToReader::AddToPlaylist { playlist: p.id, movie: d.id }
                } else {
                    ToReader::RemoveFromPlaylist { playlist: p.id, movie: d.id }
                };
                *action = Some(Action::Send(cmd));
            }
        }
        if !playlists.is_empty() {
            ui.separator();
        }
        if ui.button("New playlist…").clicked() {
            *action = Some(Action::NewPlaylist { movie: Some(d.id) });
            ui.close();
        }
        if !d.playlists.is_empty() {
            ui.separator();
            for (id, name) in &d.playlists {
                if ui.button(format!("Open “{name}”")).clicked() {
                    *action = Some(Action::OpenPlaylist(*id));
                    ui.close();
                }
            }
        }
    });
}

/// TMDB, Rotten Tomatoes, IMDb and Metacritic scores in one row.
fn scores(ui: &mut egui::Ui, d: &MovieDetail) {
    let mut any = false;
    let mut chip = |ui: &mut egui::Ui, value: String, source: &str, color: Color32, tip: &str| {
        any = true;
        ui.label(RichText::new(value).strong().size(16.0).color(color)).on_hover_text(tip);
        ui.label(RichText::new(source).weak());
        ui.add_space(14.0);
    };
    let row = ui.horizontal(|ui| {
        if let Some(r) = d.rt_score {
            let (word, color, tip) = if r >= 60 {
                ("Fresh", Color32::from_rgb(240, 90, 60), "Fresh: at least 60% of critics' reviews are positive")
            } else {
                ("Rotten", Color32::from_rgb(120, 190, 80), "Rotten: under 60% of critics' reviews are positive")
            };
            chip(ui, format!("{r}% {word}"), "Rotten Tomatoes", color, tip);
        }
        if let Some(r) = d.imdb_rating {
            chip(ui, format!("{r:.1}"), "IMDb", Color32::from_rgb(245, 197, 24), "IMDb user rating out of 10");
        }
        if let Some(m) = d.metascore {
            let color = match m {
                61.. => Color32::from_rgb(102, 204, 51),
                40..=60 => Color32::from_rgb(255, 204, 51),
                _ => Color32::from_rgb(255, 0, 0),
            };
            chip(ui, m.to_string(), "Metacritic", color, "Metascore: weighted average of critics' reviews");
        }
        if let Some(r) = d.rating {
            chip(ui, format!("{r:.1}"), "TMDB", Color32::from_rgb(1, 180, 228), "TMDB user rating out of 10");
        }
    });
    if any {
        row.response
            .on_hover_text("Rotten Tomatoes, IMDb and Metacritic scores need an OMDb key (Settings > Metadata)");
    } else {
        ui.add_space(-row.response.rect.height());
    }
}

/// Director / writers / studio / language / quality, as a two-column table.
fn movie_facts(ui: &mut egui::Ui, d: &MovieDetail, action: &mut Option<Action>) {
    let quality = d.files.first().map(|f| quality::describe(&f.path, f.media.as_ref())).filter(|q| !q.is_empty());
    ui.add_space(16.0);
    egui::Grid::new(("facts", d.id)).num_columns(2).spacing(vec2(18.0, 6.0)).show(ui, |ui| {
        let key = |ui: &mut egui::Ui, k: &str| {
            ui.label(RichText::new(k).weak());
        };
        let people = |ui: &mut egui::Ui, k: &str, v: &Option<String>, action: &mut Option<Action>| {
            let Some(v) = v else { return };
            key(ui, k);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for (i, name) in browse::list(Some(v)).enumerate() {
                    if i > 0 {
                        ui.label(", ");
                    }
                    if ui.link(name).on_hover_text(format!("Movies with {name}")).clicked() {
                        *action = Some(Action::Browse { tag: None, query: Some(name.to_owned()) });
                    }
                }
            });
            ui.end_row();
        };
        let plain = |ui: &mut egui::Ui, k: &str, v: Option<&str>| {
            let Some(v) = v.filter(|v| !v.is_empty()) else { return };
            key(ui, k);
            ui.add(egui::Label::new(v).wrap());
            ui.end_row();
        };
        let directors = d
            .directors
            .as_deref()
            .map(|_| if browse::list(d.directors.as_deref()).count() > 1 { "Directors" } else { "Director" });
        people(ui, directors.unwrap_or("Director"), &d.directors, action);
        people(ui, "Writers", &d.writers, action);
        plain(ui, "Studio", d.studios.as_deref());
        plain(ui, "Language", d.language.as_deref());
        plain(ui, "Released", d.release_date.as_deref());
        plain(ui, "Rated", d.certification.as_deref());
        plain(ui, "Quality", quality.as_ref().map(quality::Quality::summary).as_deref());
    });
}

fn cast_section(ui: &mut egui::Ui, d: &MovieDetail, action: &mut Option<Action>) {
    if d.cast.is_empty() {
        return;
    }
    ui.add_space(18.0);
    ui.label(RichText::new("Cast").strong());
    ui.add_space(4.0);
    // Two lists side by side (billing order runs down the left one first).
    let half = d.cast.len().div_ceil(2);
    ui.columns(2, |cols| {
        for (col, people) in cols.iter_mut().zip(d.cast.chunks(half)) {
            for c in people {
                col.horizontal(|ui| {
                    if ui.link(&c.name).on_hover_text(format!("Movies with {}", c.name)).clicked() {
                        *action = Some(Action::Browse { tag: None, query: Some(c.name.clone()) });
                    }
                    if let Some(ch) = &c.character {
                        ui.add(egui::Label::new(RichText::new(ch).weak()).truncate()).on_hover_text(ch);
                    }
                });
            }
        }
    });
}

fn tags_section(ui: &mut egui::Ui, d: &MovieDetail, action: &mut Option<Action>) {
    if d.keywords.is_none() {
        return;
    }
    ui.add_space(18.0);
    ui.label(RichText::new("Tags").strong());
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        for t in browse::list(d.keywords.as_deref()) {
            let chip = egui::Button::new(RichText::new(t).small()).corner_radius(10.0);
            if ui.add(chip).on_hover_text(format!("Movies tagged “{t}”")).clicked() {
                *action = Some(Action::Browse { tag: Some(t.to_owned()), query: None });
            }
        }
    });
}

// ---------------------------------------------------------------- playlists

/// Playlist cards (poster of the first movie) plus "New playlist". Returns a clicked id.
fn playlists_grid(
    ui: &mut egui::Ui,
    art: &mut Art,
    playlists: &[PlaylistRow],
    action: &mut Option<Action>,
) -> Option<i64> {
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(MARGIN);
        if ui.button("+  New playlist").clicked() {
            *action = Some(Action::NewPlaylist { movie: None });
        }
        if !playlists.is_empty() {
            ui.label(RichText::new("Add movies from a movie's page: “Add to playlist”.").weak());
        }
    });
    if playlists.is_empty() {
        centered(ui, |ui| {
            ui.label(RichText::new("No playlists yet").size(18.0));
            ui.label(RichText::new("Make one here, or from any movie's page with “Add to playlist”.").weak());
        });
        return None;
    }
    grid(ui, art, "playlists", playlists.len(), |i| {
        let p = &playlists[i];
        Card {
            id: p.id,
            title: &p.name,
            sub: if p.count == 1 { "1 movie".into() } else { format!("{} movies", p.count) },
            poster: p.posters.first().map(String::as_str),
            badge: Badge::None,
            favorite: false,
        }
    })
}

fn playlist_page(ui: &mut egui::Ui, art: &mut Art, d: &PlaylistDetail, action: &mut Option<Action>) {
    ScrollArea::vertical().id_salt(("playlist", d.id)).auto_shrink([false, false]).show(ui, |ui| {
        body(ui, |ui| {
            ui.add_space(12.0);
            ui.label(RichText::new(&d.name).size(30.0).strong());
            let minutes: u32 = d.items.iter().filter_map(|i| i.runtime_min).sum();
            let count = if d.items.len() == 1 { "1 movie".into() } else { format!("{} movies", d.items.len()) };
            ui.label(RichText::new(meta_line(&[Some(count), runtime(Some(minutes).filter(|&m| m > 0))])).weak());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let files: Vec<i64> = d.items.iter().filter(|i| !i.watched).filter_map(|i| i.file_id).collect();
                let all: Vec<i64> = d.items.iter().filter_map(|i| i.file_id).collect();
                let (text, list, tip) = if files.is_empty() || files.len() == all.len() {
                    ("Play all", all, "Play every movie in order")
                } else {
                    ("Play unwatched", files, "Play the movies you haven't watched yet, in order")
                };
                let play = egui::Button::new(RichText::new(text).size(16.0).strong().color(Color32::WHITE))
                    .fill(accent(ui))
                    .min_size(vec2(110.0, 34.0));
                if ui.add_enabled(!list.is_empty(), play).on_hover_text(tip).clicked() {
                    *action = Some(Action::PlayAll(list));
                }
                if ui.add(egui::Button::new("Rename…").min_size(vec2(0.0, 34.0))).clicked() {
                    *action = Some(Action::RenamePlaylist { id: d.id, name: d.name.clone() });
                }
                if ui.add(egui::Button::new("Delete…").min_size(vec2(0.0, 34.0))).clicked() {
                    *action = Some(Action::DeletePlaylist { id: d.id, name: d.name.clone() });
                }
            });
            ui.label(
                RichText::new(
                    "Each movie starts after the one before is watched to the end; stopping early ends the playlist.",
                )
                .weak()
                .small(),
            );
            ui.add_space(14.0);
            if d.items.is_empty() {
                ui.label(RichText::new("Empty. Open a movie and use “Add to playlist”.").weak());
            }
            let last = d.items.len().saturating_sub(1);
            for (i, item) in d.items.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{:>2}", i + 1)).weak().monospace());
                    let size = vec2(48.0, 72.0);
                    let (rect, poster) = ui.allocate_exact_size(size, Sense::click());
                    match art.get(item.poster_cache.as_deref(), POSTER_WIDTHS, size.x) {
                        Some(tex) => paint_cover(ui, &tex, rect, Color32::WHITE),
                        None => placeholder(ui, rect, ""),
                    }
                    if item.watched {
                        paint_check(ui, pos2(rect.max.x - 9.0, rect.min.y + 9.0), 7.0);
                    }
                    ui.vertical(|ui| {
                        ui.add_space(12.0);
                        let title = ui.add(
                            egui::Label::new(RichText::new(&item.title).strong().size(15.0)).sense(Sense::click()),
                        );
                        if title.clicked() || poster.clicked() {
                            *action = Some(Action::OpenMovie(item.movie_id));
                        }
                        if title.hovered() || poster.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        let missing = item.file_id.is_none().then(|| "file missing".to_owned());
                        ui.label(
                            RichText::new(meta_line(&[
                                item.year.map(|y| y.to_string()),
                                runtime(item.runtime_min),
                                missing,
                            ]))
                            .weak(),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mv = |to: usize| {
                            Action::Send(ToReader::MoveInPlaylist { playlist: d.id, movie: item.movie_id, to })
                        };
                        if ui.button("Remove").clicked() {
                            *action = Some(Action::Send(ToReader::RemoveFromPlaylist {
                                playlist: d.id,
                                movie: item.movie_id,
                            }));
                        }
                        if ui.add_enabled(i < last, egui::Button::new("Down")).on_hover_text("Move down").clicked() {
                            *action = Some(mv(i + 1));
                        }
                        if ui.add_enabled(i > 0, egui::Button::new("Up")).on_hover_text("Move up").clicked() {
                            *action = Some(mv(i - 1));
                        }
                        if let Some(file_id) = item.file_id
                            && ui.button("Play").clicked()
                        {
                            *action = Some(Action::Play { file_id, from_start: false });
                        }
                    });
                });
                ui.add_space(6.0);
            }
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
        let meta = meta_line(&[d.year.map(|y| y.to_string()), d.status.clone(), d.genres.clone(), rating(d.rating)]);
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
            favorite_button(
                ui,
                d.favorite,
                || Action::Favorite { show: true, id: d.id, favorite: !d.favorite },
                action,
            );
            ui.add_space(10.0);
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
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::same(RADIUS),
                        ui.visuals().faint_bg_color.gamma_multiply(2.5),
                    );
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
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "Play",
                    FontId::proportional(18.0),
                    Color32::WHITE,
                );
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
