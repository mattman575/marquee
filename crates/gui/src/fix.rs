//! "Fix match" dialog: search TMDB for the right movie/show and re-match.
//! Results are plain text (title, year, original title, overview) — no remote
//! thumbnails, so nothing is downloaded until a match is chosen.

use eframe::egui::{self, Color32, Key, RichText, ScrollArea, vec2};
use marquee_meta::Hit;

pub struct FixDialog {
    pub shows: bool,
    pub id: i64,
    title: String,
    current: Option<u32>,
    query: String,
    year: String,
    /// Id of the latest search; older replies are ignored.
    pub seq: u64,
    pub state: FixState,
    focus: bool,
}

pub enum FixState {
    Searching,
    Results(Vec<Hit>),
    Failed(String),
    Applying(String),
}

pub enum FixAction {
    Search { shows: bool, query: String, year: Option<u16>, seq: u64 },
    Apply { shows: bool, id: i64, tmdb_id: u32, title: String },
    Close,
}

impl FixDialog {
    /// Opens with a search for the item's current title/year already running
    /// (the caller sends the returned action).
    pub fn open(
        shows: bool,
        id: i64,
        title: &str,
        year: Option<u16>,
        current: Option<u32>,
        seq: u64,
    ) -> (Self, FixAction) {
        let d = FixDialog {
            shows,
            id,
            title: title.to_owned(),
            current,
            query: title.to_owned(),
            year: year.map(|y| y.to_string()).unwrap_or_default(),
            seq,
            state: FixState::Searching,
            focus: true,
        };
        let search = FixAction::Search { shows, query: d.query.clone(), year, seq };
        (d, search)
    }

    pub fn results(&mut self, seq: u64, result: Result<Vec<Hit>, String>) {
        if seq == self.seq && matches!(self.state, FixState::Searching) {
            self.state = match result {
                Ok(hits) => FixState::Results(hits),
                Err(e) => FixState::Failed(e),
            };
        }
    }

    pub fn failed(&mut self, error: String) {
        self.state = FixState::Failed(error);
    }

    pub fn show(&mut self, ctx: &egui::Context, next_seq: &mut u64) -> Option<FixAction> {
        let mut action = None;
        let busy = matches!(self.state, FixState::Applying(_));
        let modal = egui::Modal::new(egui::Id::unique("fix-match")).show(ctx, |ui| {
            ui.set_width(560.0_f32.min(ctx.content_rect().width() - 80.0));
            let kind = if self.shows { "show" } else { "movie" };
            ui.label(RichText::new(format!("Fix match: {}", self.title)).size(18.0).strong());
            let current = match self.current {
                Some(id) => format!("Currently tmdb:{id}. "),
                None => "Not matched. ".into(),
            };
            ui.label(
                RichText::new(format!(
                    "{current}Search TMDB for the right {kind}, or paste its themoviedb.org link / tmdb:ID."
                ))
                .weak(),
            );
            ui.add_space(8.0);

            let mut submit = false;
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal(|ui| {
                    let q = ui.add(egui::TextEdit::singleline(&mut self.query).hint_text("Title").desired_width(330.0));
                    if std::mem::take(&mut self.focus) {
                        q.request_focus();
                    }
                    let y = ui.add(egui::TextEdit::singleline(&mut self.year).hint_text("Year").desired_width(60.0));
                    let enter = ui.input(|i| i.key_pressed(Key::Enter));
                    submit = (q.lost_focus() || y.lost_focus()) && enter;
                    submit |= ui.button("Search").clicked();
                });
            });
            if submit && !self.query.trim().is_empty() {
                *next_seq += 1;
                self.seq = *next_seq;
                self.state = FixState::Searching;
                let year = self.year.trim().parse().ok();
                action = Some(FixAction::Search {
                    shows: self.shows,
                    query: self.query.trim().to_owned(),
                    year,
                    seq: self.seq,
                });
            }
            ui.add_space(8.0);

            match &self.state {
                FixState::Searching => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Searching TMDB…");
                    });
                }
                FixState::Applying(what) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Fetching metadata and artwork for {what}…"));
                    });
                }
                FixState::Failed(e) => {
                    ui.colored_label(Color32::from_rgb(230, 120, 110), e);
                }
                FixState::Results(hits) if hits.is_empty() => {
                    ui.label(RichText::new("No results. Try another title, or leave the year empty.").weak());
                }
                FixState::Results(hits) => {
                    let mut chosen = None;
                    ScrollArea::vertical().max_height(380.0).auto_shrink([false, true]).show(ui, |ui| {
                        for h in hits {
                            if hit_row(ui, h, self.current == Some(h.tmdb_id)) {
                                chosen = Some(h);
                            }
                            ui.separator();
                        }
                    });
                    if let Some(h) = chosen {
                        let label = match h.year {
                            Some(y) => format!("{} ({y})", h.title),
                            None => h.title.clone(),
                        };
                        action =
                            Some(FixAction::Apply { shows: self.shows, id: self.id, tmdb_id: h.tmdb_id, title: label });
                    }
                }
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked() {
                    action = Some(FixAction::Close);
                }
            });
        });
        if let Some(FixAction::Apply { title, .. }) = &action {
            self.state = FixState::Applying(title.clone());
        }
        if modal.should_close() && !busy && action.is_none() {
            action = Some(FixAction::Close);
        }
        action
    }
}

/// One candidate; returns true when "Use this" is clicked.
fn hit_row(ui: &mut egui::Ui, h: &Hit, current: bool) -> bool {
    let mut clicked = false;
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(ui.available_width() - 100.0);
            let year = h.year.map(|y| format!("  ({y})")).unwrap_or_default();
            ui.label(RichText::new(format!("{}{year}", h.title)).strong());
            let mut sub = format!("tmdb:{}", h.tmdb_id);
            if let Some(o) = &h.original_title {
                sub = format!("{o}  ·  {sub}");
            }
            ui.label(RichText::new(sub).weak().small());
            if let Some(o) = &h.overview {
                let short: String = o.chars().take(220).collect();
                let more = if o.chars().count() > 220 { "…" } else { "" };
                ui.add(egui::Label::new(RichText::new(format!("{short}{more}")).size(13.0)).wrap());
            }
        });
        ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
            let text = if current { "Current" } else { "Use this" };
            clicked = ui.add_enabled(!current, egui::Button::new(text).min_size(vec2(84.0, 28.0))).clicked();
        });
    });
    clicked
}
