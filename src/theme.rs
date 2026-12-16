//! Paletas: la de Omarchy (sigue el tema del sistema) y algunas fijas. De cada
//! una se derivan los tonos de barras, selección y franjas mezclando el fondo
//! con el acento, para que todo combine. Cada paleta tiene su versión de día:
//! el mismo nombre con `-dia` (`tokyonight-dia`).

use std::{collections::HashMap, path::PathBuf, time::SystemTime};

use ratatui::{style::Color, widgets::BorderType};

#[derive(Debug, Clone)]
pub struct Theme {
    pub fg: Color,
    pub dim: Color,
    pub border: Color,
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    /// Fondo de la terminal (para texto sobre pastillas de acento).
    pub bg: Color,
    /// Cabecera y pie.
    pub bar: Color,
    /// Popups, botones y tarjetas.
    pub surface: Color,
    /// Fila seleccionada.
    pub sel: Color,
    /// Filas alternas.
    pub stripe: Color,
    pub border_type: BorderType,
    /// Fondo claro (versión de día).
    pub light: bool,
    /// Pintar el fondo en vez de dejar el de la terminal: de día hace falta,
    /// porque la terminal suele ser oscura.
    pub paint: bool,
}

/// Sufijo de la versión de día en el nombre del tema.
const DAY: &str = "-dia";
/// Con Omarchy en un tema claro, el nombre que fuerza la noche.
const OMARCHY_NIGHT: &str = "omarchy-noche";

const fn hex(c: u32) -> Color {
    Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// `#rrggbb` → color.
fn parse_hex(s: &str) -> Option<Color> {
    let s = s.trim().strip_prefix('#')?;
    (s.len() == 6).then_some(())?;
    u32::from_str_radix(s, 16).ok().map(hex)
}

fn rgb(c: Color) -> (f64, f64, f64) {
    match c {
        Color::Rgb(r, g, b) => (f64::from(r), f64::from(g), f64::from(b)),
        _ => (0.0, 0.0, 0.0),
    }
}

/// Mezcla `a` hacia `b` en proporción `t` (0 = a, 1 = b).
pub fn mix(a: Color, b: Color, t: f64) -> Color {
    let ((ar, ag, ab), (br, bg, bb)) = (rgb(a), rgb(b));
    let m = |x: f64, y: f64| (x + (y - x) * t).round().clamp(0.0, 255.0) as u8;
    Color::Rgb(m(ar, br), m(ag, bg), m(ab, bb))
}

/// Luminancia relativa (0 negro, 1 blanco), como la define WCAG.
fn luminance(c: Color) -> f64 {
    let (r, g, b) = rgb(c);
    let f = |v: f64| {
        let v = v / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)
}

/// Tono (0‥360) y saturación (0‥1) en HSL.
fn hue_sat(c: Color) -> (f64, f64) {
    let (r, g, b) = rgb(c);
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let l = (max + min) / 2.0;
    if d == 0.0 {
        return (0.0, 0.0);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, s)
}

/// El color del slot si de verdad es del tono esperado; si no (p. ej. un tema
/// monocromo con el «verde» lavanda), uno que sí lo es, teñido del acento.
fn semantic(slot: Option<Color>, hues: &[(f64, f64)], fallback: Color, accent: Color) -> Color {
    if let Some(c) = slot {
        let (h, s) = hue_sat(c);
        if s > 0.3 && hues.iter().any(|&(lo, hi)| h >= lo && h <= hi) {
            return c;
        }
    }
    mix(fallback, accent, 0.12)
}

const GREEN: [(f64, f64); 1] = [(75.0, 170.0)];
const YELLOW: [(f64, f64); 1] = [(25.0, 65.0)];
const RED: [(f64, f64); 2] = [(0.0, 20.0), (330.0, 360.0)];

/// Paleta del tema activo de Omarchy.
pub fn omarchy_colors_path() -> Option<PathBuf> {
    let p = dirs::home_dir()?.join(".local/state/omarchy/current/theme/colors.toml");
    p.exists().then_some(p)
}

/// Fecha de modificación de la paleta de Omarchy, para notar cambios de tema.
pub fn omarchy_stamp() -> Option<SystemTime> {
    omarchy_colors_path()?.metadata().ok()?.modified().ok()
}

struct Base {
    bg: Color,
    fg: Color,
    accent: Color,
    dim: Option<Color>,
    ok: Option<Color>,
    warn: Option<Color>,
    err: Option<Color>,
}

impl Theme {
    fn derive(b: Base) -> Self {
        let light = luminance(b.bg) > 0.4;
        // De día los tonos van más suaves y los de estado, más oscuros.
        let (border, bar, surface, sel) = if light {
            (0.28, 0.08, 0.10, 0.20)
        } else {
            (0.35, 0.10, 0.18, 0.30)
        };
        let (ok, warn, err) = if light {
            (0x2c6e36, 0x85540c, 0xb3284a)
        } else {
            (0x8fd6a4, 0xe8b86d, 0xf07178)
        };
        Self {
            fg: b.fg,
            dim: b.dim.unwrap_or_else(|| mix(b.bg, b.fg, 0.45)),
            border: mix(b.bg, b.accent, border),
            accent: b.accent,
            ok: semantic(b.ok, &GREEN, hex(ok), b.accent),
            warn: semantic(b.warn, &YELLOW, hex(warn), b.accent),
            err: semantic(b.err, &RED, hex(err), b.accent),
            bg: b.bg,
            bar: mix(b.bg, b.accent, bar),
            surface: mix(b.bg, b.accent, surface),
            sel: mix(b.bg, b.accent, sel),
            stripe: mix(b.bg, b.fg, 0.035),
            border_type: BorderType::Rounded,
            light,
            paint: light,
        }
    }

    /// El tema que toca si la config no dice ninguno.
    fn default_name() -> &'static str {
        if omarchy_colors_path().is_some() {
            "omarchy"
        } else {
            "tokyonight"
        }
    }

    /// ¿El tema depende de la paleta del sistema?
    pub fn follows_system(name: Option<&str>) -> bool {
        name.is_none_or(|n| n.starts_with("omarchy"))
    }

    /// El nombre del tema al pasar de día a noche o al revés.
    pub fn toggled(name: Option<&str>) -> String {
        let name = name.unwrap_or(Self::default_name());
        if name.starts_with("omarchy") {
            return Self::toggled_omarchy(
                Self::by_name(Some(name)).light,
                Self::omarchy().is_some_and(|t| t.light),
            )
            .into();
        }
        match name.strip_suffix(DAY) {
            Some(night) => night.into(),
            None => format!("{name}{DAY}"),
        }
    }

    /// Con Omarchy se vuelve a seguir el sistema en cuanto da lo que se pide.
    fn toggled_omarchy(shown_light: bool, system_light: bool) -> &'static str {
        match (!shown_light, system_light) {
            (true, true) | (false, false) => "omarchy",
            (true, false) => "omarchy-dia",
            (false, true) => OMARCHY_NIGHT,
        }
    }

    pub fn by_name(name: Option<&str>) -> Self {
        let fixed = |bg, fg, accent, dim, ok, warn, err| {
            Self::derive(Base {
                bg: hex(bg),
                fg: hex(fg),
                accent: hex(accent),
                dim: Some(hex(dim)),
                ok: Some(hex(ok)),
                warn: Some(hex(warn)),
                err: Some(hex(err)),
            })
        };
        match name.unwrap_or(Self::default_name()) {
            "omarchy" => Self::omarchy().unwrap_or_else(|| Self::by_name(Some("tokyonight"))),
            // Si el sistema ya es así, su paleta; si no, la de tokyonight.
            "omarchy-dia" => Self::omarchy()
                .filter(|t| t.light)
                .unwrap_or_else(|| Self::by_name(Some("tokyonight-dia"))),
            OMARCHY_NIGHT => Self::omarchy()
                .filter(|t| !t.light)
                .unwrap_or_else(|| Self::by_name(Some("tokyonight"))),
            // Las de día parten de la versión clara de cada paleta, con los
            // colores algo más oscuros para que el texto se lea.
            "catppuccin-dia" => fixed(
                0xeff1f5, 0x4c4f69, 0x7a30dc, 0x6c6f85, 0x2b7220, 0x8f5600, 0xc20d35,
            ),
            "gruvbox-dia" => fixed(
                0xfbf1c7, 0x3c3836, 0x076678, 0x7c6f64, 0x4a7010, 0x8f5902, 0x9d0006,
            ),
            "catppuccin" => fixed(
                0x1e1e2e, 0xcdd6f4, 0xcba6f7, 0x6c7086, 0xa6e3a1, 0xf9e2af, 0xf38ba8,
            ),
            "gruvbox" => fixed(
                0x282828, 0xebdbb2, 0x83a598, 0x928374, 0xb8bb26, 0xfabd2f, 0xfb4934,
            ),
            n if n.ends_with(DAY) => fixed(
                0xe6e7ed, 0x343b58, 0x2959aa, 0x66697a, 0x385f0d, 0x7d5012, 0xa82846,
            ),
            _ => fixed(
                0x1a1b26, 0xc0caf5, 0x7aa2f7, 0x565f89, 0x9ece6a, 0xe0af68, 0xf7768e,
            ),
        }
    }

    /// Lee la paleta de Omarchy (`colors.toml`) y la reparte en los roles de la interfaz.
    pub fn omarchy() -> Option<Self> {
        let raw = std::fs::read_to_string(omarchy_colors_path()?).ok()?;
        // La terminal ya lleva este fondo (y quizá transparencia): no se pinta.
        Self::from_omarchy(&raw).map(|t| Self { paint: false, ..t })
    }

    fn from_omarchy(raw: &str) -> Option<Self> {
        let map: HashMap<String, String> = toml::from_str(raw).ok()?;
        let get = |k: &str| map.get(k).and_then(|v| parse_hex(v));
        // Los slots ANSI: 1 rojo, 2 verde, 3 amarillo, 8 gris.
        Some(Self::derive(Base {
            bg: get("background")?,
            fg: get("foreground")?,
            accent: get("accent").or_else(|| get("color4"))?,
            dim: get("color8"),
            ok: get("color2"),
            warn: get("color3"),
            err: get("color1"),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_omarchy_palette() {
        let t = Theme::from_omarchy(
            r##"
            accent = "#bb9af7"
            background = "#000000"
            foreground = "#ffffff"
            color1 = "#ff0000"
            color2 = "#00ff00"
            color8 = "#808080"
            "##,
        )
        .unwrap();
        assert_eq!(t.accent, Color::Rgb(0xbb, 0x9a, 0xf7));
        assert_eq!(t.err, Color::Rgb(255, 0, 0));
        assert_eq!(t.ok, Color::Rgb(0, 255, 0));
        assert_eq!(t.dim, Color::Rgb(128, 128, 128));
        assert!(Theme::from_omarchy("accent = 1").is_none());
    }

    fn contrast(a: Color, b: Color) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn day_themes_are_readable() {
        for name in ["tokyonight-dia", "catppuccin-dia", "gruvbox-dia"] {
            let t = Theme::by_name(Some(name));
            assert!(t.light && t.paint, "{name}");
            for (what, c, min) in [
                ("fg", t.fg, 4.5),
                ("accent", t.accent, 4.5),
                ("ok", t.ok, 4.5),
                ("warn", t.warn, 4.5),
                ("err", t.err, 4.5),
                ("dim", t.dim, 3.8),
            ] {
                let r = contrast(c, t.bg);
                assert!(r >= min, "{name}: {what} sobre el fondo {r:.2}");
                for (where_, bg) in [("bar", t.bar), ("surface", t.surface), ("sel", t.sel)] {
                    let r = contrast(c, bg);
                    assert!(r >= 3.0, "{name}: {what} sobre {where_} {r:.2}");
                }
            }
            let r = contrast(t.fg, t.border);
            assert!(r >= 4.5, "{name}: campos de formulario {r:.2}");
        }
        for name in ["tokyonight", "catppuccin", "gruvbox"] {
            let t = Theme::by_name(Some(name));
            assert!(!t.light && !t.paint, "{name}");
        }
    }

    #[test]
    fn toggles_day_and_night() {
        assert_eq!(Theme::toggled(Some("gruvbox")), "gruvbox-dia");
        assert_eq!(Theme::toggled(Some("gruvbox-dia")), "gruvbox");
        // Omarchy oscuro: día y vuelta al sistema.
        assert_eq!(Theme::toggled_omarchy(false, false), "omarchy-dia");
        assert_eq!(Theme::toggled_omarchy(true, false), "omarchy");
        // Omarchy claro: noche y vuelta al sistema.
        assert_eq!(Theme::toggled_omarchy(true, true), OMARCHY_NIGHT);
        assert_eq!(Theme::toggled_omarchy(false, true), "omarchy");
        assert!(Theme::follows_system(None) && Theme::follows_system(Some("omarchy-dia")));
        assert!(!Theme::follows_system(Some("tokyonight-dia")));
    }

    #[test]
    fn monochrome_themes_keep_status_colors_apart() {
        // Como «void»: el verde y el amarillo del tema son lavanda.
        let t = Theme::from_omarchy(
            r##"
            accent = "#bb9af7"
            background = "#05010c"
            foreground = "#ffffff"
            color1 = "#f07178"
            color2 = "#c2b8ff"
            color3 = "#ddccff"
            "##,
        )
        .unwrap();
        let (ok, _) = hue_sat(t.ok);
        let (warn, _) = hue_sat(t.warn);
        assert!((75.0..170.0).contains(&ok), "verde: {ok}");
        assert!((25.0..65.0).contains(&warn), "amarillo: {warn}");
        assert_eq!(t.err, Color::Rgb(0xf0, 0x71, 0x78));
    }
}
