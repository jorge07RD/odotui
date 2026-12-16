//! La ventana de `psql` y `odoo shell` (ver `crate::term`).

use ratatui::{
    Frame,
    layout::{Margin, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear},
};

use super::widgets;
use crate::{
    app::App,
    input::{Action, HitMap},
    term::Term,
    theme::{Theme, mix},
};

/// Los 16 colores básicos, con los del tema (los de la terminal no se leerían
/// en la versión de día); el resto, tal cual.
fn color(c: vt100::Color, t: &Theme) -> Option<Color> {
    Some(match c {
        vt100::Color::Default => return None,
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
        vt100::Color::Idx(i) => match i {
            0 if t.light => t.fg,
            0 => t.border,
            1 | 9 => t.err,
            2 | 10 => t.ok,
            3 | 11 => t.warn,
            4 | 12 => t.accent,
            5 | 13 => mix(t.accent, t.err, 0.5),
            6 | 14 => mix(t.accent, t.ok, 0.5),
            7 | 15 => t.fg,
            8 => t.dim,
            _ => Color::Indexed(i),
        },
    })
}

pub fn draw(f: &mut Frame, app: &App, term: &Term, hits: &mut HitMap) {
    let t = &app.theme;
    let screen = f.area();
    // Casi toda la pantalla: una tabla de psql pide ancho.
    let area = super::popup(
        screen,
        screen.width.saturating_sub(6),
        screen.height.saturating_sub(4),
    );
    // Tocar fuera no la cierra: se perdería lo que se esté haciendo.
    hits.modal_strict(screen);
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .border_type(t.border_type)
        .border_style(if term.failed.is_some() {
            t.err
        } else {
            t.accent
        })
        .title(Line::styled(
            format!(" ❯ {} ", term.label),
            Style::new().fg(t.fg).bold(),
        ));
    let inner = block.inner(area).inner(Margin::new(1, 0));
    f.render_widget(block, area);
    if inner.is_empty() {
        return;
    }

    let close = widgets::pill(
        vec![Span::styled(
            "✕ Cerrar (Ctrl+Q)",
            Style::new().fg(t.bg).bold(),
        )],
        t.accent,
        None,
        app,
    );
    let w = widgets::spans_width(&close);
    let bottom = area.bottom() - 1;
    if area.width > w + 4 {
        let r = Rect::new(area.right() - w - 2, bottom, w, 1);
        f.render_widget(Line::from(close), r);
        hits.push(r, Action::Close);
    }

    term.fit(inner.height, inner.width);
    term.origin.set((inner.x, inner.y));
    let parser = term.screen();
    let vt = parser.screen();
    let buf = f.buffer_mut();
    let sel = term.selection();
    for row in 0..inner.height {
        for col in 0..inner.width {
            let Some(c) = vt.cell(row, col) else { continue };
            if c.is_wide_continuation() {
                continue;
            }
            let mut st = Style::new();
            st.fg = color(c.fgcolor(), t);
            st.bg = color(c.bgcolor(), t);
            for (on, m) in [
                (c.bold(), Modifier::BOLD),
                (c.dim(), Modifier::DIM),
                (c.italic(), Modifier::ITALIC),
                (c.underline(), Modifier::UNDERLINED),
            ] {
                if on {
                    st = st.add_modifier(m);
                }
            }
            if c.inverse() {
                (st.fg, st.bg) = (Some(st.bg.unwrap_or(t.bg)), Some(st.fg.unwrap_or(t.fg)));
            }
            if sel.is_some_and(|(a, b)| (row, col) >= a && (row, col) <= b) {
                st = st.fg(t.fg).bg(t.sel);
            }
            let cell = &mut buf[(inner.x + col, inner.y + row)];
            cell.set_symbol(if c.has_contents() { c.contents() } else { " " });
            cell.set_style(st);
        }
    }

    let back = vt.scrollback();
    let (note, style) = match &term.failed {
        Some(why) => (
            format!(" ✗ {why} · Enter cierra "),
            Style::new().fg(t.err).bold(),
        ),
        None if back > 0 => (
            format!(" ↑ {back} líneas atrás · escribe para volver "),
            Style::new().fg(t.warn),
        ),
        None => (
            " Ctrl+D sale · rueda: historial · arrastra para copiar ".into(),
            Style::new().fg(t.dim),
        ),
    };
    let room = area.width.saturating_sub(w + 6) as usize;
    if note.chars().count() <= room {
        buf.set_string(area.x + 2, bottom, note, style);
    }
    if back == 0 && term.failed.is_none() && !vt.hide_cursor() {
        let (row, col) = vt.cursor_position();
        f.set_cursor_position(Position::new(
            inner.x + col.min(inner.width - 1),
            inner.y + row.min(inner.height - 1),
        ));
    }
}
