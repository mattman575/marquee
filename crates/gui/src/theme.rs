//! Plugin themes → egui visuals. A theme only overrides what it sets; the rest is
//! egui's dark (or light) look that marquee uses anyway.

use eframe::egui::{Color32, CornerRadius, Visuals};

use crate::plugins::Theme;

fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Mix `a` toward `b` by `t` (0..1).
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Black or white, whichever reads better on `bg`.
fn on(bg: Color32) -> Color32 {
    let lum = 0.2126 * f32::from(bg.r()) + 0.7152 * f32::from(bg.g()) + 0.0722 * f32::from(bg.b());
    if lum > 150.0 { Color32::from_gray(20) } else { Color32::WHITE }
}

/// The visuals for `theme` (None = marquee's default dark look).
pub fn visuals(theme: Option<&Theme>) -> Visuals {
    let Some(t) = theme else { return Visuals::dark() };
    let mut v = if t.dark { Visuals::dark() } else { Visuals::light() };
    let toward = if t.dark { Color32::WHITE } else { Color32::BLACK };
    if let Some(bg) = t.background.map(rgb) {
        v.panel_fill = bg;
        // Text fields: darker than the page in dark themes, lighter in light ones.
        v.extreme_bg_color = if t.dark { mix(bg, Color32::BLACK, 0.35) } else { mix(bg, Color32::WHITE, 0.7) };
        v.text_edit_bg_color = Some(v.extreme_bg_color);
        v.faint_bg_color = mix(bg, toward, 0.04);
        // Buttons and fields sit a little lighter (dark) / darker (light) than the page.
        v.widgets.inactive.weak_bg_fill = mix(bg, toward, 0.10);
        v.widgets.inactive.bg_fill = mix(bg, toward, 0.10);
        v.widgets.hovered.weak_bg_fill = mix(bg, toward, 0.18);
        v.widgets.hovered.bg_fill = mix(bg, toward, 0.18);
        v.widgets.active.weak_bg_fill = mix(bg, toward, 0.25);
        v.widgets.active.bg_fill = mix(bg, toward, 0.25);
        v.widgets.open.weak_bg_fill = mix(bg, toward, 0.12);
        v.widgets.noninteractive.bg_fill = bg;
        v.widgets.noninteractive.weak_bg_fill = bg;
        v.widgets.noninteractive.bg_stroke.color = mix(bg, toward, 0.15);
    }
    if let Some(panel) = t.panel.map(rgb) {
        v.window_fill = panel;
        v.widgets.open.bg_fill = panel;
    } else if t.background.is_some() {
        v.window_fill = v.faint_bg_color;
    }
    if let Some(accent) = t.accent.map(rgb) {
        v.selection.bg_fill = accent;
        v.hyperlink_color = accent;
        v.selection.stroke.color = on(accent);
        v.text_cursor.stroke.color = accent;
    }
    if let Some(text) = t.text.map(rgb) {
        // Not `override_text_color`: that would also recolour selected tabs and
        // text on accent buttons.
        v.widgets.noninteractive.fg_stroke.color = text;
        v.widgets.inactive.fg_stroke.color = text;
        v.widgets.hovered.fg_stroke.color = text;
        v.widgets.active.fg_stroke.color = text;
        v.widgets.open.fg_stroke.color = text;
    }
    if let Some(r) = t.rounding {
        let r = CornerRadius::same(r);
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = r;
        }
        v.window_corner_radius = r;
        v.menu_corner_radius = r;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> Theme {
        Theme {
            name: "Amber".into(),
            plugin: "p".into(),
            dark: true,
            accent: Some([0xe5, 0xa0, 0x0d]),
            background: Some([0x10, 0x10, 0x10]),
            panel: None,
            text: None,
            rounding: Some(10),
        }
    }

    #[test]
    fn themes_only_override_what_they_set() {
        assert_eq!(visuals(None), Visuals::dark());
        let v = visuals(Some(&theme()));
        assert_eq!(v.selection.bg_fill, Color32::from_rgb(0xe5, 0xa0, 0x0d));
        assert_eq!(v.panel_fill, Color32::from_rgb(0x10, 0x10, 0x10));
        assert_eq!(v.widgets.inactive.corner_radius, CornerRadius::same(10));
        assert_eq!(v.override_text_color, None);
        assert!(v.dark_mode);
        assert_eq!(v.selection.stroke.color, Color32::from_gray(20), "dark text on a bright accent");
        let blue = visuals(Some(&Theme { accent: Some([0x2f, 0x6f, 0xdb]), ..theme() }));
        assert_eq!(blue.selection.stroke.color, Color32::WHITE);
        let light = visuals(Some(&Theme { dark: false, accent: None, background: None, rounding: None, ..theme() }));
        assert_eq!(light, Visuals::light());
    }
}
