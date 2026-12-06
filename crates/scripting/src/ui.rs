//! What plugins add to the app: grid views, grid filters and themes.

use mlua::{Function, Table, Value};

/// Movie or show (what views list and filters test).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UiKind {
    /// A movie.
    Movie,
    /// A TV show.
    Show,
}

impl UiKind {
    /// "movie" / "show".
    pub fn as_str(self) -> &'static str {
        match self {
            UiKind::Movie => "movie",
            UiKind::Show => "show",
        }
    }

    fn parse(s: &str) -> Option<UiKind> {
        match s {
            "movie" => Some(UiKind::Movie),
            "show" => Some(UiKind::Show),
            _ => None,
        }
    }
}

/// One entry of a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ItemRef {
    /// Movie or show.
    pub kind: UiKind,
    /// Its id in the library.
    pub id: i64,
}

/// Most entries a view can list.
pub const VIEW_MAX: usize = 10_000;

/// A colour as `[r, g, b]`.
pub type Rgb = [u8; 3];

/// A `marquee.theme`: every field but the name is optional (unset = the built-in look).
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    /// Shown in Settings; `[plugins] theme = "<name>"` picks it.
    pub name: String,
    /// The plugin that registered it.
    pub plugin: String,
    /// Dark (default) or light base.
    pub dark: bool,
    /// Buttons, selection, progress bars, badges.
    pub accent: Option<Rgb>,
    /// Window background.
    pub background: Option<Rgb>,
    /// Dialogs, menus and the top bar.
    pub panel: Option<Rgb>,
    /// Text.
    pub text: Option<Rgb>,
    /// Corner rounding of buttons, fields and dialogs (0–24 px).
    pub rounding: Option<u8>,
}

/// `"#rgb"` / `"#rrggbb"`.
pub fn parse_color(s: &str) -> Option<Rgb> {
    let hex = s.strip_prefix('#')?;
    let digit = |i: usize, n: usize| u8::from_str_radix(hex.get(i..i + n)?, 16).ok();
    match hex.len() {
        3 => Some([digit(0, 1)? * 17, digit(1, 1)? * 17, digit(2, 1)? * 17]),
        6 => Some([digit(0, 2)?, digit(2, 2)?, digit(4, 2)?]),
        _ => None,
    }
}

/// Read a `marquee.theme{...}` table.
pub fn theme(t: &Table, plugin: &str) -> Result<Theme, String> {
    let name: String = t.get("name").map_err(|_| "theme needs a name".to_owned())?;
    let name = name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 40 {
        return Err("theme name must be 1–40 characters".into());
    }
    let color = |key: &str| -> Result<Option<Rgb>, String> {
        match t.get::<Option<String>>(key).map_err(|e| format!("theme {name}: {key}: {e}"))? {
            None => Ok(None),
            Some(s) => parse_color(&s)
                .map(Some)
                .ok_or_else(|| format!("theme {name}: {key} = \"{s}\" is not a colour like \"#e5a00d\"")),
        }
    };
    let rounding = match t.get::<Option<f64>>("rounding").map_err(|e| format!("theme {name}: rounding: {e}"))? {
        None => None,
        Some(r) if (0.0..=24.0).contains(&r) => Some(r.round() as u8),
        Some(r) => return Err(format!("theme {name}: rounding {r} is outside 0–24")),
    };
    let dark: Option<bool> = t.get("dark").map_err(|e| format!("theme {name}: dark: {e}"))?;
    Ok(Theme {
        plugin: plugin.to_owned(),
        dark: dark.unwrap_or(true),
        accent: color("accent")?,
        background: color("background")?,
        panel: color("panel")?,
        text: color("text")?,
        rounding,
        name,
    })
}

/// `kind = "movie"|"show"` in a definition (default movie).
pub fn kind_field(t: &Table, what: &str) -> Result<UiKind, String> {
    match t.get::<Option<String>>("kind").map_err(|e| format!("{what}: kind: {e}"))? {
        None => Ok(UiKind::Movie),
        Some(k) => UiKind::parse(&k).ok_or_else(|| format!("{what}: kind '{k}' (movie or show)")),
    }
}

/// A view's `items()` result: entries like `{ kind = "show", id = 3 }`, rows from
/// `marquee.library.*` (they carry `kind`), or bare ids of the view's `kind`.
pub fn view_items(v: Value, default: UiKind) -> Result<Vec<ItemRef>, String> {
    let t = match v {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => return Err(format!("items must return a list, not a {}", other.type_name())),
    };
    let mut out = Vec::new();
    for (i, entry) in t.sequence_values::<Value>().enumerate() {
        if out.len() >= VIEW_MAX {
            break;
        }
        let bad = || format!("item {}: expected an id or {{ kind = \"movie\"|\"show\", id = N }}", i + 1);
        let entry = entry.map_err(|_| bad())?;
        let item = match entry {
            Value::Integer(id) => ItemRef { kind: default, id },
            Value::Number(n) if n.fract() == 0.0 => ItemRef { kind: default, id: n as i64 },
            Value::Table(e) => {
                let id: i64 = e.get("id").map_err(|_| bad())?;
                let kind = match e.get::<Option<String>>("kind").map_err(|_| bad())? {
                    None => default,
                    Some(k) => UiKind::parse(&k).ok_or_else(|| {
                        format!("item {}: kind '{k}' can't be shown in a view (movie or show)", i + 1)
                    })?,
                };
                ItemRef { kind, id }
            }
            _ => return Err(bad()),
        };
        out.push(item);
    }
    Ok(out)
}

/// Lua truthiness of a filter's answer.
pub fn truthy(v: &Value) -> bool {
    !matches!(v, Value::Nil | Value::Boolean(false))
}

/// A registered view.
pub struct ViewDef {
    pub name: String,
    pub icon: Option<String>,
    pub kind: UiKind,
    pub items: Function,
}

/// A registered filter.
pub struct FilterDef {
    pub name: String,
    pub kind: UiKind,
    pub test: Function,
}

/// Display names: 1–40 characters.
pub fn display_name(t: &Table, what: &str) -> Result<String, String> {
    let name: String = t.get("name").map_err(|_| format!("{what} needs a name"))?;
    let name = name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 40 {
        return Err(format!("{what} name must be 1–40 characters"));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mlua::Lua;

    #[test]
    fn colors_and_themes() {
        assert_eq!(parse_color("#e5a00d"), Some([0xe5, 0xa0, 0x0d]));
        assert_eq!(parse_color("#fff"), Some([255, 255, 255]));
        assert_eq!(parse_color("e5a00d"), None);
        assert_eq!(parse_color("#e5a00"), None);
        assert_eq!(parse_color("#ggg"), None);
        let lua = Lua::new();
        let t: Table =
            lua.load(r##"return { name = "Amber", accent = "#e5a00d", rounding = 8, dark = false }"##).eval().unwrap();
        let th = theme(&t, "p").unwrap();
        assert_eq!((th.accent, th.rounding, th.dark, th.background), (Some([0xe5, 0xa0, 0x0d]), Some(8), false, None));
        let bad: Table = lua.load(r#"return { name = "x", accent = "orange" }"#).eval().unwrap();
        assert!(theme(&bad, "p").unwrap_err().contains("not a colour"));
        let bad: Table = lua.load(r#"return { name = "x", rounding = 99 }"#).eval().unwrap();
        assert!(theme(&bad, "p").is_err());
    }

    #[test]
    fn view_entries() {
        let lua = Lua::new();
        let v = lua.load(r#"return { 3, { kind = "show", id = 7 }, { id = 9 } }"#).eval().unwrap();
        assert_eq!(
            view_items(v, UiKind::Movie).unwrap(),
            [
                ItemRef { kind: UiKind::Movie, id: 3 },
                ItemRef { kind: UiKind::Show, id: 7 },
                ItemRef { kind: UiKind::Movie, id: 9 }
            ]
        );
        assert!(
            view_items(lua.load(r#"return { { kind = "episode", id = 1 } }"#).eval().unwrap(), UiKind::Movie).is_err()
        );
        assert!(view_items(lua.load(r#"return { "x" }"#).eval().unwrap(), UiKind::Movie).is_err());
        assert!(view_items(Value::Nil, UiKind::Show).unwrap().is_empty());
    }
}
