//! Pestaña Servidor: el panel del daemon. Arriba se enciende y se apaga (y su
//! página web); a la izquierda los entornos con su estado, a la derecha los
//! builds del elegido y el log del build elegido.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::widgets::{self, Btn};
use crate::{
    app::App,
    config::Env,
    dbmarks::ago,
    input::{Action, Cmd, HitMap, Pane},
    server::builds::{Build, Status},
};

pub fn draw(f: &mut Frame, area: Rect, app: &App, hits: &mut HitMap) {
    let [bar, status, main] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(2),
        Constraint::Fill(1),
    ])
    .areas(area);
    toolbar(f, Rect { height: 1, ..bar }, app, hits);
    status_line(
        f,
        Rect {
            x: status.x + 1,
            width: status.width.saturating_sub(1),
            height: 1,
            ..status
        },
        app,
    );

    let [left, right] =
        Layout::horizontal([Constraint::Length(46), Constraint::Fill(1)]).areas(main);
    let detail_h = if app.cfg.envs.is_empty() { 0 } else { 11 };
    let [envs_area, detail_area] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(detail_h)]).areas(left);
    env_list(f, envs_area, app, hits);
    if detail_h > 0 {
        env_detail(f, detail_area, app);
    }

    let builds_h = (app.builds.len().clamp(1, 8) + 2) as u16;
    let [builds_area, log_area] =
        Layout::vertical([Constraint::Length(builds_h), Constraint::Fill(1)]).areas(right);
    build_list(f, builds_area, app, hits);
    build_log(f, log_area, app, hits);
}

fn toolbar(f: &mut Frame, row: Rect, app: &App, hits: &mut HitMap) {
    let on = app.daemon_pid.is_some();
    let web = app.cfg.server().web;
    let has = app.selected_env().is_some();
    let branch = app.selected_env().is_some_and(Env::follows_branch);
    let idle = app.busy.is_none();
    let btns = [
        Btn::new(
            "D",
            if on {
                "Apagar daemon"
            } else {
                "Encender daemon"
            },
            Action::Cmd(Cmd::SrvDaemon),
        )
        .enabled(idle),
        Btn::new(
            "w",
            if web { "Web: sí" } else { "Web: no" },
            Action::Cmd(Cmd::SrvWeb),
        ),
        Btn::new("W", "Abrir web", Action::Cmd(Cmd::SrvOpen)).enabled(on && web),
        Btn::new("a", "Nuevo entorno", Action::Cmd(Cmd::EnvNew)),
        Btn::new("b", "Build", Action::Cmd(Cmd::EnvDeploy)).enabled(branch && idle),
        Btn::new("o", "Entrar", Action::Cmd(Cmd::EnvLogin)).enabled(has),
        Btn::new("e", "Editar", Action::Cmd(Cmd::EnvEdit)).enabled(has),
        Btn::new("c", "Ajustes", Action::Cmd(Cmd::SrvSettings)),
        Btn::new("d", "Quitar", Action::Cmd(Cmd::EnvDelete))
            .enabled(has)
            .danger(),
    ];
    widgets::toolbar(f, row, app, &btns, hits);
}

fn status_line(f: &mut Frame, row: Rect, app: &App) {
    let t = &app.theme;
    let srv = app.cfg.server();
    let mut spans = match app.daemon_pid {
        Some(pid) => widgets::pill(
            vec![Span::styled(
                format!("● daemon pid {pid}"),
                Style::new().fg(t.bg).bold(),
            )],
            t.ok,
            None,
            app,
        ),
        None => widgets::pill(
            vec![Span::styled("○ daemon apagado", Style::new().fg(t.fg))],
            t.surface,
            None,
            app,
        ),
    };
    spans.push(Span::raw(" "));
    let snap = app.daemon.as_ref();
    match (app.daemon_pid, snap.and_then(|s| s.web.clone())) {
        (Some(_), Some(url)) => spans.extend(widgets::pill(
            vec![Span::styled(url, Style::new().fg(t.accent))],
            t.surface,
            None,
            app,
        )),
        (Some(_), None) => match snap.and_then(|s| s.web_error.clone()) {
            Some(e) => spans.push(Span::styled(format!("web: {e}"), t.err)),
            None if srv.web => spans.push(Span::styled("web: abriendo…", t.dim)),
            None => spans.push(Span::styled("sin página web", t.dim)),
        },
        (None, _) => spans.push(Span::styled(
            "enciéndelo con D: mantiene vivos los entornos, despliega lo que subes a su rama y sirve la web",
            t.dim,
        )),
    }
    if app.daemon_pid.is_some() {
        if let Some(started) = snap.and_then(|s| s.started) {
            spans.push(Span::styled(
                format!("  desde las {}", started.format("%H:%M")),
                t.dim,
            ));
        }
        spans.push(Span::styled(
            format!(" · revisa las ramas cada {} s", srv.interval),
            t.dim,
        ));
    }
    f.render_widget(Line::from(spans), row);
}

/// Color y glifo de un build.
fn status_style(app: &App, s: Status) -> (&'static str, Color) {
    let t = &app.theme;
    match s {
        Status::Running => (super::spinner(app), t.accent),
        Status::Ok => ("✓", t.ok),
        Status::Warning => ("⚠", t.warn),
        Status::Failed => ("✗", t.err),
    }
}

fn env_list(f: &mut Frame, area: Rect, app: &App, hits: &mut HitMap) {
    let t = &app.theme;
    let inner = widgets::frame(
        f,
        area,
        app,
        Pane::Envs,
        app.glyphs.deploy,
        "Entornos",
        Some(app.cfg.envs.len().to_string()),
        hits,
    );
    if app.cfg.envs.is_empty() {
        let lines = vec![
            Line::raw(""),
            Line::styled(" Un entorno es una BD de un perfil que", t.dim),
            Line::styled(" el daemon cuida, como una rama de Odoo.sh:", t.dim),
            Line::raw(""),
            Line::from(vec![
                Span::styled("  ● ", t.ok),
                Span::styled("la mantiene viva si Odoo se cae", t.fg),
            ]),
            Line::from(vec![
                Span::styled("  ⇡ ", t.accent),
                Span::styled("al subir a su rama: pull, -u y reinicio", t.fg),
            ]),
            Line::raw(""),
            Line::from(vec![
                Span::styled("  a ", Style::new().fg(t.accent).bold()),
                Span::styled("para crear el primero", t.dim),
            ]),
        ];
        f.render_widget(Paragraph::new(lines), inner);
        return;
    }
    let snap = app.daemon.as_ref();
    let rows: Vec<Line> = app
        .cfg
        .envs
        .iter()
        .map(|e| {
            let st = snap.and_then(|s| s.env(&e.name));
            let (dot, color) = match st.map(|s| s.odoo.as_str()) {
                Some("running") => ("●", t.ok),
                Some("") | None => ("○", t.border),
                Some(_) => ("●", t.err),
            };
            let mut spans = vec![
                Span::styled(format!("{dot} "), Style::new().fg(color)),
                Span::styled(widgets::cell(&e.name, 12), Style::new().fg(t.fg).bold()),
            ];
            if st.is_some_and(|s| s.building) {
                spans.push(Span::styled(
                    format!("{} build ", super::spinner(app)),
                    t.accent,
                ));
            } else if st.is_some_and(|s| s.pending.is_some()) {
                spans.push(Span::styled("⇡ nuevo ", t.warn));
            } else if e.follows_branch() {
                spans.push(Span::styled(
                    format!("⇡{} ", widgets::truncate(&e.branch, 10)),
                    t.dim,
                ));
            }
            if e.keep_alive {
                spans.push(Span::styled("vivo ", t.ok));
            }
            if e.auto_deploy {
                spans.push(Span::styled("auto", t.accent));
            }
            Line::from(spans)
        })
        .collect();
    widgets::list(f, inner, app, Pane::Envs, rows, &app.env_list, hits);
}

fn env_detail(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let inner = widgets::card(f, area, app, app.glyphs.info, "Entorno");
    let Some(e) = app.selected_env() else { return };
    let st = app.daemon.as_ref().and_then(|s| s.env(&e.name));
    let room = (inner.width as usize).saturating_sub(13);
    let row = |k: &'static str, v: String, style: Style| {
        Line::from(vec![
            Span::styled(format!(" {k:<11}"), t.dim),
            Span::styled(widgets::truncate(&v, room), style),
        ])
    };
    let fg = Style::new().fg(t.fg);
    let mut lines = vec![row("perfil", format!("{} · BD {}", e.profile, e.db), fg)];
    let odoo = match (app.daemon_pid, st) {
        (None, _) => ("— (daemon apagado)".to_string(), Style::new().fg(t.dim)),
        (_, Some(s)) if s.odoo == "running" => ("corriendo".into(), Style::new().fg(t.ok)),
        (_, Some(s)) if !s.odoo.is_empty() => (s.odoo.clone(), Style::new().fg(t.err)),
        _ => ("…".into(), Style::new().fg(t.dim)),
    };
    lines.push(row("odoo", odoo.0, odoo.1));
    if e.follows_branch() {
        let repo = if e.repo.is_empty() {
            "la carpeta de los addons".to_string()
        } else {
            e.repo.clone()
        };
        lines.push(row("rama", format!("{} en {repo}", e.target()), fg));
    } else {
        lines.push(row(
            "rama",
            "ninguna (sin despliegues)".into(),
            Style::new().fg(t.dim),
        ));
    }
    let deployed = app
        .builds
        .iter()
        .find(|b| b.status != Status::Running)
        .map(|b| format!("{} {}", b.short(), b.subject))
        .unwrap_or_else(|| "—".into());
    lines.push(row("desplegado", deployed, fg));
    if let Some(p) = st.and_then(|s| s.pending.as_deref()) {
        lines.push(row(
            "pendiente",
            format!("{} · b para desplegarlo", &p[..p.len().min(7)]),
            Style::new().fg(t.warn),
        ));
    }
    let flags = format!(
        "{} · {} · {}",
        if e.keep_alive {
            "vivo"
        } else {
            "no se levanta solo"
        },
        if e.auto_deploy {
            "despliega solo"
        } else {
            "deploy a mano"
        },
        if e.tests { "con tests" } else { "sin tests" },
    );
    lines.push(row("modo", flags, fg));
    if !e.secret.is_empty() {
        let url = app.cfg.server().url();
        lines.push(row(
            "webhook",
            format!("POST {url}/hook/{}?secret=…", e.name),
            Style::new().fg(t.dim),
        ));
    }
    if let Some(n) = st.and_then(|s| s.alive_note.clone()) {
        lines.push(row("vivo", n, Style::new().fg(t.warn)));
    }
    if let Some(err) = st.and_then(|s| s.error.clone()) {
        lines.push(row("error", err, Style::new().fg(t.err)));
    }
    if let Some(at) = st.and_then(|s| s.checked) {
        lines.push(row(
            "revisado",
            ago(at, chrono::Local::now()),
            Style::new().fg(t.dim),
        ));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

fn build_row<'a>(app: &App, b: &'a Build, width: u16) -> Line<'a> {
    let t = &app.theme;
    let (glyph, color) = status_style(app, b.status);
    let trigger = match b.trigger.as_str() {
        "push" => "push",
        "manual" => "a mano",
        "webhook" => "webhook",
        "base" => "base",
        other => other,
    };
    let when = ago(b.at, chrono::Local::now());
    let tail = format!("{trigger:<8}{when:>11} {:>4}s", b.secs);
    let fixed = 2 + 6 + 8 + tail.chars().count() + 2;
    let subject = widgets::truncate(&b.subject, (width as usize).saturating_sub(fixed));
    Line::from(vec![
        Span::styled(format!("{glyph} "), Style::new().fg(color).bold()),
        Span::styled(format!("#{:<4} ", b.id), Style::new().fg(t.fg).bold()),
        Span::styled(format!("{} ", b.short()), Style::new().fg(t.accent)),
        Span::styled(
            widgets::cell(&subject, (width as usize).saturating_sub(fixed)),
            Style::new().fg(t.fg),
        ),
        Span::styled(format!(" {tail}"), t.dim),
    ])
}

fn build_list(f: &mut Frame, area: Rect, app: &App, hits: &mut HitMap) {
    let t = &app.theme;
    let title = match app.selected_env() {
        Some(e) => format!("Builds de {}", e.name),
        None => "Builds".to_string(),
    };
    let badge = (!app.builds.is_empty()).then(|| app.builds.len().to_string());
    let inner = widgets::frame(
        f,
        area,
        app,
        Pane::Builds,
        app.glyphs.history,
        &title,
        badge,
        hits,
    );
    if app.builds.is_empty() {
        let msg = match app.selected_env() {
            Some(e) if !e.follows_branch() => {
                " este entorno no sigue ninguna rama: e para ponerle una"
            }
            Some(_) if app.daemon_pid.is_none() => {
                " sin builds · enciende el daemon (D) o haz uno a mano (b)"
            }
            Some(_) => " sin builds todavía: el primero anota la línea base",
            None => " elige o crea un entorno",
        };
        f.render_widget(Line::styled(msg, t.dim), inner);
        return;
    }
    let rows: Vec<Line> = app
        .builds
        .iter()
        .map(|b| build_row(app, b, inner.width))
        .collect();
    widgets::list(f, inner, app, Pane::Builds, rows, &app.build_list, hits);
}

fn build_log(f: &mut Frame, area: Rect, app: &App, hits: &mut HitMap) {
    let title = match app.selected_build() {
        Some(b) => format!("Build #{} · {}", b.id, b.status.label()),
        None => "Log del build".to_string(),
    };
    let inner = widgets::frame(
        f,
        area,
        app,
        Pane::BuildLog,
        app.glyphs.log,
        &title,
        app.selected_build()
            .filter(|b| !b.message.is_empty())
            .map(|b| widgets::truncate(&b.message, 48)),
        hits,
    );
    let inner = widgets::filter_bar(f, inner, app, Pane::BuildLog, hits);
    let empty = match app.selected_build() {
        Some(b) if b.trigger == "base" => {
            " línea base: no se desplegó nada; los commits que lleguen después sí"
        }
        Some(_) => " este build no dejó log",
        None => " el log de cada build (git, -u, reinicio, tests) aparece aquí",
    };
    widgets::log_view(f, inner, app, Pane::BuildLog, &app.build_log, empty, hits);
}
