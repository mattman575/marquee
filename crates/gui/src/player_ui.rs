//! The player screen: video filling the window, controls fading in on mouse
//! movement. Icons are painted (the default fonts lack media glyphs).
//!
//! Keys: Space/K pause · ←/→ −10/+10 s (Shift: ±60 s) · ↑/↓ volume · M mute ·
//! F or double-click fullscreen · S next subtitle · Esc leave fullscreen / stop.

use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Key, Layout, Mesh, Pos2, Rect, RichText, Sense, Stroke, Vec2,
    pos2, vec2,
};
use marquee_core::player::format_time;

use crate::player::{Embedded, PlayState};

const HIDE_AFTER: Duration = Duration::from_millis(2500);
const BAR_H: f32 = 116.0;
const TOP_H: f32 = 64.0;
const PAD: f32 = 28.0;

pub struct PlayerUi {
    last_activity: Instant,
    /// Seek-bar drag preview (seconds).
    preview: Option<f64>,
    /// Keep the controls visible (screenshot mode).
    pub pin_controls: bool,
    /// Last `sub-pos` sent to mpv (subtitles move up while the controls show).
    sub_pos: i32,
}

impl Default for PlayerUi {
    fn default() -> Self {
        PlayerUi { last_activity: Instant::now(), preview: None, pin_controls: false, sub_pos: 100 }
    }
}

impl PlayerUi {
    pub fn reset(&mut self) {
        self.last_activity = Instant::now();
        self.preview = None;
    }
}

fn fullscreen(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
}

fn toggle_fullscreen(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen(ctx)));
}

/// Draw the player. Returns true when the user asked to stop (Back / Esc).
pub fn show(ui: &mut egui::Ui, player: &Embedded, s: &mut PlayerUi) -> bool {
    let ctx = ui.ctx().clone();
    let rect = ui.max_rect();
    let st: PlayState = player.state().clone();
    let mut back = false;

    ui.painter().rect_filled(rect, 0, Color32::BLACK);
    player.paint(ui, rect);

    // ---- input
    let moved = ui.input(|i| i.pointer.delta() != Vec2::ZERO || i.pointer.any_down() || !i.keys_down.is_empty());
    if moved || s.pin_controls {
        s.last_activity = Instant::now();
    }
    let typing = ctx.memory(|m| m.focused().is_some());
    if !typing {
        let seek = |secs: f64| player.command(&["seek", &secs.to_string(), "relative"]);
        ui.input(|i| {
            let big = if i.modifiers.shift { 60.0 } else { 10.0 };
            if i.key_pressed(Key::Space) || i.key_pressed(Key::K) {
                player.command(&["cycle", "pause"]);
            }
            if i.key_pressed(Key::ArrowLeft) {
                seek(-big);
            }
            if i.key_pressed(Key::ArrowRight) {
                seek(big);
            }
            if i.key_pressed(Key::ArrowUp) {
                player.set("volume", &(st.volume + 5.0).min(130.0).to_string());
            }
            if i.key_pressed(Key::ArrowDown) {
                player.set("volume", &(st.volume - 5.0).max(0.0).to_string());
            }
            if i.key_pressed(Key::M) {
                player.command(&["cycle", "mute"]);
            }
            if i.key_pressed(Key::S) {
                player.command(&["cycle", "sub"]);
            }
            if i.key_pressed(Key::F) {
                toggle_fullscreen(&ctx);
            }
            if i.key_pressed(Key::Escape) {
                if fullscreen(&ctx) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                } else {
                    back = true;
                }
            }
        });
    }

    // Click: pause; double-click: fullscreen (its two clicks cancel out).
    let surface = ui.interact(rect, ui.scope_id().with("video-surface"), Sense::click());
    if surface.clicked() {
        player.command(&["cycle", "pause"]);
    }
    if surface.double_clicked() {
        toggle_fullscreen(&ctx);
    }

    // ---- overlays
    if let Some(e) = player.video_error() {
        centered_text(ui, rect, &format!("Video output failed: {e}"));
    } else if st.active && (!st.loaded || st.buffering) {
        let c = rect.center();
        ui.put(Rect::from_center_size(c, vec2(40.0, 40.0)), egui::Spinner::new().size(40.0));
    }

    let idle = s.last_activity.elapsed();
    let show_controls = s.pin_controls || st.paused || !st.loaded || idle < HIDE_AFTER || s.preview.is_some();
    // Keep subtitles clear of the control bar (sub-pos: % of the window, 100 = bottom).
    let sub_pos = if show_controls { (100.0 - BAR_H / rect.height().max(1.0) * 100.0).round() as i32 } else { 100 };
    if sub_pos != s.sub_pos {
        player.set("sub-pos", &sub_pos.to_string());
        s.sub_pos = sub_pos;
    }
    if show_controls {
        if !s.pin_controls && !st.paused {
            ctx.request_repaint_after(HIDE_AFTER.saturating_sub(idle) + Duration::from_millis(50));
        }
        back |= controls(ui, player, s, &st, rect);
    } else {
        ctx.set_cursor_icon(CursorIcon::None);
    }
    back
}

fn centered_text(ui: &egui::Ui, rect: Rect, text: &str) {
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(16.0), Color32::from_gray(220));
}

/// Vertical gradient (top colour → bottom colour).
fn gradient(ui: &egui::Ui, rect: Rect, top: Color32, bottom: Color32) {
    let mut mesh = Mesh::default();
    let i = mesh.vertices.len() as u32;
    for (p, c) in
        [(rect.left_top(), top), (rect.right_top(), top), (rect.right_bottom(), bottom), (rect.left_bottom(), bottom)]
    {
        mesh.colored_vertex(p, c);
    }
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
    ui.painter().add(mesh);
}

/// Round button with a painted icon.
fn icon_button(ui: &mut egui::Ui, size: f32, tooltip: &str, paint: impl FnOnce(&egui::Painter, Rect, Color32)) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let bg = if resp.hovered() { Color32::from_white_alpha(40) } else { Color32::from_white_alpha(14) };
    ui.painter().circle_filled(rect.center(), size / 2.0, bg);
    paint(ui.painter(), rect.shrink(size * 0.3), Color32::WHITE);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.on_hover_text(tooltip).clicked()
}

fn play_icon(p: &egui::Painter, r: Rect, c: Color32) {
    let pts = vec![
        r.left_top() + vec2(r.width() * 0.12, 0.0),
        pos2(r.right(), r.center().y),
        r.left_bottom() + vec2(r.width() * 0.12, 0.0),
    ];
    p.add(egui::Shape::convex_polygon(pts, c, Stroke::NONE));
}

fn pause_icon(p: &egui::Painter, r: Rect, c: Color32) {
    let w = r.width() * 0.32;
    p.rect_filled(Rect::from_min_size(r.left_top() + vec2(r.width() * 0.06, 0.0), vec2(w, r.height())), 1, c);
    p.rect_filled(Rect::from_min_size(pos2(r.right() - r.width() * 0.06 - w, r.top()), vec2(w, r.height())), 1, c);
}

/// Curved arrow with the seconds inside: back (−) or forward (+).
fn skip_icon(p: &egui::Painter, r: Rect, c: Color32, forward: bool, secs: &str) {
    let center = r.center();
    let radius = r.width() * 0.62;
    let n = 18;
    let (a0, a1) = if forward { (-2.4_f32, 1.3_f32) } else { (std::f32::consts::PI + 2.4, std::f32::consts::PI - 1.3) };
    let pts: Vec<Pos2> = (0..=n)
        .map(|k| a0 + (a1 - a0) * k as f32 / n as f32)
        .map(|a| center + radius * vec2(a.cos(), a.sin()))
        .collect();
    p.add(egui::Shape::line(pts.clone(), Stroke::new(1.6, c)));
    let tip = pts[0];
    let dir = if forward { 1.0 } else { -1.0 };
    p.add(egui::Shape::convex_polygon(
        vec![tip + vec2(dir * 5.0, 0.0), tip + vec2(-dir * 1.0, -4.0), tip + vec2(-dir * 1.0, 4.0)],
        c,
        Stroke::NONE,
    ));
    p.text(center, Align2::CENTER_CENTER, secs, FontId::proportional(9.5), c);
}

fn speaker_icon(p: &egui::Painter, r: Rect, c: Color32, muted: bool) {
    let h = r.height();
    let body = vec![
        pos2(r.left(), r.center().y - h * 0.18),
        pos2(r.left() + h * 0.3, r.center().y - h * 0.18),
        pos2(r.left() + h * 0.62, r.top()),
        pos2(r.left() + h * 0.62, r.bottom()),
        pos2(r.left() + h * 0.3, r.center().y + h * 0.18),
        pos2(r.left(), r.center().y + h * 0.18),
    ];
    p.add(egui::Shape::convex_polygon(body, c, Stroke::NONE));
    let x = r.left() + h * 0.82;
    if muted {
        let s = Stroke::new(1.6, c);
        p.line_segment([pos2(x, r.center().y - h * 0.22), pos2(x + h * 0.4, r.center().y + h * 0.22)], s);
        p.line_segment([pos2(x, r.center().y + h * 0.22), pos2(x + h * 0.4, r.center().y - h * 0.22)], s);
    } else {
        p.rect_filled(Rect::from_min_size(pos2(x, r.center().y - h * 0.22), vec2(h * 0.1, h * 0.44)), 0, c);
        p.rect_filled(Rect::from_min_size(pos2(x + h * 0.22, r.center().y - h * 0.38), vec2(h * 0.1, h * 0.76)), 0, c);
    }
}

fn fullscreen_icon(p: &egui::Painter, r: Rect, c: Color32, exit: bool) {
    let s = Stroke::new(1.8, c);
    let l = r.width() * 0.36;
    for (corner, dx, dy) in [
        (r.left_top(), 1.0, 1.0),
        (r.right_top(), -1.0, 1.0),
        (r.left_bottom(), 1.0, -1.0),
        (r.right_bottom(), -1.0, -1.0),
    ] {
        // Exit: brackets point inwards (drawn from a point inset from the corner).
        let o = if exit { corner + vec2(dx * l, dy * l) } else { corner };
        let (sx, sy) = if exit { (-dx, -dy) } else { (dx, dy) };
        p.line_segment([o, o + vec2(sx * l, 0.0)], s);
        p.line_segment([o, o + vec2(0.0, sy * l)], s);
    }
}

fn controls(ui: &mut egui::Ui, player: &Embedded, s: &mut PlayerUi, st: &PlayState, rect: Rect) -> bool {
    let mut back = false;
    let top = Rect::from_min_size(rect.min, vec2(rect.width(), TOP_H));
    let bottom = Rect::from_min_max(pos2(rect.left(), rect.bottom() - BAR_H), rect.max);
    gradient(ui, top, Color32::from_black_alpha(190), Color32::TRANSPARENT);
    gradient(ui, bottom, Color32::TRANSPARENT, Color32::from_black_alpha(210));
    // Keep clicks on the bars from reaching the video surface (pause).
    let _ = ui.interact(top, ui.scope_id().with("top-bar"), Sense::click());
    let _ = ui.interact(bottom, ui.scope_id().with("bottom-bar"), Sense::click());

    // ---- top: back + title
    ui.scope_builder(egui::UiBuilder::new().max_rect(top.shrink2(vec2(PAD - 8.0, 14.0))), |ui| {
        ui.horizontal(|ui| {
            if ui.button("‹  Back").clicked() {
                back = true;
            }
            ui.add_space(12.0);
            ui.label(RichText::new(&st.title).size(17.0).color(Color32::WHITE));
        });
    });

    // ---- seek bar
    let dur = st.duration.unwrap_or(0.0);
    let bar = Rect::from_min_size(pos2(rect.left() + PAD, bottom.top() + 34.0), vec2(rect.width() - 2.0 * PAD, 18.0));
    let resp = ui.interact(bar, ui.scope_id().with("seek"), Sense::click_and_drag());
    let at = |x: f32| (((x - bar.left()) / bar.width()).clamp(0.0, 1.0) as f64) * dur;
    if dur > 0.0
        && (resp.dragged() || resp.is_pointer_button_down_on())
        && let Some(p) = resp.interact_pointer_pos()
    {
        s.preview = Some(at(p.x));
    }
    if (resp.drag_stopped() || resp.clicked())
        && let Some(t) = s.preview.take()
    {
        player.command(&["seek", &format!("{t:.2}"), "absolute"]);
    }
    let shown = s.preview.or(st.position).unwrap_or(0.0);
    let frac = if dur > 0.0 { (shown / dur).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let hot = resp.hovered() || s.preview.is_some();
    let line_h = if hot { 6.0 } else { 4.0 };
    let line = Rect::from_center_size(bar.center(), vec2(bar.width(), line_h));
    let accent = ui.visuals().selection.bg_fill;
    ui.painter().rect_filled(line, 3, Color32::from_white_alpha(60));
    ui.painter().rect_filled(Rect::from_min_size(line.min, vec2(line.width() * frac, line_h)), 3, accent);
    if hot {
        ui.painter().circle_filled(pos2(line.left() + line.width() * frac, line.center().y), 7.0, Color32::WHITE);
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        if let Some(p) = resp.hover_pos()
            && dur > 0.0
        {
            let label = format_time(at(p.x));
            let pos = pos2(p.x.clamp(bar.left() + 20.0, bar.right() - 20.0), bar.top() - 12.0);
            ui.painter().text(pos, Align2::CENTER_CENTER, label, FontId::proportional(13.0), Color32::WHITE);
        }
    }

    // ---- buttons
    let row =
        Rect::from_min_max(pos2(rect.left() + PAD, bar.bottom() + 8.0), pos2(rect.right() - PAD, rect.bottom() - 12.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(row), |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let paused = st.paused;
            if icon_button(ui, 40.0, if paused { "Play (Space)" } else { "Pause (Space)" }, |p, r, c| {
                if paused { play_icon(p, r, c) } else { pause_icon(p, r, c) }
            }) {
                player.command(&["cycle", "pause"]);
            }
            if icon_button(ui, 34.0, "Back 10 s (←)", |p, r, c| skip_icon(p, r, c, false, "10")) {
                player.command(&["seek", "-10", "relative"]);
            }
            if icon_button(ui, 34.0, "Forward 30 s (→ is 10 s)", |p, r, c| skip_icon(p, r, c, true, "30")) {
                player.command(&["seek", "30", "relative"]);
            }
            ui.add_space(6.0);
            let time = match (st.position, st.duration) {
                (Some(p), Some(d)) => format!("{} / {}", format_time(s.preview.unwrap_or(p)), format_time(d)),
                (Some(p), None) => format_time(p),
                _ => String::new(),
            };
            ui.label(RichText::new(time).color(Color32::WHITE).size(14.0));

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let fs = fullscreen(ui.ctx());
                if icon_button(ui, 34.0, if fs { "Exit fullscreen (F)" } else { "Fullscreen (F)" }, |p, r, c| {
                    fullscreen_icon(p, r, c, fs)
                }) {
                    toggle_fullscreen(ui.ctx());
                }
                let mut vol = st.volume as f32;
                let slider = ui.add(egui::Slider::new(&mut vol, 0.0..=100.0).show_value(false).trailing_fill(true));
                if slider.changed() {
                    player.set("volume", &format!("{vol:.0}"));
                }
                if icon_button(ui, 30.0, if st.muted { "Unmute (M)" } else { "Mute (M)" }, |p, r, c| {
                    speaker_icon(p, r, c, st.muted)
                }) {
                    player.command(&["cycle", "mute"]);
                }
                ui.add_space(8.0);
                track_menu(ui, player, "Subtitles", "sid", &st.subs, &st.sid, true);
                if st.audio.len() > 1 {
                    track_menu(ui, player, "Audio", "aid", &st.audio, &st.aid, false);
                }
            });
        });
    });
    back
}

fn track_menu(
    ui: &mut egui::Ui,
    player: &Embedded,
    name: &str,
    prop: &str,
    tracks: &[crate::player::Track],
    selected: &str,
    can_disable: bool,
) {
    if tracks.is_empty() {
        return;
    }
    let current = tracks.iter().find(|t| t.id == selected).map_or("Off", |t| t.label.as_str());
    egui::ComboBox::from_id_salt(prop)
        .selected_text(format!("{name}: {}", truncate(current, 24)))
        .width(200.0)
        .show_ui(ui, |ui| {
            if can_disable && ui.selectable_label(selected == "no", "Off").clicked() {
                player.set(prop, "no");
            }
            for t in tracks {
                if ui.selectable_label(t.id == selected, &t.label).clicked() {
                    player.set(prop, &t.id);
                }
            }
        });
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_owned() } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
}
