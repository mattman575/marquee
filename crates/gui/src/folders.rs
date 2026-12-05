//! "Library folders" dialog: list / remove the configured folders and add new
//! ones by browsing to them. The built-in browser needs no extra dependencies
//! and works on any compositor; if zenity or kdialog is installed, the system
//! folder picker is offered as well.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use eframe::egui::{self, Color32, RichText, ScrollArea, vec2};
use marquee_core::config::{Library, LibraryKind};
use marquee_core::scanner::{is_excluded_dir, is_video};

pub enum FolderAction {
    Add(PathBuf, LibraryKind),
    Remove(PathBuf),
    Close,
}

pub struct FoldersDialog {
    /// Browser open (choosing a folder to add).
    browser: Option<Browser>,
    /// Remove clicked once; a second click confirms.
    confirm_remove: Option<PathBuf>,
    pub error: Option<String>,
    /// Waiting for an add/remove to be applied.
    pub busy: bool,
    native: Option<Receiver<Option<PathBuf>>>,
}

struct Browser {
    dir: PathBuf,
    input: String,
    subdirs: Vec<(String, PathBuf)>,
    videos: usize,
    show_hidden: bool,
    error: Option<String>,
    kind: LibraryKind,
}

impl Browser {
    fn new(dir: PathBuf) -> Self {
        let mut b = Browser {
            dir: PathBuf::new(),
            input: String::new(),
            subdirs: Vec::new(),
            videos: 0,
            show_hidden: false,
            error: None,
            kind: LibraryKind::Mixed,
        };
        b.go(dir);
        b
    }

    /// List `dir` (one read_dir; only on navigation).
    fn go(&mut self, dir: PathBuf) {
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                let mut subdirs = Vec::new();
                let mut videos = 0;
                for e in entries.flatten() {
                    let path = e.path();
                    // metadata() follows symlinks: a linked folder is listed as a folder.
                    let is_dir = std::fs::metadata(&path).is_ok_and(|m| m.is_dir());
                    let name = e.file_name().to_string_lossy().into_owned();
                    if is_dir {
                        if self.show_hidden || !name.starts_with('.') {
                            subdirs.push((name, path));
                        }
                    } else if is_video(&path) {
                        videos += 1;
                    }
                }
                subdirs.sort_by_key(|(n, _)| n.to_lowercase());
                self.subdirs = subdirs;
                self.videos = videos;
                self.kind = LibraryKind::guess(&dir);
                self.input = dir.display().to_string();
                self.dir = dir;
                self.error = None;
            }
            Err(e) => self.error = Some(format!("{}: {e}", dir.display())),
        }
    }
}

/// Starting points shown as shortcuts (only those that exist).
fn places() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        out.push(("Home".to_owned(), home.clone()));
        for name in ["Videos", "Movies", "Media"] {
            out.push((name.to_owned(), home.join(name)));
        }
    }
    let user = std::env::var("USER").unwrap_or_default();
    out.push(("/mnt".into(), PathBuf::from("/mnt")));
    out.push(("/media".into(), PathBuf::from("/media")));
    out.push(("Removable".into(), PathBuf::from(format!("/run/media/{user}"))));
    out.retain(|(_, p)| p.is_dir());
    out
}

/// zenity / kdialog, if installed.
fn native_picker() -> Option<&'static str> {
    let path = std::env::var_os("PATH")?;
    ["zenity", "kdialog"].into_iter().find(|bin| std::env::split_paths(&path).any(|d| d.join(bin).is_file()))
}

fn start_native(bin: &'static str, from: &Path, ctx: egui::Context) -> Receiver<Option<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    let from = from.display().to_string();
    std::thread::spawn(move || {
        let mut cmd = std::process::Command::new(bin);
        if bin == "zenity" {
            cmd.args([
                "--file-selection",
                "--directory",
                "--title=Choose a media folder",
                &format!("--filename={from}/"),
            ]);
        } else {
            cmd.args(["--getexistingdirectory", &from, "--title", "Choose a media folder"]);
        }
        let chosen = cmd
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let _ = tx.send(chosen);
        ctx.request_repaint();
    });
    rx
}

impl FoldersDialog {
    /// `browse`: open straight into the folder browser (first run).
    pub fn new(browse: bool) -> Self {
        let start = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        FoldersDialog {
            browser: browse.then(|| Browser::new(start)),
            confirm_remove: None,
            error: None,
            busy: false,
            native: None,
        }
    }

    /// Open the browser at `dir` (screenshot mode).
    pub fn browse_to(&mut self, dir: PathBuf) {
        self.browser = Some(Browser::new(dir));
    }

    /// The folder and kind the browser would add (screenshot mode).
    pub fn browsing(&self) -> Option<(PathBuf, LibraryKind)> {
        self.browser.as_ref().map(|b| (b.dir.clone(), b.kind))
    }

    /// An add/remove was applied (`libraries` changed): back to the list.
    pub fn applied(&mut self) {
        if self.busy {
            self.busy = false;
            self.browser = None;
            self.confirm_remove = None;
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, libraries: &[Library]) -> Option<FolderAction> {
        let mut action = None;
        if let Some(rx) = &self.native
            && let Ok(chosen) = rx.try_recv()
        {
            self.native = None;
            if let Some(dir) = chosen {
                self.browser.get_or_insert_with(|| Browser::new(dir.clone())).go(dir);
            }
        }
        let modal = egui::Modal::new(egui::Id::unique("library-folders")).show(ctx, |ui| {
            ui.set_width(620.0_f32.min(ctx.content_rect().width() - 80.0));
            match &mut self.browser {
                None => action = list(ui, libraries, &mut self.confirm_remove, &mut self.browser, self.busy),
                Some(b) => {
                    action = browse(ui, b, &mut self.native, self.busy);
                    if matches!(action, Some(FolderAction::Close)) && !libraries.is_empty() {
                        // "Cancel" in the browser goes back to the list.
                        self.browser = None;
                        action = None;
                    }
                }
            }
            if let Some(e) = &self.error {
                ui.add_space(6.0);
                ui.colored_label(Color32::from_rgb(230, 120, 110), e);
            }
        });
        if modal.should_close() && action.is_none() && !self.busy && self.native.is_none() {
            action = Some(FolderAction::Close);
        }
        if matches!(action, Some(FolderAction::Add(..) | FolderAction::Remove(_))) {
            self.busy = true;
            self.error = None;
        }
        action
    }
}

fn list(
    ui: &mut egui::Ui,
    libraries: &[Library],
    confirm: &mut Option<PathBuf>,
    browser: &mut Option<Browser>,
    busy: bool,
) -> Option<FolderAction> {
    let mut action = None;
    ui.label(RichText::new("Library folders").size(18.0).strong());
    ui.label(
        RichText::new("marquee scans these folders (and everything inside them) and watches them for changes.").weak(),
    );
    ui.add_space(10.0);
    if libraries.is_empty() {
        ui.label("No folders yet.");
    }
    for lib in libraries {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width(ui.available_width() - 150.0);
                ui.label(RichText::new(lib.path.display().to_string()).strong());
                ui.label(RichText::new(lib.kind.label()).weak().small());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let confirming = confirm.as_ref() == Some(&lib.path);
                let text = if confirming { "Really remove?" } else { "Remove" };
                let btn = ui.add_enabled(!busy, egui::Button::new(text)).on_hover_text(
                    "Its movies and shows disappear from the library; watch progress is kept if you add the folder back.",
                );
                if btn.clicked() {
                    if confirming {
                        action = Some(FolderAction::Remove(lib.path.clone()));
                    } else {
                        *confirm = Some(lib.path.clone());
                    }
                }
            });
        });
        ui.separator();
    }
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui.add_enabled(!busy, egui::Button::new(RichText::new("Add folder…").strong())).clicked() {
            let start = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
            *browser = Some(Browser::new(start));
        }
        if busy {
            ui.spinner();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Done").clicked() {
                action = Some(FolderAction::Close);
            }
        });
    });
    action
}

fn browse(
    ui: &mut egui::Ui,
    b: &mut Browser,
    native: &mut Option<Receiver<Option<PathBuf>>>,
    busy: bool,
) -> Option<FolderAction> {
    let mut action = None;
    let mut go: Option<PathBuf> = None;
    ui.label(RichText::new("Choose your media folder").size(18.0).strong());
    ui.label(RichText::new("Pick the folder that holds your movies and/or shows; subfolders are included.").weak());
    ui.add_space(8.0);

    // Places
    ui.horizontal_wrapped(|ui| {
        for (name, path) in places() {
            if ui.selectable_label(b.dir == path, name).clicked() {
                go = Some(path);
            }
        }
        if let Some(bin) = native_picker() {
            let label = if native.is_some() { "Waiting for system dialog…" } else { "System dialog…" };
            if ui.add_enabled(native.is_none(), egui::Button::new(label)).on_hover_text(format!("Use {bin}")).clicked()
            {
                *native = Some(start_native(bin, &b.dir, ui.ctx().clone()));
            }
        }
    });
    ui.add_space(6.0);

    // Path bar
    ui.horizontal(|ui| {
        let up = b.dir.parent().map(Path::to_path_buf);
        if ui.add_enabled(up.is_some(), egui::Button::new("Up")).clicked() {
            go = up;
        }
        let field = ui.add(egui::TextEdit::singleline(&mut b.input).desired_width(ui.available_width() - 40.0));
        if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            let typed = b.input.trim();
            let typed = match (typed.strip_prefix('~'), std::env::var_os("HOME")) {
                (Some(rest), Some(home)) => format!("{}{rest}", home.to_string_lossy()),
                _ => typed.to_owned(),
            };
            go = Some(PathBuf::from(typed));
        }
        if ui.button("Go").clicked() {
            go = Some(PathBuf::from(b.input.trim()));
        }
    });
    if let Some(e) = &b.error {
        ui.colored_label(Color32::from_rgb(230, 120, 110), e);
    }

    // Subfolders
    ui.add_space(4.0);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ScrollArea::vertical().max_height(300.0).auto_shrink([false, false]).show(ui, |ui| {
            if b.subdirs.is_empty() {
                ui.label(RichText::new("No subfolders").weak());
            }
            for (name, path) in &b.subdirs {
                let excluded = is_excluded_dir(std::ffi::OsStr::new(name));
                let text =
                    if excluded { RichText::new(format!("{name}/")).weak() } else { RichText::new(format!("{name}/")) };
                let r = ui.add(egui::Button::new(text).frame(false).min_size(vec2(ui.available_width(), 22.0)));
                if r.clicked() {
                    go = Some(path.clone());
                }
            }
        });
    });
    ui.horizontal(|ui| {
        let summary = match (b.subdirs.len(), b.videos) {
            (d, 0) => format!("{d} folders"),
            (d, v) => format!("{d} folders, {v} video files here"),
        };
        ui.label(RichText::new(summary).weak().small());
        if ui.checkbox(&mut b.show_hidden, "Show hidden").changed() {
            go = Some(b.dir.clone());
        }
    });
    ui.add_space(8.0);

    // Choose
    ui.horizontal(|ui| {
        ui.label("Contains:");
        egui::ComboBox::from_id_salt("library-kind").selected_text(b.kind.label()).show_ui(ui, |ui| {
            for k in LibraryKind::ALL {
                ui.selectable_value(&mut b.kind, k, k.label());
            }
        });
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let name = b.dir.file_name().map_or_else(|| b.dir.display().to_string(), |n| n.to_string_lossy().into_owned());
        let use_it = egui::Button::new(RichText::new(format!("Use \"{name}\"")).strong().color(Color32::WHITE))
            .fill(ui.visuals().selection.bg_fill);
        if ui.add_enabled(!busy, use_it).clicked() {
            action = Some(FolderAction::Add(b.dir.clone(), b.kind));
        }
        if busy {
            ui.spinner();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked() {
                action = Some(FolderAction::Close);
            }
        });
    });

    if let Some(dir) = go {
        b.go(dir);
    }
    action
}
