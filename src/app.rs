//! Estado de la aplicación. Teclas, clics y la paleta se traducen a `Action`
//! y pasan todas por `App::apply` (patrón de tuisentry).

use std::{
    collections::BTreeSet,
    future::Future,
    path::PathBuf,
    time::{Instant, SystemTime},
};

use ratatui::{
    crossterm::event::{
        Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
    layout::{Position, Rect},
};
use serde_json::Value;
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    ai::{
        headless::{first_line, resolve},
        tools,
    },
    config::{Config, Env, Profile},
    dbmarks,
    exec::{self, Spec, Stop},
    form::{self, Form, Target},
    history::{self, Entry},
    input::{Action, Cmd, HitMap, ModView, Pane, Tab},
    jobs::{AiRequest, Ev, Progress, Sink, Tx},
    log::{ListState, LogView},
    odoo::{
        backup, filestore,
        instance::{self, Dbs},
        login, modules,
        modules::ModuleInfo,
        neutralize, pg,
        pg::DbInfo,
        restore::{self, Backup, Request},
        running,
    },
    server::{self, builds::Build},
    term::Term,
    theme::{self, Theme},
    ui::widgets::{Glyphs, NERD, PLAIN},
};

pub struct Confirm {
    pub message: String,
    pub then: Pending,
}

pub enum Pending {
    DropDb(String),
    /// (bd, módulos)
    Uninstall(String, Vec<String>),
    Restore(Box<Request>),
    DeleteProfile(usize),
    DeleteEnv(usize),
    RestartInstance,
    Quit,
}

/// Tareas más largas que esto avisan al escritorio al terminar.
const NOTIFY_AFTER: std::time::Duration = std::time::Duration::from_secs(20);

/// El trabajo de escritura en curso (solo uno a la vez).
pub struct Busy {
    pub sink: Sink,
    pub label: String,
    pub cancel: CancellationToken,
    pub started: Instant,
    /// (backup, bd) de una restauración, para el historial.
    restore: Option<(String, String)>,
    /// Si lo pidió una IA, a quién avisar al terminar.
    reply: Option<oneshot::Sender<Result<String, String>>>,
}

/// Animación de entrada en curso.
#[derive(Debug, Clone, Copy)]
pub struct Intro {
    pub start: Instant,
    /// La pantalla entera (al abrir) o solo el cuerpo (al entrar en una pestaña).
    pub whole: bool,
}

#[derive(Default)]
pub struct Palette {
    pub query: String,
    pub sel: usize,
    pub offset: usize,
    /// Elige un usuario de `App::login_pick` en vez de un comando.
    pub users: bool,
    /// Elige la BD de `App::db_pick` con la que correr Odoo.
    pub dbs: bool,
    /// Elige la BD de `App::connect_pick` a la que conectar.
    pub connect: bool,
}

/// BDs de un perfil para «Conectar» desde un Odoo que corre con todas.
pub struct ConnectPick {
    pub profile: Profile,
    pub dbs: Vec<String>,
}

/// Usuarios de una BD para «Conectar como…».
pub struct LoginPick {
    pub db: String,
    pub users: Vec<login::OdooUser>,
}

pub struct App {
    pub cfg: Config,
    pub cfg_path: PathBuf,
    pub profile: usize,
    /// Sube al cambiar de perfil: las respuestas de antes se descartan.
    generation: u64,
    pub theme: Theme,
    pub glyphs: &'static Glyphs,
    theme_stamp: Option<SystemTime>,
    pub tab: Tab,
    pub focus: Pane,
    pub hits: HitMap,
    press: Option<(u16, u16)>,
    drag_y: u16,
    pub hover: Option<Position>,
    pub help: bool,
    pub palette: Option<Palette>,
    pub login_pick: Option<LoginPick>,
    /// Opciones de «correr solo con…» desde Instancia; `None` = todas.
    pub db_pick: Vec<Option<String>>,
    pub connect_pick: Option<ConnectPick>,
    /// BD en la que se está creando una sesión («Conectar»).
    pub connecting: Option<String>,
    pub form: Option<Form>,
    pub confirm: Option<Confirm>,
    pub toast: Option<(String, Instant)>,
    /// Panel cuyo filtro se está escribiendo.
    pub filtering: Option<Pane>,
    tx: UnboundedSender<Ev>,
    pub busy: Option<Busy>,
    /// Progreso (0‥1) del trabajo en curso y el log al que pertenece.
    pub progress: Option<(Sink, f64)>,
    /// Bytes escritos de una salida sin total (un `pg_dump`).
    pub written: Option<u64>,
    pub spin: usize,
    ticks: u64,
    pub quit: bool,

    pub dbs: Vec<DbInfo>,
    pub dbs_loading: bool,
    pub dbs_err: Option<String>,
    pub db_list: ListState,
    pub db_log: LogView,

    pub backups: Vec<Backup>,
    pub backups_err: Option<String>,
    pub backup_list: ListState,
    pub restore_log: LogView,
    /// BD elegida con «Restaurar aquí» en la pestaña BDs.
    pub restore_target: Option<String>,

    pub inst_status: String,
    /// La BD con la que corre Odoo si se lanzó con una sola.
    pub inst_db: Option<String>,
    /// Todos los Odoo que corren en la máquina (cualquier perfil o externos).
    pub running: Vec<running::Running>,
    pub inst_log: LogView,
    logs_job: Option<CancellationToken>,
    /// Número del seguimiento de log en curso (los avisos de uno viejo se ignoran).
    logs_seq: u64,
    pub dev: bool,

    pub mod_db: Option<String>,
    pub modules: Vec<ModuleInfo>,
    pub mods_loading: bool,
    pub mods_err: Option<String>,
    pub mod_list: ListState,
    pub marks: BTreeSet<String>,
    /// Chip elegido en Módulos.
    pub mod_view: ModView,
    pub mod_log: LogView,

    pub prof_list: ListState,
    pub prof_log: LogView,
    /// Último pedido de una IA (para el indicador de la cabecera).
    pub ai_seen: Option<Instant>,
    /// La TUI atiende a la IA por el socket.
    pub ai_listening: bool,
    /// La animación en curso (ver `ui::intro`); `None` = ninguna.
    pub intro: Option<Intro>,
    /// `intro = false` en la config las desactiva.
    intro_on: bool,
    /// Pestañas ya vistas: la primera visita a cada una se anima.
    seen: Vec<Tab>,
    /// Favoritas y último uso de las BDs del perfil (ver `dbmarks`).
    pub db_marks: dbmarks::Marks,
    /// Cuándo cambió `dbs.json` al leerlo (otro proceso, p. ej. la IA, lo toca).
    marks_stamp: Option<SystemTime>,
    /// `false` en las pruebas: las marcas no se guardan en disco.
    persist_marks: bool,
    pub history: Vec<Entry>,

    /// Pid del daemon (`odotui daemon`) si corre.
    pub daemon_pid: Option<i32>,
    /// Lo último que escribió el daemon (estado de los entornos, web…).
    pub daemon: Option<server::Snapshot>,
    pub env_list: ListState,
    /// Builds del entorno seleccionado, el más reciente primero.
    pub builds: Vec<Build>,
    pub build_list: ListState,
    pub build_log: LogView,
    /// (entorno, build, líneas) del log mostrado: se relee solo si cambia.
    build_log_key: Option<(String, u64, usize)>,
    /// Cuándo cambió la config en el disco (la web también la toca).
    cfg_stamp: Option<SystemTime>,
    /// `false` en las pruebas: no se lee el daemon real de la máquina.
    live_server: bool,
    /// Ventana abierta con `psql` u `odoo shell`.
    pub term: Option<Term>,
    /// Cuántas se han abierto: el número de la próxima.
    terms: u64,
}

impl App {
    pub fn new(cfg: Config, cfg_path: PathBuf, tx: UnboundedSender<Ev>) -> Self {
        let theme = Theme::by_name(cfg.theme.as_deref());
        let profile = cfg.default_index();
        let intro_on = cfg.intro.unwrap_or(true);
        let intro = intro_on.then(|| Intro {
            start: Instant::now(),
            whole: true,
        });
        Self {
            theme,
            glyphs: if cfg.icons.unwrap_or(true) {
                &NERD
            } else {
                &PLAIN
            },
            theme_stamp: theme::omarchy_stamp(),
            profile,
            cfg,
            cfg_path,
            generation: 0,
            tab: Tab::Dbs,
            focus: Pane::DbList,
            hits: HitMap::default(),
            press: None,
            drag_y: 0,
            hover: None,
            help: false,
            palette: None,
            login_pick: None,
            db_pick: vec![],
            connect_pick: None,
            connecting: None,
            form: None,
            confirm: None,
            toast: None,
            filtering: None,
            tx,
            busy: None,
            progress: None,
            written: None,
            spin: 0,
            ticks: 0,
            quit: false,
            dbs: vec![],
            dbs_loading: false,
            dbs_err: None,
            db_list: ListState::default(),
            db_log: LogView::default(),
            backups: vec![],
            backups_err: None,
            backup_list: ListState::default(),
            restore_log: LogView::default(),
            restore_target: None,
            inst_status: "—".into(),
            inst_db: None,
            running: vec![],
            inst_log: LogView::default(),
            logs_job: None,
            logs_seq: 0,
            dev: true,
            mod_db: None,
            modules: vec![],
            mods_loading: false,
            mods_err: None,
            mod_list: ListState::default(),
            marks: BTreeSet::new(),
            mod_view: ModView::default(),
            mod_log: LogView::default(),
            prof_list: ListState {
                sel: profile,
                ..Default::default()
            },
            prof_log: LogView::default(),
            ai_seen: None,
            ai_listening: false,
            intro,
            intro_on,
            seen: vec![Tab::Dbs],
            db_marks: dbmarks::Marks::default(),
            marks_stamp: None,
            persist_marks: true,
            history: history::load(),
            daemon_pid: None,
            daemon: None,
            env_list: ListState::default(),
            builds: vec![],
            build_list: ListState::default(),
            build_log: LogView::default(),
            build_log_key: None,
            cfg_stamp: None,
            live_server: true,
            term: None,
            terms: 0,
        }
    }

    /// Con datos fijos para las pruebas de la interfaz: sin tareas, sin
    /// historial y con un tema e íconos que no dependen del sistema.
    #[cfg(test)]
    pub fn for_tests() -> Self {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let cfg = Config {
            theme: Some("tokyonight".into()),
            icons: Some(false),
            profiles: vec![Profile {
                name: "dev".into(),
                mode: crate::config::Mode::Local,
                pg_host: "localhost".into(),
                odoo_bin: "/opt/odoo/odoo-bin".into(),
                backups_dir: "/srv/backups".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut app = Self::new(cfg, PathBuf::from("/nonexistent/odotui.toml"), tx);
        app.history.clear();
        app.intro = None;
        app.intro_on = false;
        app.persist_marks = false;
        app.live_server = false;
        app.db_marks = dbmarks::Marks::default();
        let db = |name: &str, version: Option<&str>| DbInfo {
            name: name.into(),
            size: 50 << 20,
            owner: "odoo".into(),
            version: version.map(String::from),
        };
        app.dbs = vec![
            db("acme_prod", Some("17.0.1.3")),
            db("acme_staging", Some("17.0.1.3")),
            db("postgres", None),
        ];
        app.mod_db = Some("acme_prod".into());
        let m = |name: &str, state: &str, disk: Option<&str>| ModuleInfo {
            name: name.into(),
            state: state.into(),
            version: "17.0.1.0".into(),
            disk: disk.map(String::from),
            ..Default::default()
        };
        app.modules = vec![
            m("acme_ventas", "installed", Some("17.0.1.1")),
            m("base", "installed", None),
            m("sale", "installed", None),
        ];
        app.backups = vec![Backup {
            name: "acme_prod_2025-10-30.zip".into(),
            kind: restore::Kind::Zip,
            dump: Some(1 << 20),
            filestore: true,
            modified: None,
            manifest: None,
        }];
        app
    }

    /// Primera carga: sin perfiles se abre directamente el formulario.
    pub fn start(&mut self) {
        self.cfg_stamp = cfg_stamp(&self.cfg_path);
        self.refresh_server();
        self.reload_marks(true);
        self.refresh_running();
        if self.cfg.profiles.is_empty() {
            self.set_tab(Tab::Profiles);
            self.form = Some(Form::profile(None, &Profile::default()));
            self.toast("crea un perfil para empezar");
            return;
        }
        self.refresh_dbs();
        self.refresh_backups();
    }

    pub fn current(&self) -> Option<&Profile> {
        self.cfg.profiles.get(self.profile)
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn tx(&self, sink: Sink) -> Tx {
        Tx::new(self.tx.clone(), sink)
    }

    pub fn log_mut(&mut self, sink: Sink) -> &mut LogView {
        match sink {
            Sink::Dbs => &mut self.db_log,
            Sink::Restore => &mut self.restore_log,
            Sink::Instance => &mut self.inst_log,
            Sink::Modules => &mut self.mod_log,
            Sink::Profiles => &mut self.prof_log,
            Sink::Server => &mut self.build_log,
        }
    }

    fn pane_log(&mut self, pane: Pane) -> Option<&mut LogView> {
        Some(match pane {
            Pane::DbLog => &mut self.db_log,
            Pane::RestoreLog => &mut self.restore_log,
            Pane::InstanceLog => &mut self.inst_log,
            Pane::ModLog => &mut self.mod_log,
            Pane::BuildLog => &mut self.build_log,
            _ => return None,
        })
    }

    fn pane_list(&mut self, pane: Pane) -> Option<&mut ListState> {
        Some(match pane {
            Pane::DbList => &mut self.db_list,
            Pane::Backups => &mut self.backup_list,
            Pane::ModList => &mut self.mod_list,
            Pane::Profiles => &mut self.prof_list,
            Pane::Envs => &mut self.env_list,
            Pane::Builds => &mut self.build_list,
            _ => return None,
        })
    }

    pub fn filter_text(&self, pane: Pane) -> &str {
        match pane {
            Pane::DbList => &self.db_list.filter,
            Pane::Backups => &self.backup_list.filter,
            Pane::ModList => &self.mod_list.filter,
            Pane::DbLog => &self.db_log.filter,
            Pane::RestoreLog => &self.restore_log.filter,
            Pane::InstanceLog => &self.inst_log.filter,
            Pane::ModLog => &self.mod_log.filter,
            Pane::BuildLog => &self.build_log.filter,
            _ => "",
        }
    }

    fn filter_mut(&mut self, pane: Pane) -> Option<&mut String> {
        Some(match pane {
            Pane::DbList => &mut self.db_list.filter,
            Pane::Backups => &mut self.backup_list.filter,
            Pane::ModList => &mut self.mod_list.filter,
            Pane::DbLog => &mut self.db_log.filter,
            Pane::RestoreLog => &mut self.restore_log.filter,
            Pane::InstanceLog => &mut self.inst_log.filter,
            Pane::ModLog => &mut self.mod_log.filter,
            Pane::BuildLog => &mut self.build_log.filter,
            _ => return None,
        })
    }

    // ── filas visibles (índices tras el filtro) ──────────────────────────

    /// Filtradas; primero las favoritas y luego la usada más recientemente.
    pub fn db_rows(&self) -> Vec<usize> {
        let mut rows: Vec<usize> = (0..self.dbs.len())
            .filter(|&i| self.db_list.matches(&self.dbs[i].name))
            .collect();
        rows.sort_by(|&a, &b| self.db_marks.order(&self.dbs[a].name, &self.dbs[b].name));
        rows
    }

    /// Cambia las marcas (y las guarda); la BD seleccionada sigue siéndolo
    /// aunque cambie de puesto.
    fn edit_marks(&mut self, f: impl FnOnce(&mut dbmarks::Marks)) {
        let keep = self.selected_db().map(|d| d.name.clone());
        match self.current().map(|p| p.name.clone()) {
            Some(profile) if self.persist_marks => {
                self.db_marks = dbmarks::edit(&profile, f);
                self.marks_stamp = dbmarks::stamp();
            }
            _ => f(&mut self.db_marks),
        }
        if let Some(name) = keep {
            self.select_db(&name);
        }
    }

    fn select_db(&mut self, name: &str) {
        if let Some(pos) = self
            .db_rows()
            .iter()
            .position(|&i| self.dbs[i].name == name)
        {
            self.db_list.sel = pos;
        }
    }

    fn toggle_favorite(&mut self, db: &str) {
        let mut on = false;
        self.edit_marks(|m| on = m.toggle_favorite(db));
        self.toast(if on {
            format!("★ «{db}» es favorita")
        } else {
            format!("«{db}» ya no es favorita")
        });
    }

    /// Anota que se usó `db` (para el orden de la lista).
    fn touch_db(&mut self, db: &str, what: &str) {
        self.edit_marks(|m| m.touch(db, what));
    }

    /// Igual, en cualquier perfil.
    fn touch_db_of(&mut self, profile: &str, db: &str, what: &str) {
        if self.current().is_some_and(|c| c.name == profile) {
            self.touch_db(db, what);
        } else if self.persist_marks {
            dbmarks::touch(profile, db, what);
        }
    }

    fn profile_named(&self, name: &str) -> Option<&Profile> {
        self.cfg.profiles.iter().find(|p| p.name == name)
    }

    /// «Conectar» al Odoo de un perfil. Si corre con una sola BD, a esa; si
    /// corre con todas, a la única que haya o pregunta a cuál.
    fn connect_profile(&mut self, p: Profile, db: Option<String>) {
        if let Some(db) = db {
            self.touch_db_of(&p.name, &db, "conectar");
            return self.connect_to(p, db, None);
        }
        let mine = self.current().is_some_and(|c| c.name == p.name);
        if mine && !self.dbs.is_empty() {
            let dbs = self.odoo_dbs().iter().map(|s| s.to_string()).collect();
            return self.pick_connect(p, dbs);
        }
        self.toast(format!("buscando las BDs de «{}»…", p.name));
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let r = pg::list(&p)
                .await
                .map(|dbs| {
                    dbs.into_iter()
                        .filter(|d| d.version.is_some())
                        .map(|d| d.name)
                        .collect()
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Ev::ConnectDbs(p.name, r));
        });
    }

    /// Conecta a la única BD de Odoo o abre el selector (favoritas y recientes
    /// primero).
    fn pick_connect(&mut self, p: Profile, mut dbs: Vec<String>) {
        match dbs.len() {
            0 => self.toast(format!("«{}» no tiene BDs de Odoo", p.name)),
            1 => {
                let db = dbs.remove(0);
                self.touch_db_of(&p.name, &db, "conectar");
                self.connect_to(p, db, None);
            }
            _ => {
                let mine = self.current().is_some_and(|c| c.name == p.name);
                let marks = if mine || !self.persist_marks {
                    self.db_marks.clone()
                } else {
                    dbmarks::load(&p.name)
                };
                dbs.sort_by(|a, b| marks.order(a, b));
                self.connect_pick = Some(ConnectPick { profile: p, dbs });
                self.palette = Some(Palette {
                    connect: true,
                    ..Palette::default()
                });
            }
        }
    }

    /// Relee las marcas si otro las cambió (la IA, otra TUI).
    fn reload_marks(&mut self, force: bool) {
        if !self.persist_marks {
            return;
        }
        let stamp = dbmarks::stamp();
        if !force && stamp == self.marks_stamp {
            return;
        }
        let Some(profile) = self.current().map(|p| p.name.clone()) else {
            return;
        };
        let keep = self.selected_db().map(|d| d.name.clone());
        self.db_marks = dbmarks::load(&profile);
        self.marks_stamp = stamp;
        if let Some(name) = keep {
            self.select_db(&name);
        }
    }

    pub fn backup_rows(&self) -> Vec<usize> {
        (0..self.backups.len())
            .filter(|&i| self.backup_list.matches(&self.backups[i].name))
            .collect()
    }

    fn set_mod_view(&mut self, v: ModView) {
        self.mod_view = v;
        self.focus = Pane::ModList;
        self.mod_list.sel = 0;
        self.mod_list.offset = 0;
    }

    /// Si `m` entra en el chip elegido.
    pub fn in_view(&self, m: &ModuleInfo, view: ModView) -> bool {
        match view {
            ModView::All => true,
            ModView::Installed => m.state == "installed",
            ModView::Own => m.disk.is_some(),
            ModView::Changed => m.changed(),
            ModView::Available => m.state == "uninstalled",
        }
    }

    /// Los del chip que coinciden con la búsqueda; con búsqueda, los mejores
    /// primero (ver `ModuleInfo::score`).
    pub fn module_rows(&self) -> Vec<usize> {
        let words = modules::search_words(&self.mod_list.filter);
        let mut rows: Vec<(u8, usize)> = (0..self.modules.len())
            .filter(|&i| self.in_view(&self.modules[i], self.mod_view))
            .filter_map(|i| Some((self.modules[i].score(&words)?, i)))
            .collect();
        rows.sort_by(|a, b| (a.0, &self.modules[a.1].name).cmp(&(b.0, &self.modules[b.1].name)));
        rows.into_iter().map(|(_, i)| i).collect()
    }

    fn rows_len(&self, pane: Pane) -> usize {
        match pane {
            Pane::DbList => self.db_rows().len(),
            Pane::Backups => self.backup_rows().len(),
            Pane::ModList => self.module_rows().len(),
            Pane::Profiles => self.cfg.profiles.len(),
            Pane::Envs => self.cfg.envs.len(),
            Pane::Builds => self.builds.len(),
            _ => 0,
        }
    }

    pub fn selected_db(&self) -> Option<&DbInfo> {
        self.db_rows().get(self.db_list.sel).map(|&i| &self.dbs[i])
    }

    pub fn selected_backup(&self) -> Option<&Backup> {
        self.backup_rows()
            .get(self.backup_list.sel)
            .map(|&i| &self.backups[i])
    }

    pub fn selected_module(&self) -> Option<&ModuleInfo> {
        self.module_rows()
            .get(self.mod_list.sel)
            .map(|&i| &self.modules[i])
    }

    pub fn selected_env(&self) -> Option<&Env> {
        self.cfg.envs.get(self.env_list.sel)
    }

    pub fn selected_build(&self) -> Option<&Build> {
        self.builds.get(self.build_list.sel)
    }

    pub fn odoo_dbs(&self) -> Vec<&str> {
        self.dbs
            .iter()
            .filter(|d| d.version.is_some())
            .map(|d| d.name.as_str())
            .collect()
    }

    // ── carga de datos ───────────────────────────────────────────────────

    pub fn refresh_dbs(&mut self) {
        let Some(p) = self.current().cloned() else {
            return;
        };
        self.dbs_loading = true;
        let (tx, g) = (self.tx.clone(), self.generation);
        tokio::spawn(async move {
            let r = pg::list(&p).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(Ev::Dbs(g, r));
        });
    }

    pub fn refresh_backups(&mut self) {
        let Some(p) = self.current().cloned() else {
            return;
        };
        let (tx, g) = (self.tx.clone(), self.generation);
        tokio::spawn(async move {
            let r = restore::list(&p.backups_dir)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Ev::Backups(g, r));
        });
    }

    pub fn refresh_modules(&mut self) {
        let (Some(p), Some(db)) = (self.current().cloned(), self.mod_db.clone()) else {
            return;
        };
        self.mods_loading = true;
        let (tx, g) = (self.tx.clone(), self.generation);
        tokio::spawn(async move {
            let r = modules::list(&p, &db).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(Ev::Modules(g, db, r));
        });
    }

    pub fn refresh_running(&mut self) {
        let (tx, profiles) = (self.tx.clone(), self.cfg.profiles.clone());
        tokio::spawn(async move {
            let r = running::scan(&profiles).await;
            let _ = tx.send(Ev::Running(r));
        });
    }

    pub fn refresh_status(&mut self) {
        let Some(p) = self.current().cloned() else {
            return;
        };
        let (tx, g) = (self.tx.clone(), self.generation);
        tokio::spawn(async move {
            let s = instance::status(&p).await;
            let db = instance::running_db(&p);
            let _ = tx.send(Ev::Status(g, s, db));
        });
    }

    /// El daemon, los builds del entorno seleccionado y el log del build
    /// seleccionado: son archivos pequeños, se leen aquí mismo.
    pub fn refresh_server(&mut self) {
        if !self.live_server {
            return;
        }
        self.daemon_pid = server::pid();
        self.daemon = self.daemon_pid.and_then(|_| server::snapshot());
        self.env_list.clamp(self.cfg.envs.len());
        let Some(env) = self.selected_env().map(|e| e.name.clone()) else {
            self.builds.clear();
            self.build_log.clear();
            self.build_log_key = None;
            return;
        };
        let keep = self.selected_build().map(|b| b.id);
        self.builds = server::builds::load(&env);
        if let Some(id) = keep
            && let Some(pos) = self.builds.iter().position(|b| b.id == id)
        {
            self.build_list.sel = pos;
        }
        self.build_list.clamp(self.builds.len());
        let Some(id) = self.selected_build().map(|b| b.id) else {
            self.build_log.clear();
            self.build_log_key = None;
            return;
        };
        let lines = server::builds::read_log(&env, id, 3000);
        let key = Some((env, id, lines.len()));
        if key != self.build_log_key {
            let same_build = self
                .build_log_key
                .as_ref()
                .zip(key.as_ref())
                .is_some_and(|(a, b)| a.0 == b.0 && a.1 == b.1);
            let (follow, offset) = (self.build_log.follow, self.build_log.offset);
            self.build_log.clear();
            for l in lines {
                self.build_log.push(l);
            }
            if same_build {
                self.build_log.follow = follow;
                self.build_log.offset = offset;
            }
            self.build_log_key = key;
        }
    }

    /// La web cambia la config (casillas de los entornos) y otra TUI, el tema:
    /// se releen los entornos, el servidor y el tema si el archivo cambió y no hay nada a medias.
    fn reload_cfg_if_changed(&mut self) {
        let stamp = cfg_stamp(&self.cfg_path);
        if stamp == self.cfg_stamp || self.form.is_some() {
            return;
        }
        self.cfg_stamp = stamp;
        if let Ok(disk) = Config::load(&self.cfg_path) {
            self.cfg.envs = disk.envs;
            self.cfg.server = disk.server;
            if disk.theme != self.cfg.theme {
                self.theme = Theme::by_name(disk.theme.as_deref());
                self.cfg.theme = disk.theme;
            }
            self.env_list.clamp(self.cfg.envs.len());
        }
    }

    /// «Conectar»: crea la sesión en segundo plano (`odoo shell` tarda unos
    /// segundos) y abre el navegador ya dentro.
    fn connect(&mut self, db: String, uid: Option<i64>) {
        let Some(p) = self.current().cloned() else {
            return;
        };
        self.connect_to(p, db, uid);
    }

    /// «Conectar» con cualquier perfil (p. ej. el de un Odoo que corre aunque
    /// no sea el activo).
    fn connect_to(&mut self, p: Profile, db: String, uid: Option<i64>) {
        if let Some(other) = &self.connecting {
            return self.toast(format!("ya estoy conectando a «{other}»"));
        }
        let mine = self.current().is_some_and(|c| c.name == p.name);
        if mine && self.inst_status == "detenido" {
            self.toast(format!(
                "conectando a «{db}»… (Odoo está detenido: inícialo con s en Instancia)"
            ));
        } else {
            self.toast(format!("conectando a «{db}»…"));
        }
        self.connecting = Some(db.clone());
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let r = login::connect(&p, &db, uid, true)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Ev::Login(r));
        });
    }

    /// Sigue el log de Odoo (docker logs -f o tail -F del log local).
    fn start_logs(&mut self) {
        let Some(p) = self.current().cloned() else {
            return;
        };
        if self.logs_job.is_some() || p.is_docker() && p.odoo_container.is_empty() {
            return;
        }
        if !p.is_docker() && !instance::log_path(&p).exists() {
            return;
        }
        let Ok(spec) = instance::follow(&p) else {
            return;
        };
        let cancel = CancellationToken::new();
        self.logs_job = Some(cancel.clone());
        self.logs_seq += 1;
        let tx = self.tx(Sink::Instance);
        let g = self.logs_seq;
        tokio::spawn(async move {
            if let Err(e) = exec::stream(&spec, None, &tx, &cancel, Stop::Kill).await
                && !cancel.is_cancelled()
            {
                tx.log(format!("✗ {e:#}"));
            }
            tx.send(Ev::LogsEnded(g));
        });
    }

    fn stop_logs(&mut self) {
        if let Some(c) = self.logs_job.take() {
            c.cancel();
        }
    }

    /// Lanza un trabajo de escritura; devuelve `false` si ya había otro.
    fn spawn_busy<F, Fut>(&mut self, sink: Sink, label: impl Into<String>, f: F) -> bool
    where
        F: FnOnce(Tx, CancellationToken) -> Fut,
        Fut: Future<Output = anyhow::Result<String>> + Send + 'static,
    {
        if let Some(b) = &self.busy {
            let msg = format!("espera: {} en curso", b.label);
            self.toast(msg);
            return false;
        }
        let cancel = CancellationToken::new();
        let tx = self.tx(sink);
        let fut = f(tx.clone(), cancel.clone());
        self.busy = Some(Busy {
            sink,
            label: label.into(),
            cancel,
            started: Instant::now(),
            restore: None,
            reply: None,
        });
        tokio::spawn(async move {
            let r = fut.await.map_err(|e| format!("{e:#}"));
            tx.send(Ev::Done(sink, r));
        });
        true
    }

    // ── eventos de las tareas ────────────────────────────────────────────

    pub fn on_ev(&mut self, ev: Ev) {
        match ev {
            Ev::Log(sink, line) => self.log_mut(sink).push(line),
            Ev::Progress(sink, p) => self.progress = Some((sink, p)),
            Ev::Written(_, n) => self.written = Some(n),
            Ev::Done(sink, r) => self.on_done(sink, r),
            Ev::Dbs(g, r) if g == self.generation => {
                self.dbs_loading = false;
                match r {
                    Ok(dbs) => {
                        // Conserva la BD seleccionada aunque cambie el orden.
                        let keep = self.selected_db().map(|d| d.name.clone());
                        self.dbs = dbs;
                        self.dbs_err = None;
                        if let Some(name) = keep
                            && let Some(pos) = self
                                .db_rows()
                                .iter()
                                .position(|&i| self.dbs[i].name == name)
                        {
                            self.db_list.sel = pos;
                        }
                        let n = self.db_rows().len();
                        self.db_list.clamp(n);
                        let odoo = self.odoo_dbs();
                        if self.mod_db.as_deref().is_none_or(|d| !odoo.contains(&d)) {
                            self.mod_db = odoo.first().map(|s| s.to_string());
                            self.modules.clear();
                            self.marks.clear();
                            if self.tab == Tab::Modules {
                                self.refresh_modules();
                            }
                        }
                    }
                    Err(e) => {
                        self.dbs.clear();
                        self.dbs_err = Some(e);
                    }
                }
            }
            Ev::Backups(g, r) if g == self.generation => match r {
                Ok(b) => {
                    self.backups = b;
                    self.backups_err = None;
                    let n = self.backup_rows().len();
                    self.backup_list.clamp(n);
                }
                Err(e) => {
                    self.backups.clear();
                    self.backups_err = Some(e);
                }
            },
            Ev::Modules(g, db, r)
                if g == self.generation && self.mod_db.as_deref() == Some(&db) =>
            {
                self.mods_loading = false;
                match r {
                    Ok(m) => {
                        self.modules = m;
                        self.mods_err = None;
                        let n = self.module_rows().len();
                        self.mod_list.clamp(n);
                    }
                    Err(e) => {
                        self.modules.clear();
                        self.mods_err = Some(e);
                    }
                }
            }
            Ev::Status(g, s, db) if g == self.generation => {
                self.inst_status = s;
                self.inst_db = db;
            }
            Ev::LogsEnded(seq) if seq == self.logs_seq => self.logs_job = None,
            Ev::Ai(req) => self.on_ai(req),
            Ev::Running(r) => self.running = r,
            Ev::LoginUsers(g, db, r) if g == self.generation => match r {
                Ok(users) if users.is_empty() => {
                    self.toast(format!("«{db}» no tiene usuarios activos"))
                }
                Ok(users) => {
                    self.login_pick = Some(LoginPick { db, users });
                    self.palette = Some(Palette {
                        users: true,
                        ..Palette::default()
                    });
                }
                Err(e) => self.toast(format!("✗ {e}")),
            },
            Ev::ConnectDbs(profile, r) => match r {
                Ok(dbs) => {
                    if let Some(p) = self.profile_named(&profile).cloned() {
                        self.pick_connect(p, dbs);
                    }
                }
                Err(e) => self.toast(format!("✗ BDs de «{profile}»: {e}")),
            },
            Ev::TermOutput => {}
            Ev::TermExit(id, failed) => {
                if let Some(t) = self.term.as_mut().filter(|t| t.id == id) {
                    match failed {
                        // Se queda a la vista: suele ser por qué no conectó.
                        Some(why) => t.failed = Some(why),
                        None => {
                            let label = t.label.clone();
                            self.term = None;
                            self.toast(format!("saliste de {label}"));
                        }
                    }
                }
            }
            Ev::Login(r) => {
                self.connecting = None;
                match r {
                    Ok(msg) => self.toast(msg.split(':').next().unwrap_or(&msg).to_string()),
                    Err(e) => self.toast(format!("✗ {e}")),
                }
            }
            _ => {}
        }
    }

    fn on_done(&mut self, sink: Sink, r: Result<String, String>) {
        let mut busy = self.busy.take();
        let reply = busy.as_mut().and_then(|b| b.reply.take());
        let from_ai = reply.is_some();
        // El resultado de una IA trae además un resumen del log: aquí basta
        // la primera línea, el log ya está en pantalla.
        let first = first_line(&r);
        let mark = if r.is_ok() { "✓" } else { "✗" };
        let ai = if from_ai { "IA: " } else { "" };
        if busy
            .as_ref()
            .is_some_and(|b| b.started.elapsed() > NOTIFY_AFTER)
        {
            crate::clip::notify("odotui", &format!("{mark} {ai}{first}"));
        }
        self.log_mut(sink).push(format!("{mark} {ai}{first}"));
        self.toast(format!("{mark} {ai}{first}"));
        if let Some(tx) = reply {
            let _ = tx.send(r.clone());
        }
        match sink {
            Sink::Restore => {
                if r.is_err() {
                    self.progress = None;
                }
                if let Some((backup, db)) = busy.and_then(|b| b.restore) {
                    let profile = self.current().map(|p| p.name.clone()).unwrap_or_default();
                    history::push(
                        &mut self.history,
                        Entry {
                            at: chrono::Local::now(),
                            profile,
                            backup,
                            db,
                            ok: r.is_ok(),
                            message: format!("{ai}{first}"),
                        },
                    );
                }
                self.refresh_dbs();
            }
            Sink::Dbs => {
                // El progreso de un backup no se queda en pantalla.
                if self.progress.is_some_and(|(s, _)| s == Sink::Dbs) {
                    self.progress = None;
                }
                self.written = None;
                self.refresh_dbs();
                self.refresh_backups();
            }
            Sink::Modules => {
                self.refresh_modules();
                // Una IA decide sola si reinicia; al usuario se le pregunta.
                if r.is_ok() && !from_ai && self.inst_status == "running" {
                    self.confirm = Some(Confirm {
                        message:
                            "Módulos listos. ¿Reiniciar la instancia para cargar el código nuevo?"
                                .into(),
                        then: Pending::RestartInstance,
                    });
                }
            }
            Sink::Instance => {
                self.refresh_status();
                self.refresh_running();
                // `docker logs -f` termina al parar el contenedor: hay que
                // volver a engancharse. En local `tail -F` sigue solo.
                if self.current().is_some_and(Profile::is_docker) {
                    self.stop_logs();
                }
                self.start_logs();
            }
            Sink::Profiles => {}
            Sink::Server => self.refresh_server(),
        }
    }

    // ── acciones ─────────────────────────────────────────────────────────

    pub fn set_tab(&mut self, tab: Tab) {
        if self.intro_on && !self.seen.contains(&tab) {
            self.seen.push(tab);
            self.intro = Some(Intro {
                start: Instant::now(),
                whole: false,
            });
        }
        self.tab = tab;
        self.focus = tab.panes()[0];
        self.filtering = None;
        match tab {
            Tab::Instance => {
                self.refresh_status();
                self.start_logs();
            }
            Tab::Modules if self.modules.is_empty() && !self.mods_loading => {
                if self.dbs.is_empty() {
                    self.refresh_dbs();
                } else {
                    self.refresh_modules();
                }
            }
            Tab::Restore if self.backups.is_empty() => self.refresh_backups(),
            Tab::Server => self.refresh_server(),
            _ => {}
        }
    }

    fn switch_profile(&mut self, i: usize) {
        if i >= self.cfg.profiles.len() || i == self.profile && !self.dbs.is_empty() {
            return;
        }
        if self.busy.is_some() {
            return self.toast("espera a que termine la tarea en curso");
        }
        self.stop_logs();
        self.profile = i;
        self.generation += 1;
        self.dbs.clear();
        self.dbs_err = None;
        self.backups.clear();
        self.backups_err = None;
        self.modules.clear();
        self.marks.clear();
        self.mod_db = None;
        self.inst_status = "—".into();
        self.inst_db = None;
        self.inst_log.clear();
        self.restore_target = None;
        let name = self.cfg.profiles[i].name.clone();
        self.db_list.sel = 0;
        self.reload_marks(true);
        self.toast(format!("perfil: {name}"));
        self.refresh_dbs();
        self.refresh_backups();
        if self.tab == Tab::Instance {
            self.refresh_status();
            self.start_logs();
        }
    }

    pub fn apply(&mut self, a: Action) {
        match a {
            Action::Tab(t) => self.set_tab(t),
            Action::NextProfile => {
                let n = self.cfg.profiles.len();
                if n > 0 {
                    self.switch_profile((self.profile + 1) % n);
                }
            }
            Action::UseProfile(i) => self.switch_profile(i),
            Action::DayNight => {
                let name = Theme::toggled(self.cfg.theme.as_deref());
                self.theme = Theme::by_name(Some(&name));
                self.cfg.theme = Some(name);
                self.save_cfg(if self.theme.light {
                    "versión de día"
                } else {
                    "versión de noche"
                });
            }
            Action::Row(pane, i) => self.click_row(pane, i),
            Action::Toggle(Pane::ModList, i) => {
                self.focus = Pane::ModList;
                self.mod_list.sel = i;
                self.toggle_mark();
            }
            Action::Toggle(Pane::DbList, i) => {
                self.focus = Pane::DbList;
                self.db_list.sel = i;
                if let Some(db) = self.selected_db().map(|d| d.name.clone()) {
                    self.toggle_favorite(&db);
                }
            }
            Action::Toggle(..) => {}
            Action::ModView(v) => self.set_mod_view(v),
            Action::Focus(p) => self.focus = p,
            Action::Filter(p) => {
                self.focus = p;
                self.filtering = Some(p);
            }
            Action::LogLine(pane, i) => {
                self.focus = pane;
                if let Some(text) = self.pane_log(pane).and_then(|l| l.block_at(i)) {
                    self.copy_error(&text);
                }
            }
            Action::Cmd(c) => self.cmd(c),
            Action::OpenRunning(i) => {
                if let Some(r) = self.running.get(i) {
                    let url = r.url();
                    match login::open_browser(&url) {
                        Ok(_) => self.toast(format!("abriendo {url}")),
                        Err(e) => self.toast(format!("✗ {e}")),
                    }
                }
            }
            Action::ConnectRunning(i) => {
                let Some(r) = self.running.get(i).cloned() else {
                    return;
                };
                let Some(p) = r
                    .profile
                    .as_deref()
                    .and_then(|n| self.profile_named(n))
                    .cloned()
                else {
                    return self.toast(format!(
                        "no sé de qué perfil es «{}»: usa «abrir» y entra a mano",
                        r.who()
                    ));
                };
                self.connect_profile(p, r.db);
            }
            Action::ConnectDb(i) => {
                if let Some(pick) = self.connect_pick.take()
                    && let Some(db) = pick.dbs.get(i).cloned()
                {
                    self.touch_db_of(&pick.profile.name, &db, "conectar");
                    self.connect_to(pick.profile, db, None);
                }
            }
            Action::RunDb(i) => {
                if let (Some(choice), Some(p)) =
                    (self.db_pick.get(i).cloned(), self.current().cloned())
                {
                    self.run_only(choice, &p);
                }
            }
            Action::LoginAs(i) => {
                if let Some(pick) = &self.login_pick
                    && let Some(u) = pick.users.get(i)
                {
                    let (db, id) = (pick.db.clone(), u.id);
                    let what = format!("conectar como {}", u.login);
                    self.touch_db(&db, &what);
                    self.connect(db, Some(id));
                }
            }
            Action::Help => self.help = !self.help,
            Action::Palette => {
                self.palette = match self.palette {
                    Some(_) => None,
                    None => Some(Palette::default()),
                }
            }
            Action::Close => {
                // Cierra la capa de más arriba.
                if self.confirm.is_some() {
                    self.confirm = None;
                } else if let Some(t) = self.term.take() {
                    t.close();
                } else if self.palette.is_some() {
                    self.palette = None;
                } else if self.help {
                    self.help = false;
                } else {
                    self.filtering = None;
                }
            }
            Action::Quit => self.request_quit(),
            Action::Block => {}
            Action::FormFocus(i) => {
                if let Some(f) = &mut self.form {
                    f.focus_field(i);
                }
            }
            Action::FormPrev(i) => {
                if let Some(f) = &mut self.form {
                    f.cycle(i, -1);
                }
            }
            Action::FormNext(i) => {
                if let Some(f) = &mut self.form {
                    f.cycle(i, 1);
                }
            }
            Action::FormSave => self.save_form(),
            Action::FormCancel => self.form = None,
            Action::ConfirmYes => {
                if let Some(c) = self.confirm.take() {
                    self.run_pending(c.then);
                }
            }
            Action::ConfirmNo => self.confirm = None,
        }
    }

    fn request_quit(&mut self) {
        if self.busy.is_some() {
            self.confirm = Some(Confirm {
                message: "Hay una tarea en curso; salir la cancela. ¿Salir?".into(),
                then: Pending::Quit,
            });
        } else {
            self.quit = true;
        }
    }

    fn click_row(&mut self, pane: Pane, i: usize) {
        if pane == Pane::Palette {
            let items = self.palette_items();
            if let Some((_, a)) = items.get(i) {
                let a = *a;
                self.palette = None;
                self.apply(a);
            }
            return;
        }
        let was = self.focus == pane;
        self.focus = pane;
        let Some(list) = self.pane_list(pane) else {
            return;
        };
        if was && list.sel == i {
            self.activate(pane);
        } else {
            list.sel = i;
            self.after_select(pane);
        }
    }

    /// Elegir otro entorno u otro build cambia lo que se ve a la derecha.
    fn after_select(&mut self, pane: Pane) {
        match pane {
            Pane::Envs => {
                self.build_list = ListState::default();
                self.refresh_server();
            }
            Pane::Builds => {
                self.build_log.follow = true;
                self.refresh_server();
            }
            _ => {}
        }
    }

    /// Enter / segundo clic sobre la fila seleccionada.
    fn activate(&mut self, pane: Pane) {
        match pane {
            Pane::DbList => self.cmd(Cmd::DbModules),
            Pane::Backups => self.cmd(Cmd::Restore),
            Pane::ModList => self.toggle_mark(),
            Pane::Profiles => self.cmd(Cmd::ProfUse),
            Pane::Envs => self.focus = Pane::Builds,
            Pane::Builds => self.focus = Pane::BuildLog,
            _ => {}
        }
    }

    fn toggle_mark(&mut self) {
        if let Some(m) = self.selected_module().map(|m| m.name.clone())
            && !self.marks.remove(&m)
        {
            self.marks.insert(m);
        }
    }

    fn cmd(&mut self, c: Cmd) {
        let Some(p) = self.current().cloned() else {
            // Sin perfiles solo tiene sentido crear uno.
            if c == Cmd::ProfNew {
                self.form = Some(Form::profile(None, &Profile::default()));
            } else {
                self.set_tab(Tab::Profiles);
                self.toast("primero crea un perfil");
            }
            return;
        };
        match c {
            Cmd::Refresh => match self.tab {
                Tab::Dbs => self.refresh_dbs(),
                Tab::Restore => self.refresh_backups(),
                Tab::Instance => self.refresh_status(),
                Tab::Modules => {
                    if self.dbs.is_empty() {
                        self.refresh_dbs();
                    }
                    self.refresh_modules();
                }
                Tab::Profiles => {}
                Tab::Server => self.refresh_server(),
            },
            Cmd::Cancel => match &self.busy {
                Some(b) => {
                    b.cancel.cancel();
                    self.toast("cancelando…");
                }
                None => self.toast("no hay nada en curso"),
            },
            Cmd::Follow => {
                if let Some(l) = self.pane_log(self.focus_log()) {
                    l.follow = !l.follow;
                }
            }
            Cmd::ClearLog => {
                if let Some(l) = self.pane_log(self.focus_log()) {
                    l.clear();
                }
            }
            Cmd::DbDrop => {
                if let Some(db) = self.selected_db().map(|d| d.name.clone()) {
                    self.confirm = Some(Confirm {
                        message: format!(
                            "Se borrará la BD «{db}» y su filestore. No se puede deshacer."
                        ),
                        then: Pending::DropDb(db),
                    });
                }
            }
            Cmd::DbDuplicate => {
                if let Some(db) = self.selected_db() {
                    self.form = Some(Form::duplicate(&db.name));
                }
            }
            Cmd::DbRename => {
                if let Some(db) = self.selected_db() {
                    self.form = Some(Form::rename(&db.name));
                }
            }
            Cmd::DbNeutralize => {
                if let Some(db) = self.selected_db() {
                    self.form = Some(Form::neutralize(&db.name));
                }
            }
            Cmd::DbShell | Cmd::DbPsql => {
                let Some(db) = self.selected_db().cloned() else {
                    return;
                };
                let (what, spec) = if c == Cmd::DbShell {
                    if db.version.is_none() {
                        return self.toast("no es una BD de Odoo");
                    }
                    let spec = modules::odoo_sub(&p, Some("shell"))
                        .map(|s| s.args(["-d", &db.name, "--no-http"]));
                    ("odoo shell", spec.map_err(|e| e.to_string()))
                } else {
                    ("psql", Ok(pg::psql(&p, &db.name)))
                };
                self.terms += 1;
                let label = format!("{what} en «{}»", db.name);
                match spec.and_then(|s| Term::open(self.terms, label, &s, self.tx.clone())) {
                    Ok(t) => {
                        self.touch_db(&db.name, what);
                        self.term = Some(t);
                    }
                    Err(e) => self.toast(format!("✗ {what}: {e}")),
                }
            }
            Cmd::CopyError => {
                let last = self.pane_log(self.focus_log()).and_then(|l| l.last_block());
                match last {
                    Some(text) => self.copy_error(&text),
                    None => self.toast("no hay errores en el log"),
                }
            }
            Cmd::ErrorsOnly => {
                if let Some(l) = self.pane_log(self.focus_log()) {
                    l.errors_only = !l.errors_only;
                    l.follow = true;
                    let on = l.errors_only;
                    self.toast(if on { "solo errores" } else { "todo el log" });
                }
            }
            Cmd::DbBackup => {
                if let Some(db) = self.selected_db() {
                    self.form = Some(Form::backup(&db.name));
                }
            }
            Cmd::DbRestoreHere => {
                if let Some(db) = self.selected_db().map(|d| d.name.clone()) {
                    self.toast(format!("elige el backup para «{db}»"));
                    self.restore_target = Some(db);
                    self.set_tab(Tab::Restore);
                }
            }
            Cmd::DbModules => {
                if let Some(db) = self.selected_db() {
                    if db.version.is_none() {
                        return self.toast("no es una BD de Odoo");
                    }
                    let db = db.name.clone();
                    if self.mod_db.as_deref() != Some(&db) {
                        self.mod_db = Some(db);
                        self.modules.clear();
                        self.marks.clear();
                        self.mod_list = ListState::default();
                    }
                    self.set_tab(Tab::Modules);
                    self.refresh_modules();
                }
            }
            Cmd::Restore => self.open_restore(),
            Cmd::InstStart | Cmd::InstStop | Cmd::InstRestart => self.instance_cmd(c, &p),
            Cmd::InstLogs => {
                if self.logs_job.is_some() {
                    self.stop_logs();
                    self.toast("logs pausados");
                } else {
                    self.start_logs();
                    if self.logs_job.is_none() {
                        self.toast("todavía no hay log: inicia Odoo");
                    }
                }
            }
            Cmd::InstDev => {
                self.dev = !self.dev;
                let state = if self.dev { "activado" } else { "desactivado" };
                self.toast(format!("--dev=all {state} (al próximo inicio)"));
            }
            Cmd::InstConnect => {
                let db = self.inst_db.clone();
                self.connect_profile(p, db);
            }
            Cmd::InstOpen => {
                let url = p.url().to_string();
                match login::open_browser(&url) {
                    Ok(_) => self.toast(format!("abriendo {url}")),
                    Err(e) => self.toast(format!("✗ {e}")),
                }
            }
            Cmd::DbFavorite => {
                if let Some(db) = self.selected_db().map(|d| d.name.clone()) {
                    self.toggle_favorite(&db);
                }
            }
            Cmd::DbRunOnly => {
                let Some(db) = self.selected_db().cloned() else {
                    return;
                };
                if db.version.is_none() {
                    return self.toast("no es una BD de Odoo");
                }
                self.run_only(Some(db.name), &p);
            }
            Cmd::InstRunOnly => {
                if p.is_docker() {
                    return self.toast("solo en perfiles local: en docker va en el compose");
                }
                // La que corre sola primero, luego las demás de Odoo y al
                // final «todas».
                let mut pick: Vec<Option<String>> = vec![];
                if let Some(db) = &self.inst_db {
                    pick.push(Some(db.clone()));
                }
                // Las demás: favoritas y recientes primero, como en BDs.
                let mut others = self.odoo_dbs();
                others.sort_by(|a, b| self.db_marks.order(a, b));
                for db in others {
                    if self.inst_db.as_deref() != Some(db) {
                        pick.push(Some(db.to_string()));
                    }
                }
                if pick.is_empty() {
                    return self.toast("no hay BDs de Odoo en este perfil");
                }
                pick.push(None);
                self.db_pick = pick;
                self.palette = Some(Palette {
                    dbs: true,
                    ..Palette::default()
                });
            }
            Cmd::InstAllDbs => self.run_only(None, &p),
            Cmd::DbLogin | Cmd::DbLoginAs => {
                let Some(db) = self.selected_db().cloned() else {
                    return;
                };
                if db.version.is_none() {
                    return self.toast("no es una BD de Odoo");
                }
                if c == Cmd::DbLogin {
                    self.touch_db(&db.name, "conectar");
                    return self.connect(db.name, None);
                }
                let (tx, g) = (self.tx.clone(), self.generation);
                tokio::spawn(async move {
                    let r = login::users(&p, &db.name)
                        .await
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Ev::LoginUsers(g, db.name, r));
                });
            }
            Cmd::ModDb(dir) => {
                let dbs: Vec<String> = self.odoo_dbs().iter().map(|s| s.to_string()).collect();
                if dbs.is_empty() {
                    return self.toast("no hay BDs de Odoo");
                }
                let cur = self
                    .mod_db
                    .as_ref()
                    .and_then(|d| dbs.iter().position(|x| x == d))
                    .unwrap_or(0) as i32;
                let next = (cur + i32::from(dir)).rem_euclid(dbs.len() as i32) as usize;
                self.mod_db = Some(dbs[next].clone());
                self.modules.clear();
                self.marks.clear();
                self.mod_list = ListState::default();
                self.refresh_modules();
            }
            Cmd::ModToggle => self.toggle_mark(),
            Cmd::ModClear => self.marks.clear(),
            Cmd::ModNextView => self.set_mod_view(self.mod_view.next()),
            Cmd::ModSearch => {
                if self.tab != Tab::Modules {
                    self.set_tab(Tab::Modules);
                }
                self.apply(Action::Filter(Pane::ModList));
            }
            Cmd::ModUpdateChanged => {
                let names: Vec<String> = self
                    .modules
                    .iter()
                    .filter(|m| m.changed())
                    .map(|m| m.name.clone())
                    .collect();
                if names.is_empty() {
                    return self.toast(if p.addons_host().is_empty() {
                        "configura «Addons en el host» en el perfil para ver los cambios"
                    } else {
                        "ningún addon propio cambió"
                    });
                }
                self.run_modules(&p, false, names);
            }
            Cmd::ModUninstall => {
                let Some(db) = self.mod_db.clone() else {
                    return self.toast("elige una BD");
                };
                let names = self.picked_modules();
                if names.is_empty() {
                    return self.toast("marca algún módulo (Espacio)");
                }
                self.confirm = Some(Confirm {
                    message: format!(
                        "Se desinstalará {} de «{db}», con sus datos y vistas. ¿Seguir?",
                        names.join(", ")
                    ),
                    then: Pending::Uninstall(db, names),
                });
            }
            Cmd::ModInstall | Cmd::ModUpdate => {
                let names = self.picked_modules();
                if names.is_empty() {
                    return self.toast("marca algún módulo (Espacio)");
                }
                self.run_modules(&p, c == Cmd::ModInstall, names);
            }
            Cmd::ProfNew => {
                self.form = Some(Form::profile(None, &Profile::default()));
            }
            Cmd::ProfEdit => {
                let i = self.prof_list.sel;
                if let Some(pr) = self.cfg.profiles.get(i) {
                    self.form = Some(Form::profile(Some(i), pr));
                }
            }
            Cmd::ProfDelete => {
                let i = self.prof_list.sel;
                if let Some(pr) = self.cfg.profiles.get(i) {
                    self.confirm = Some(Confirm {
                        message: format!("¿Borrar el perfil «{}»? (las BDs no se tocan)", pr.name),
                        then: Pending::DeleteProfile(i),
                    });
                }
            }
            Cmd::ProfDefault => {
                let i = self.prof_list.sel;
                if let Some(pr) = self.cfg.profiles.get(i) {
                    self.cfg.default_profile = Some(pr.name.clone());
                    self.save_cfg("perfil por defecto guardado");
                }
            }
            Cmd::ProfUse => self.switch_profile(self.prof_list.sel),
            Cmd::ProfTest => {
                let Some(pr) = self.cfg.profiles.get(self.prof_list.sel).cloned() else {
                    return;
                };
                self.prof_log.clear();
                self.spawn_busy(Sink::Profiles, format!("probando {}", pr.name), {
                    move |tx, _| async move { test_profile(&pr, &tx).await }
                });
            }
            c => self.server_cmd(c, &p),
        }
    }

    /// Pestaña Servidor: el daemon, la web y los entornos.
    fn server_cmd(&mut self, c: Cmd, p: &Profile) {
        match c {
            Cmd::SrvDaemon => match self.daemon_pid {
                Some(_) => {
                    self.spawn_busy(Sink::Server, "apagando el daemon", |_, _| async {
                        server::stop().await?;
                        Ok("daemon apagado: los entornos ya no se vigilan".to_string())
                    });
                }
                None => self.start_daemon(),
            },
            Cmd::SrvWeb => {
                let mut srv = self.cfg.server();
                srv.web = !srv.web;
                let on = srv.web;
                self.cfg.server = Some(srv.clone());
                self.save_cfg(if on {
                    "página web activada"
                } else {
                    "página web desactivada"
                });
                if on && self.daemon_pid.is_none() {
                    self.start_daemon();
                } else if on {
                    self.toast(format!(
                        "la página se abre en {} en unos segundos",
                        srv.url()
                    ));
                }
            }
            Cmd::SrvOpen => {
                let url = self.daemon.as_ref().and_then(|d| d.web.clone());
                match url {
                    Some(url) => match login::open_browser(&url) {
                        Ok(()) => self.toast(format!("abriendo {url}")),
                        Err(e) => self.toast(format!("✗ {e}")),
                    },
                    None if self.daemon_pid.is_none() => {
                        self.toast("el daemon está apagado: enciéndelo con D")
                    }
                    None => match self.daemon.as_ref().and_then(|d| d.web_error.clone()) {
                        Some(e) => self.toast(format!("✗ web: {e}")),
                        None => self.toast("la página está desactivada: actívala con w"),
                    },
                }
            }
            Cmd::SrvSettings => self.form = Some(Form::server(&self.cfg.server())),
            Cmd::EnvNew => {
                let profiles: Vec<String> =
                    self.cfg.profiles.iter().map(|x| x.name.clone()).collect();
                let db = self
                    .selected_db()
                    .filter(|d| d.version.is_some())
                    .map(|d| d.name.clone());
                let draft = Env {
                    profile: p.name.clone(),
                    ..Default::default()
                };
                self.form = Some(Form::env(None, &draft, profiles, db.as_deref()));
            }
            Cmd::EnvEdit => {
                if let Some(e) = self.selected_env().cloned() {
                    let profiles = self.cfg.profiles.iter().map(|x| x.name.clone()).collect();
                    self.form = Some(Form::env(Some(self.env_list.sel), &e, profiles, None));
                }
            }
            Cmd::EnvDelete => {
                if let Some(e) = self.selected_env() {
                    self.confirm = Some(Confirm {
                        message: format!(
                            "Se quitará el entorno «{}» (la BD y su historial no se tocan).",
                            e.name
                        ),
                        then: Pending::DeleteEnv(self.env_list.sel),
                    });
                }
            }
            Cmd::EnvKeepAlive | Cmd::EnvAutoDeploy => {
                let i = self.env_list.sel;
                let Some(e) = self.cfg.envs.get_mut(i) else {
                    return;
                };
                let msg = if c == Cmd::EnvKeepAlive {
                    e.keep_alive = !e.keep_alive;
                    format!(
                        "«{}»: {}",
                        e.name,
                        if e.keep_alive {
                            "se mantiene vivo"
                        } else {
                            "ya no se levanta solo"
                        }
                    )
                } else {
                    if e.branch.is_empty() {
                        return self.toast("primero indica la rama a seguir (e para editar)");
                    }
                    e.auto_deploy = !e.auto_deploy;
                    format!(
                        "«{}»: {}",
                        e.name,
                        if e.auto_deploy {
                            "despliega cada commit de su rama"
                        } else {
                            "despliegue solo a mano (b)"
                        }
                    )
                };
                self.save_cfg(&msg);
                if self.daemon_pid.is_none() {
                    self.toast(format!("{msg} · enciende el daemon con D para que lo haga"));
                }
            }
            Cmd::EnvDeploy => self.deploy_now(),
            Cmd::EnvLogin => {
                let Some(e) = self.selected_env().cloned() else {
                    return;
                };
                match self.cfg.profile(&e.profile).cloned() {
                    Some(ep) => self.connect_to(ep, e.db, None),
                    None => self.toast(format!("no existe el perfil «{}»", e.profile)),
                }
            }
            _ => {}
        }
    }

    fn start_daemon(&mut self) {
        match server::start(&self.cfg_path) {
            Ok(pid) => {
                self.daemon_pid = Some(pid);
                let web = self.cfg.server();
                let extra = if web.web {
                    format!(" · web en {}", web.url())
                } else {
                    String::new()
                };
                self.toast(format!("daemon encendido (pid {pid}){extra}"));
            }
            Err(e) => self.toast(format!("✗ {e:#}")),
        }
    }

    /// Build del entorno seleccionado: lo hace el daemon si corre; si no, aquí.
    fn deploy_now(&mut self) {
        let Some(e) = self.selected_env().cloned() else {
            return self.toast("no hay entornos: crea uno con a");
        };
        if !e.follows_branch() {
            return self.toast(format!(
                "«{}» no sigue ninguna rama (e para editar)",
                e.name
            ));
        }
        let Some(ep) = self.cfg.profile(&e.profile).cloned() else {
            return self.toast(format!("no existe el perfil «{}»", e.profile));
        };
        self.focus = Pane::BuildLog;
        self.build_list.sel = 0;
        self.build_log.follow = true;
        if self.daemon_pid.is_some() {
            match server::request_build(&e.name, "manual") {
                Ok(()) => self.toast(format!("build de «{}» pedido al daemon", e.name)),
                Err(err) => self.toast(format!("✗ {err:#}")),
            }
            return;
        }
        self.spawn_busy(
            Sink::Server,
            format!("build de {}", e.name),
            move |_, cancel| async move {
                Ok(
                    match server::deploy::run(&e, &ep, "manual", true, &cancel).await? {
                        Some(b) => format!(
                            "build #{} de «{}»: {} — {}",
                            b.id,
                            e.name,
                            b.status.label(),
                            b.message
                        ),
                        None => "nada que desplegar".to_string(),
                    },
                )
            },
        );
    }

    /// Los marcados o, si no hay, el seleccionado.
    fn picked_modules(&self) -> Vec<String> {
        let mut names: Vec<String> = self.marks.iter().cloned().collect();
        if names.is_empty()
            && let Some(m) = self.selected_module()
        {
            names.push(m.name.clone());
        }
        names
    }

    /// `-i` o `-u` de esos módulos en la BD de la pestaña.
    fn run_modules(&mut self, p: &Profile, install: bool, names: Vec<String>) {
        let Some(db) = self.mod_db.clone() else {
            return self.toast("elige una BD");
        };
        self.touch_db(
            &db,
            if install {
                "instalar módulos"
            } else {
                "actualizar módulos"
            },
        );
        self.mod_log.clear();
        self.focus = Pane::ModLog;
        let verb = if install {
            "instalando"
        } else {
            "actualizando"
        };
        let p = p.clone();
        self.spawn_busy(Sink::Modules, format!("{verb} {}", names.join(",")), {
            move |tx, cancel| async move {
                modules::run(&p, &db, install, &names, &tx, &cancel).await
            }
        });
    }

    fn copy_error(&mut self, text: &str) {
        let n = text.lines().count();
        match crate::clip::copy(text) {
            Ok(()) => self.toast(format!("⧉ error copiado ({n} línea(s))")),
            Err(e) => self.toast(format!("✗ no pude copiar: {e}")),
        }
    }

    /// El log del panel enfocado, o el de la pestaña.
    fn focus_log(&self) -> Pane {
        if self.focus.is_log() {
            return self.focus;
        }
        self.tab
            .panes()
            .iter()
            .copied()
            .find(|p| p.is_log())
            .unwrap_or(self.focus)
    }

    fn instance_cmd(&mut self, c: Cmd, p: &Profile) {
        let verb = match c {
            Cmd::InstStart => "start",
            Cmd::InstStop => "stop",
            _ => "restart",
        };
        // Iniciar = todas; reiniciar conserva la BD con la que corría.
        let dbs = if c == Cmd::InstStart {
            Dbs::All
        } else {
            Dbs::Same
        };
        self.run_instance(verb, dbs, p);
    }

    /// (Re)inicia Odoo solo con `db`, o con todas (`None`): arranca si está
    /// detenido y reinicia si corre.
    fn run_only(&mut self, db: Option<String>, p: &Profile) {
        if db.is_some() && p.is_docker() {
            return self.toast("solo en perfiles local: en docker va en el compose");
        }
        let running = self.inst_status == "running";
        match &db {
            Some(d) if self.inst_db.as_deref() == Some(d) => {
                return self.toast(format!("Odoo ya corre solo con «{d}»"));
            }
            None if running && self.inst_db.is_none() => {
                return self.toast("Odoo ya corre con todas las BDs");
            }
            _ => {}
        }
        let verb = if running { "restart" } else { "start" };
        let dbs = match db {
            Some(d) => {
                self.touch_db(&d, "correr solo esta");
                Dbs::Only(d)
            }
            None => Dbs::All,
        };
        self.run_instance(verb, dbs, p);
    }

    fn run_instance(&mut self, verb: &'static str, dbs: Dbs, p: &Profile) {
        let (p, dev) = (p.clone(), self.dev);
        let label = match &dbs {
            Dbs::Only(db) => format!("odoo {verb} solo con «{db}»"),
            Dbs::All if verb != "stop" => format!("odoo {verb} con todas las BDs"),
            _ => format!("odoo {verb}"),
        };
        self.inst_log
            .push(format!("▶ {}", label.trim_start_matches("odoo ")));
        self.spawn_busy(Sink::Instance, label, {
            move |tx, _| async move { instance::action(&p, verb, dev, dbs, &tx).await }
        });
    }

    fn open_restore(&mut self) {
        let Some(b) = self.selected_backup().cloned() else {
            return self.toast("no hay backup seleccionado");
        };
        if b.dump.is_none() {
            return self.toast("ese backup no trae dump.sql");
        }
        let (db, overwrite) = match &self.restore_target {
            Some(t) => (t.clone(), true),
            None => (sanitize(b.stem()), false),
        };
        let mut form = Form::restore(&b.name, &db, overwrite, b.filestore);
        form.note = restore_note(&b, self.profile_version().as_deref());
        self.form = Some(form);
    }

    /// La versión de Odoo de este perfil: la más común entre sus BDs.
    pub fn profile_version(&self) -> Option<String> {
        let mut count: Vec<(String, usize)> = vec![];
        for v in self.dbs.iter().filter_map(|d| d.version.as_deref()) {
            let m = restore::major(v);
            match count.iter_mut().find(|(x, _)| *x == m) {
                Some((_, n)) => *n += 1,
                None => count.push((m, 1)),
            }
        }
        count.into_iter().max_by_key(|(_, n)| *n).map(|(v, _)| v)
    }

    fn save_cfg(&mut self, ok: &str) {
        match self.cfg.save(&self.cfg_path) {
            Ok(()) => {
                self.cfg_stamp = cfg_stamp(&self.cfg_path);
                self.toast(ok.to_string())
            }
            Err(e) => self.toast(format!("✗ no pude guardar: {e:#}")),
        }
    }

    fn save_form(&mut self) {
        let Some(form) = self.form.take() else { return };
        match self.submit(&form) {
            Ok(()) => {}
            Err(e) => {
                let mut form = form;
                form.error = Some(e);
                self.form = Some(form);
            }
        }
    }

    fn submit(&mut self, form: &Form) -> Result<(), String> {
        let p = self.current().cloned();
        match &form.target {
            Target::Profile(index) => {
                let new = form.to_profile()?;
                let clash = self
                    .cfg
                    .profiles
                    .iter()
                    .enumerate()
                    .any(|(i, x)| x.name == new.name && Some(i) != *index);
                if clash {
                    return Err(format!("ya hay un perfil «{}»", new.name));
                }
                let first = self.cfg.profiles.is_empty();
                match index {
                    Some(i) => {
                        let old = std::mem::replace(&mut self.cfg.profiles[*i], new.clone());
                        if self.cfg.default_profile.as_ref() == Some(&old.name) {
                            self.cfg.default_profile = Some(new.name.clone());
                        }
                    }
                    None => {
                        self.cfg.profiles.push(new.clone());
                        self.prof_list.sel = self.cfg.profiles.len() - 1;
                    }
                }
                if first {
                    self.cfg.default_profile = Some(new.name.clone());
                }
                self.save_cfg(&format!("perfil «{}» guardado", new.name));
                // Si se editó el perfil activo, se recarga todo.
                if first || *index == Some(self.profile) {
                    let i = if first { 0 } else { self.profile };
                    self.profile = usize::MAX;
                    self.dbs.clear();
                    self.switch_profile(i);
                    if self.profile == usize::MAX {
                        self.profile = i;
                    }
                }
                Ok(())
            }
            Target::Restore { backup } => {
                let p = p.ok_or("sin perfil")?;
                let db = form.value("db");
                pg::valid_name(&db).map_err(|e| e.to_string())?;
                let overwrite = form.checked("overwrite");
                let exists = self.dbs.iter().any(|d| d.name == db);
                if exists && !overwrite {
                    return Err(format!(
                        "«{db}» ya existe: marca «Sobrescribir» u otro nombre"
                    ));
                }
                let req = Request {
                    profile: p,
                    backup: backup.clone(),
                    db: db.clone(),
                    overwrite,
                    filestore: form.checked("filestore"),
                    neutralize: form.checked("neutralize"),
                    admin_password: form.value("admin_password"),
                };
                if exists {
                    self.confirm = Some(Confirm {
                        message: format!(
                            "La BD «{db}» se borrará y se reemplazará con «{backup}». ¿Seguir?"
                        ),
                        then: Pending::Restore(Box::new(req)),
                    });
                } else {
                    self.start_restore(req);
                }
                Ok(())
            }
            Target::Duplicate(from) => {
                let p = p.ok_or("sin perfil")?;
                let to = form.value("name");
                pg::valid_name(&to).map_err(|e| e.to_string())?;
                if self.dbs.iter().any(|d| d.name == to) {
                    return Err(format!("«{to}» ya existe"));
                }
                let from = from.clone();
                self.focus = Pane::DbLog;
                self.spawn_busy(Sink::Dbs, format!("duplicando {from}"), {
                    move |tx, _| async move {
                        tx.log(format!("▶ duplicando «{from}» → «{to}»"));
                        pg::duplicate(&p, &from, &to).await?;
                        filestore::copy(&p, &from, &to, &tx).await?;
                        Ok(format!("«{from}» duplicada como «{to}»"))
                    }
                });
                Ok(())
            }
            Target::Rename(from) => {
                let p = p.ok_or("sin perfil")?;
                let to = form.value("name");
                pg::valid_name(&to).map_err(|e| e.to_string())?;
                if to == *from {
                    return Ok(());
                }
                if self.dbs.iter().any(|d| d.name == to) {
                    return Err(format!("«{to}» ya existe"));
                }
                let from = from.clone();
                self.focus = Pane::DbLog;
                self.spawn_busy(Sink::Dbs, format!("renombrando {from}"), {
                    move |tx, _| async move {
                        tx.log(format!("▶ renombrando «{from}» → «{to}»"));
                        pg::rename(&p, &from, &to).await?;
                        filestore::rename(&p, &from, &to, &tx).await?;
                        crate::dbmarks::rename(&p.name, &from, &to);
                        Ok(format!("«{from}» ahora es «{to}»"))
                    }
                });
                Ok(())
            }
            Target::Backup(db) => {
                let p = p.ok_or("sin perfil")?;
                let format =
                    backup::Format::parse(&form.value("format")).map_err(|e| e.to_string())?;
                let with_fs = form.checked("filestore");
                let db = db.clone();
                self.focus = Pane::DbLog;
                self.db_log.clear();
                self.written = None;
                self.spawn_busy(Sink::Dbs, format!("backup de {db}"), {
                    move |tx, cancel| async move {
                        backup::run(&p, &db, format, with_fs, &tx, &cancel).await
                    }
                });
                Ok(())
            }
            Target::Env { index, .. } => {
                let new = form.to_env()?;
                if self.cfg.profile(&new.profile).is_none() {
                    return Err(format!("no existe el perfil «{}»", new.profile));
                }
                pg::valid_name(&new.db).map_err(|e| e.to_string())?;
                let clash = self
                    .cfg
                    .envs
                    .iter()
                    .enumerate()
                    .any(|(i, x)| x.name == new.name && Some(i) != *index);
                if clash {
                    return Err(format!("ya hay un entorno «{}»", new.name));
                }
                match index {
                    Some(i) => self.cfg.envs[*i] = new.clone(),
                    None => {
                        self.cfg.envs.push(new.clone());
                        self.env_list.sel = self.cfg.envs.len() - 1;
                    }
                }
                let hint = if self.daemon_pid.is_none() {
                    " · enciende el daemon con D"
                } else {
                    ""
                };
                self.save_cfg(&format!("entorno «{}» guardado{hint}", new.name));
                self.refresh_server();
                Ok(())
            }
            Target::Server => {
                let web = self.cfg.server().web;
                self.cfg.server = Some(form.to_server(web)?);
                self.save_cfg("ajustes del servidor guardados");
                Ok(())
            }
            Target::Neutralize(db) => {
                let p = p.ok_or("sin perfil")?;
                let db = db.clone();
                let pw = form.value("admin_password");
                self.focus = Pane::DbLog;
                self.spawn_busy(Sink::Dbs, format!("neutralizando {db}"), {
                    move |tx, _| async move {
                        tx.log(format!("▶ neutralizando «{db}»"));
                        neutralize::run(&p, &db, &pw, &tx).await?;
                        Ok(format!("«{db}» neutralizada"))
                    }
                });
                Ok(())
            }
        }
    }

    fn start_restore(&mut self, req: Request) {
        self.touch_db(&req.db, "restaurar");
        self.set_tab(Tab::Restore);
        self.restore_log.clear();
        self.focus = Pane::RestoreLog;
        let meta = (req.backup.clone(), req.db.clone());
        let label = format!("restaurando {}", req.db);
        if self.spawn_busy(Sink::Restore, label, move |tx, cancel| async move {
            restore::run(req, &tx, &cancel).await
        }) {
            self.progress = Some((Sink::Restore, 0.0));
            self.restore_target = None;
            if let Some(b) = &mut self.busy {
                b.restore = Some(meta);
            }
        }
    }

    fn run_pending(&mut self, then: Pending) {
        match then {
            Pending::DropDb(db) => {
                let Some(p) = self.current().cloned() else {
                    return;
                };
                self.focus = Pane::DbLog;
                self.spawn_busy(Sink::Dbs, format!("borrando {db}"), {
                    move |tx, _| async move {
                        tx.log(format!("▶ borrando «{db}»"));
                        pg::drop(&p, &db).await?;
                        filestore::remove(&p, &db, &tx).await?;
                        crate::dbmarks::forget(&p.name, &db);
                        Ok(format!("«{db}» borrada"))
                    }
                });
            }
            Pending::Restore(req) => self.start_restore(*req),
            Pending::DeleteEnv(i) => {
                if i < self.cfg.envs.len() {
                    let e = self.cfg.envs.remove(i);
                    self.save_cfg(&format!("entorno «{}» quitado", e.name));
                    self.refresh_server();
                }
            }
            Pending::Uninstall(db, names) => {
                let Some(p) = self.current().cloned() else {
                    return;
                };
                self.touch_db(&db, "desinstalar módulos");
                self.mod_log.clear();
                self.focus = Pane::ModLog;
                self.spawn_busy(
                    Sink::Modules,
                    format!("desinstalando {}", names.join(",")),
                    {
                        move |tx, cancel| async move {
                            modules::uninstall(&p, &db, &names, &tx, &cancel).await
                        }
                    },
                );
            }
            Pending::DeleteProfile(i) => {
                if i >= self.cfg.profiles.len() {
                    return;
                }
                if i == self.profile && self.busy.is_some() {
                    return self.toast("el perfil está en uso");
                }
                let gone = self.cfg.profiles.remove(i);
                if self.cfg.default_profile.as_ref() == Some(&gone.name) {
                    self.cfg.default_profile = self.cfg.profiles.first().map(|p| p.name.clone());
                }
                self.save_cfg(&format!("perfil «{}» borrado", gone.name));
                self.prof_list.clamp(self.cfg.profiles.len());
                if i == self.profile {
                    self.profile = usize::MAX;
                    self.switch_profile(0);
                    if self.profile == usize::MAX {
                        self.profile = 0;
                    }
                } else if i < self.profile {
                    self.profile -= 1;
                }
            }
            Pending::RestartInstance => {
                if let Some(p) = self.current().cloned() {
                    self.instance_cmd(Cmd::InstRestart, &p);
                }
            }
            Pending::Quit => {
                if let Some(b) = &self.busy {
                    b.cancel.cancel();
                }
                self.quit = true;
            }
        }
    }

    // ── IA (MCP) ─────────────────────────────────────────────────────────

    /// ¿Hay una IA trabajando (o lo hizo hace poco)?
    pub fn ai_active(&self) -> bool {
        self.busy.as_ref().is_some_and(|b| b.reply.is_some())
            || self.ai_seen.is_some_and(|t| t.elapsed().as_secs() < 8)
    }

    /// Un pedido de una IA: se ejecuta aquí para que el usuario lo vea en vivo.
    fn on_ai(&mut self, req: AiRequest) {
        self.ai_seen = Some(Instant::now());
        let AiRequest {
            tool,
            args,
            reply,
            progress,
        } = req;
        let answer = |reply: oneshot::Sender<Result<String, String>>, r: Result<String, String>| {
            let _ = reply.send(r);
        };

        // Un perfil distinto en los argumentos cambia el de la TUI.
        if tool != "switch_profile"
            && let Some(name) = tools::opt_str(&args, "profile").filter(|s| !s.is_empty())
        {
            match self.cfg.profiles.iter().position(|p| p.name == name) {
                None => return answer(reply, Err(format!("no existe el perfil «{name}»"))),
                Some(i) if i != self.profile => {
                    if let Some(b) = &self.busy {
                        let msg =
                            format!("ocupado: {} en curso; no puedo cambiar de perfil", b.label);
                        return answer(reply, Err(msg));
                    }
                    self.switch_profile(i);
                }
                _ => {}
            }
        }

        match tool.as_str() {
            "status" => {
                let profiles = self.cfg.profiles.clone();
                let current = (!profiles.is_empty()).then_some(self.profile);
                let busy = self.busy.as_ref().map(|b| b.label.clone());
                tokio::spawn(async move {
                    let text = tools::describe(&profiles, current, busy.as_deref(), true).await;
                    let _ = reply.send(Ok(text));
                });
            }
            "switch_profile" => {
                let r = resolve(&self.cfg.profiles, Some(self.profile), &args).and_then(|i| {
                    if i != self.profile && self.busy.is_some() {
                        return Err("hay una tarea en curso".to_string());
                    }
                    self.switch_profile(i);
                    Ok(format!("perfil activo: {}", self.cfg.profiles[i].name))
                });
                answer(reply, r);
            }
            "show" => {
                let tab = match tools::opt_str(&args, "tab").as_deref() {
                    Some("dbs") => Tab::Dbs,
                    Some("restore") => Tab::Restore,
                    Some("instance") => Tab::Instance,
                    Some("modules") => Tab::Modules,
                    Some("profiles") => Tab::Profiles,
                    Some("server") => Tab::Server,
                    other => return answer(reply, Err(format!("pestaña desconocida: {other:?}"))),
                };
                self.set_tab(tab);
                answer(reply, Ok(format!("mostrando {}", tab.title())));
            }
            "cancel" => {
                let r = match &self.busy {
                    Some(b) => {
                        b.cancel.cancel();
                        Ok(format!("cancelando: {}", b.label))
                    }
                    None => Ok("no hay nada en curso".into()),
                };
                answer(reply, r);
            }
            _ => {
                let Some(p) = self.current().cloned() else {
                    return answer(
                        reply,
                        Err("no hay perfiles: créalo en la pestaña Perfiles".into()),
                    );
                };
                let Some(sink) = tools::sink(&tool) else {
                    self.follow_ai_read(&tool, &args);
                    tokio::spawn(async move {
                        let r = tools::call(
                            &tool,
                            &args,
                            &p,
                            &Tx::detached(),
                            &CancellationToken::new(),
                        )
                        .await;
                        let _ = reply.send(r);
                    });
                    return;
                };
                if let Some(b) = &self.busy {
                    let msg = format!("ocupado: {} en curso (usa cancel o espera)", b.label);
                    return answer(reply, Err(msg));
                }
                self.start_ai_job(sink, tool, args, p, reply, progress);
            }
        }
    }

    /// Lleva la vista a lo que la IA está leyendo, si no hay nada en curso.
    fn follow_ai_read(&mut self, tool: &str, args: &Value) {
        if self.busy.is_some() {
            return;
        }
        match tool {
            "list_databases" => {
                self.set_tab(Tab::Dbs);
                self.refresh_dbs();
            }
            "list_backups" => {
                self.set_tab(Tab::Restore);
                self.refresh_backups();
            }
            "list_modules" => {
                if let Some(db) = tools::opt_str(args, "database") {
                    self.select_module_db(db);
                }
                self.set_tab(Tab::Modules);
            }
            "read_logs" => self.set_tab(Tab::Instance),
            "module_info" => {
                if let Some(db) = tools::opt_str(args, "database").filter(|d| !d.is_empty()) {
                    self.select_module_db(db);
                    self.set_tab(Tab::Modules);
                }
            }
            _ => {}
        }
    }

    fn select_module_db(&mut self, db: String) {
        if self.mod_db.as_deref() != Some(&db) {
            self.mod_db = Some(db);
            self.modules.clear();
            self.marks.clear();
            self.mod_list = ListState::default();
        }
        self.refresh_modules();
    }

    fn start_ai_job(
        &mut self,
        sink: Sink,
        tool: String,
        args: Value,
        p: Profile,
        reply: oneshot::Sender<Result<String, String>>,
        progress: Option<UnboundedSender<Progress>>,
    ) {
        let tab = match sink {
            Sink::Dbs => Tab::Dbs,
            Sink::Restore => Tab::Restore,
            Sink::Instance => Tab::Instance,
            Sink::Modules => Tab::Modules,
            Sink::Profiles => Tab::Profiles,
            Sink::Server => Tab::Server,
        };
        self.set_tab(tab);
        if let Some(log) = tab.panes().iter().copied().find(|p| p.is_log()) {
            self.focus = log;
        }
        if sink != Sink::Instance {
            self.log_mut(sink).clear();
        }
        if sink == Sink::Modules
            && let Some(db) = tools::opt_str(&args, "database")
        {
            self.select_module_db(db);
        }
        self.log_mut(sink)
            .push(format!("▶ IA: {tool} {}", brief(&args)));
        let restore = (tool == "restore_backup").then(|| {
            (
                tools::opt_str(&args, "backup").unwrap_or_default(),
                tools::opt_str(&args, "database").unwrap_or_default(),
            )
        });
        let label = format!("IA: {tool}");
        let started = self.spawn_busy(sink, label, move |tx, cancel| async move {
            let tx = tx.reporting(progress);
            tools::call(&tool, &args, &p, &tx, &cancel)
                .await
                .map_err(|e| anyhow::anyhow!(e))
        });
        if started && let Some(b) = &mut self.busy {
            b.reply = Some(reply);
            if restore.is_some() {
                self.progress = Some((Sink::Restore, 0.0));
                b.restore = restore;
            }
        }
    }

    // ── paleta de comandos ───────────────────────────────────────────────

    pub fn palette_items(&self) -> Vec<(String, Action)> {
        if self.palette.as_ref().is_some_and(|p| p.dbs) {
            // La que corre sola, primero; el orden se decide al dibujar, con
            // el estado más reciente (puede llegar después de abrir esto).
            let mut order: Vec<(usize, &Option<String>)> =
                self.db_pick.iter().enumerate().collect();
            order.sort_by_key(|(_, c)| c.is_none() || c.as_deref() != self.inst_db.as_deref());
            let all = order
                .into_iter()
                .map(|(i, c)| {
                    let label = match c {
                        Some(db) if self.inst_db.as_deref() == Some(db) => {
                            format!("● {db}   corriendo sola")
                        }
                        Some(db) => format!("  {db}"),
                        None if self.inst_db.is_none() && self.inst_status == "running" => {
                            "  Todas las BDs   así corre ahora".to_string()
                        }
                        None => "  Todas las BDs".to_string(),
                    };
                    (label, Action::RunDb(i))
                })
                .collect();
            return self.palette_filter(all);
        }
        if self.palette.as_ref().is_some_and(|p| p.connect) {
            let dbs = self.connect_pick.iter().flat_map(|p| p.dbs.iter());
            let all = dbs
                .enumerate()
                .map(|(i, db)| (format!("  {db}"), Action::ConnectDb(i)))
                .collect();
            return self.palette_filter(all);
        }
        if self.palette.as_ref().is_some_and(|p| p.users) {
            let users = self.login_pick.iter().flat_map(|p| p.users.iter());
            let all = users
                .enumerate()
                .map(|(i, u)| (u.label(), Action::LoginAs(i)))
                .collect();
            return self.palette_filter(all);
        }
        let mut all: Vec<(String, Action)> = Tab::ALL
            .iter()
            .map(|t| (format!("Ir a {}", t.title()), Action::Tab(*t)))
            .collect();
        let cmds: &[(&str, Cmd)] = &[
            ("BDs: refrescar", Cmd::Refresh),
            ("BDs: duplicar la seleccionada", Cmd::DbDuplicate),
            ("BDs: renombrar la seleccionada", Cmd::DbRename),
            ("BDs: neutralizar la seleccionada", Cmd::DbNeutralize),
            ("BDs: borrar la seleccionada", Cmd::DbDrop),
            ("BDs: backup de la seleccionada…", Cmd::DbBackup),
            ("BDs: odoo shell en la seleccionada", Cmd::DbShell),
            ("BDs: psql en la seleccionada", Cmd::DbPsql),
            ("BDs: conectar como administrador", Cmd::DbLogin),
            ("BDs: conectar como…", Cmd::DbLoginAs),
            ("BDs: favorita sí/no", Cmd::DbFavorite),
            ("BDs: correr Odoo solo con la seleccionada", Cmd::DbRunOnly),
            ("Instancia: correr con todas las BDs", Cmd::InstAllDbs),
            ("Instancia: correr solo con una BD…", Cmd::InstRunOnly),
            (
                "BDs: restaurar un backup sobre la seleccionada",
                Cmd::DbRestoreHere,
            ),
            ("Restaurar: backup seleccionado…", Cmd::Restore),
            ("Cancelar la tarea en curso", Cmd::Cancel),
            ("Instancia: iniciar", Cmd::InstStart),
            ("Instancia: parar", Cmd::InstStop),
            ("Instancia: reiniciar", Cmd::InstRestart),
            ("Instancia: logs on/off", Cmd::InstLogs),
            ("Instancia: alternar --dev=all", Cmd::InstDev),
            ("Instancia: abrir en el navegador", Cmd::InstOpen),
            ("Instancia: conectar (entrar ya dentro)", Cmd::InstConnect),
            ("Módulos: instalar marcados", Cmd::ModInstall),
            ("Módulos: actualizar marcados", Cmd::ModUpdate),
            (
                "Módulos: actualizar los addons que cambiaron",
                Cmd::ModUpdateChanged,
            ),
            ("Módulos: desinstalar marcados", Cmd::ModUninstall),
            ("Módulos: desmarcar todo", Cmd::ModClear),
            ("Módulos: buscar", Cmd::ModSearch),
            (
                "Módulos: siguiente vista (todos, instalados, propios…)",
                Cmd::ModNextView,
            ),
            ("Perfiles: nuevo", Cmd::ProfNew),
            ("Perfiles: editar seleccionado", Cmd::ProfEdit),
            ("Perfiles: probar conexión", Cmd::ProfTest),
            ("Servidor: encender/apagar el daemon", Cmd::SrvDaemon),
            ("Servidor: página web on/off", Cmd::SrvWeb),
            ("Servidor: abrir la página web", Cmd::SrvOpen),
            (
                "Servidor: ajustes (puerto, intervalo, token)…",
                Cmd::SrvSettings,
            ),
            ("Servidor: nuevo entorno…", Cmd::EnvNew),
            ("Servidor: editar el entorno", Cmd::EnvEdit),
            ("Servidor: borrar el entorno", Cmd::EnvDelete),
            ("Servidor: mantener vivo on/off", Cmd::EnvKeepAlive),
            ("Servidor: desplegar solo on/off", Cmd::EnvAutoDeploy),
            ("Servidor: build ahora", Cmd::EnvDeploy),
            ("Servidor: entrar en el Odoo del entorno", Cmd::EnvLogin),
            ("Log: seguir el final on/off", Cmd::Follow),
            ("Log: limpiar", Cmd::ClearLog),
            ("Log: copiar el último error", Cmd::CopyError),
            ("Log: solo errores on/off", Cmd::ErrorsOnly),
        ];
        all.extend(cmds.iter().map(|(l, c)| (l.to_string(), Action::Cmd(*c))));
        for (i, p) in self.cfg.profiles.iter().enumerate() {
            if i != self.profile {
                all.push((format!("Perfil: usar {}", p.name), Action::UseProfile(i)));
            }
        }
        let other = if self.theme.light { "noche" } else { "día" };
        all.push((format!("Tema: versión de {other}"), Action::DayNight));
        all.push(("Ayuda".into(), Action::Help));
        all.push(("Salir".into(), Action::Quit));
        self.palette_filter(all)
    }

    fn palette_filter(&self, all: Vec<(String, Action)>) -> Vec<(String, Action)> {
        let Some(pal) = &self.palette else { return all };
        let q = crate::log::fold(&pal.query);
        let words: Vec<&str> = q.split_whitespace().collect();
        all.into_iter()
            .filter(|(l, _)| {
                let l = crate::log::fold(l);
                words.iter().all(|w| l.contains(w))
            })
            .collect()
    }

    fn palette_key(&mut self, k: KeyEvent) {
        let items = self.palette_items();
        let rows = self.hits.visible(Pane::Palette);
        let Some(pal) = &mut self.palette else { return };
        match k.code {
            KeyCode::Esc => {
                self.palette = None;
                return;
            }
            KeyCode::Enter => {
                if let Some((_, a)) = items.get(pal.sel) {
                    let a = *a;
                    self.palette = None;
                    self.apply(a);
                }
                return;
            }
            KeyCode::Down => pal.sel = (pal.sel + 1).min(items.len().saturating_sub(1)),
            KeyCode::Up => pal.sel = pal.sel.saturating_sub(1),
            KeyCode::Backspace => {
                pal.query.pop();
                pal.sel = 0;
            }
            KeyCode::Char(c) => {
                pal.query.push(c);
                pal.sel = 0;
            }
            _ => {}
        }
        if pal.sel < pal.offset {
            pal.offset = pal.sel;
        } else if pal.sel >= pal.offset + rows {
            pal.offset = pal.sel + 1 - rows;
        }
    }

    // ── teclado y mouse ──────────────────────────────────────────────────

    pub fn on_event(&mut self, ev: TermEvent) {
        match ev {
            TermEvent::Key(k) if k.kind == KeyEventKind::Press => self.on_key(k),
            TermEvent::Mouse(m) => self.on_mouse(m),
            TermEvent::Paste(text) => {
                if let Some(t) = &mut self.term {
                    t.paste(&text);
                } else if let Some(f) = &mut self.form {
                    f.paste(&text);
                } else if let Some(p) = &mut self.palette {
                    p.query.push_str(text.trim());
                } else if let Some(pane) = self.filtering
                    && let Some(s) = self.filter_mut(pane)
                {
                    s.push_str(text.trim());
                }
            }
            _ => {}
        }
    }

    /// Cuánto lleva la animación en curso y si es de la pantalla entera.
    pub fn intro_elapsed(&self) -> Option<(std::time::Duration, bool)> {
        let i = self.intro?;
        let e = i.start.elapsed();
        (e < crate::ui::intro::TOTAL).then_some((e, i.whole))
    }

    /// Hay que redibujar a ritmo de animación.
    pub fn animating(&mut self) -> bool {
        if self.intro_elapsed().is_none() {
            self.intro = None;
        }
        self.intro.is_some()
    }

    fn on_key(&mut self, k: KeyEvent) {
        // Una tecla corta la animación y además hace lo suyo (si lleva a una
        // pestaña nueva, empieza la de esa).
        self.intro = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // Con una ventana de psql u odoo shell, todas las teclas (también
        // Ctrl+C) son del programa, menos la que la cierra.
        if self.confirm.is_none()
            && let Some(t) = &mut self.term
        {
            let done = t.failed.is_some() && matches!(k.code, KeyCode::Enter | KeyCode::Esc);
            if done || ctrl && k.code == KeyCode::Char('q') {
                return self.apply(Action::Close);
            }
            return t.key(k);
        }
        if ctrl && k.code == KeyCode::Char('c') {
            return self.request_quit();
        }
        if self.confirm.is_some() {
            return match k.code {
                KeyCode::Enter | KeyCode::Char('s' | 'y') => self.apply(Action::ConfirmYes),
                KeyCode::Esc | KeyCode::Char('n') => self.apply(Action::ConfirmNo),
                _ => {}
            };
        }
        if let Some(f) = &mut self.form {
            match f.key(k) {
                form::Outcome::Save => self.save_form(),
                form::Outcome::Cancel => self.form = None,
                form::Outcome::Continue => {}
            }
            return;
        }
        if self.palette.is_some() {
            return self.palette_key(k);
        }
        if let Some(pane) = self.filtering {
            return self.filter_key(pane, k);
        }
        if self.help {
            if matches!(k.code, KeyCode::Esc | KeyCode::Char('?' | 'q')) {
                self.help = false;
            }
            return;
        }

        // Globales.
        let a = match k.code {
            KeyCode::Char('q') => Some(Action::Quit),
            KeyCode::Char('?') => Some(Action::Help),
            KeyCode::Char(':') => Some(Action::Palette),
            KeyCode::Char('p') => Some(Action::NextProfile),
            KeyCode::Char('T') => Some(Action::DayNight),
            KeyCode::Tab => Some(Action::Tab(
                Tab::ALL[(self.tab.index() + 1) % Tab::ALL.len()],
            )),
            KeyCode::BackTab => Some(Action::Tab(
                Tab::ALL[(self.tab.index() + Tab::ALL.len() - 1) % Tab::ALL.len()],
            )),
            KeyCode::Char(c @ '1'..='6') => Some(Action::Tab(Tab::ALL[c as usize - '1' as usize])),
            KeyCode::Char('X') => Some(Action::Cmd(Cmd::Cancel)),
            KeyCode::Char('/') if self.filter_mut(self.focus).is_some() => {
                Some(Action::Filter(self.focus))
            }
            _ => None,
        };
        if let Some(a) = a {
            return self.apply(a);
        }

        // Navegación del panel enfocado.
        let panes = self.tab.panes();
        let fi = panes.iter().position(|p| *p == self.focus).unwrap_or(0);
        match k.code {
            KeyCode::Left | KeyCode::Char('h') => {
                self.focus = panes[(fi + panes.len() - 1) % panes.len()];
                return;
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.focus = panes[(fi + 1) % panes.len()];
                return;
            }
            KeyCode::Esc => {
                if let Some(f) = self.filter_mut(self.focus)
                    && !f.is_empty()
                {
                    f.clear();
                }
                return;
            }
            _ => {}
        }
        let page = self.hits.visible(self.focus) as i32;
        let delta = match k.code {
            KeyCode::Down | KeyCode::Char('j') => Some(1),
            KeyCode::Up | KeyCode::Char('k') => Some(-1),
            KeyCode::PageDown => Some(page),
            KeyCode::PageUp => Some(-page),
            KeyCode::Home => Some(i32::MIN / 2),
            KeyCode::End => Some(i32::MAX / 2),
            _ => None,
        };
        if let Some(d) = delta {
            return self.move_focus(d);
        }
        if k.code == KeyCode::Enter {
            return self.activate(self.focus);
        }

        // Atajos de la pestaña.
        let c = match (self.tab, k.code) {
            (_, KeyCode::Char('f')) if self.focus.is_log() || self.tab == Tab::Instance => {
                Cmd::Follow
            }
            (_, KeyCode::Char('C')) => Cmd::ClearLog,
            (t, KeyCode::Char('y')) if t != Tab::Profiles => Cmd::CopyError,
            (Tab::Server, KeyCode::Char('e')) if self.focus == Pane::BuildLog => Cmd::ErrorsOnly,
            (t, KeyCode::Char('e')) if t != Tab::Profiles && t != Tab::Server => Cmd::ErrorsOnly,
            (Tab::Dbs, KeyCode::Char('r')) => Cmd::Refresh,
            (Tab::Dbs, KeyCode::Char('d')) => Cmd::DbDrop,
            (Tab::Dbs, KeyCode::Char('c')) => Cmd::DbDuplicate,
            (Tab::Dbs, KeyCode::Char('n')) => Cmd::DbRename,
            (Tab::Dbs, KeyCode::Char('x')) => Cmd::DbNeutralize,
            (Tab::Dbs, KeyCode::Char('s')) => Cmd::DbRestoreHere,
            (Tab::Dbs, KeyCode::Char('m')) => Cmd::DbModules,
            (Tab::Dbs, KeyCode::Char('b')) => Cmd::DbBackup,
            (Tab::Dbs, KeyCode::Char('S')) => Cmd::DbShell,
            (Tab::Dbs, KeyCode::Char('P')) => Cmd::DbPsql,
            (Tab::Dbs, KeyCode::Char('o')) => Cmd::DbLogin,
            (Tab::Dbs, KeyCode::Char('O')) => Cmd::DbLoginAs,
            (Tab::Dbs, KeyCode::Char('i')) => Cmd::DbRunOnly,
            (Tab::Dbs, KeyCode::Char('*')) => Cmd::DbFavorite,
            (Tab::Instance, KeyCode::Char('a')) => Cmd::InstAllDbs,
            (Tab::Instance, KeyCode::Char('i')) => Cmd::InstRunOnly,
            (Tab::Restore, KeyCode::Char('r')) => Cmd::Refresh,
            (Tab::Restore, KeyCode::Char('R')) => Cmd::Restore,
            (Tab::Instance, KeyCode::Char('s')) => Cmd::InstStart,
            (Tab::Instance, KeyCode::Char('t')) => Cmd::InstStop,
            (Tab::Instance, KeyCode::Char('R')) => Cmd::InstRestart,
            (Tab::Instance, KeyCode::Char('L')) => Cmd::InstLogs,
            (Tab::Instance, KeyCode::Char('v')) => Cmd::InstDev,
            (Tab::Instance, KeyCode::Char('o')) => Cmd::InstOpen,
            (Tab::Instance, KeyCode::Char('c')) => Cmd::InstConnect,
            (Tab::Instance, KeyCode::Char('r')) => Cmd::Refresh,
            (Tab::Modules, KeyCode::Char('r')) => Cmd::Refresh,
            (Tab::Modules, KeyCode::Char(' ')) => Cmd::ModToggle,
            (Tab::Modules, KeyCode::Char('i')) => Cmd::ModInstall,
            (Tab::Modules, KeyCode::Char('u')) => Cmd::ModUpdate,
            (Tab::Modules, KeyCode::Char('U')) => Cmd::ModUpdateChanged,
            (Tab::Modules, KeyCode::Char('d')) => Cmd::ModUninstall,
            (Tab::Modules, KeyCode::Char('x')) => Cmd::ModClear,
            (Tab::Modules, KeyCode::Char('s')) => Cmd::ModNextView,
            (Tab::Modules, KeyCode::Char('b')) => Cmd::ModDb(1),
            (Tab::Modules, KeyCode::Char('B')) => Cmd::ModDb(-1),
            (Tab::Profiles, KeyCode::Char('a')) => Cmd::ProfNew,
            (Tab::Profiles, KeyCode::Char('e')) => Cmd::ProfEdit,
            (Tab::Profiles, KeyCode::Char('d')) => Cmd::ProfDelete,
            (Tab::Profiles, KeyCode::Char('*')) => Cmd::ProfDefault,
            (Tab::Profiles, KeyCode::Char('t')) => Cmd::ProfTest,
            (Tab::Server, KeyCode::Char('D')) => Cmd::SrvDaemon,
            (Tab::Server, KeyCode::Char('w')) => Cmd::SrvWeb,
            (Tab::Server, KeyCode::Char('W')) => Cmd::SrvOpen,
            (Tab::Server, KeyCode::Char('c')) => Cmd::SrvSettings,
            (Tab::Server, KeyCode::Char('a')) => Cmd::EnvNew,
            (Tab::Server, KeyCode::Char('e')) => Cmd::EnvEdit,
            (Tab::Server, KeyCode::Char('d')) => Cmd::EnvDelete,
            (Tab::Server, KeyCode::Char('m')) => Cmd::EnvKeepAlive,
            (Tab::Server, KeyCode::Char('g')) => Cmd::EnvAutoDeploy,
            (Tab::Server, KeyCode::Char('b')) => Cmd::EnvDeploy,
            (Tab::Server, KeyCode::Char('o')) => Cmd::EnvLogin,
            (Tab::Server, KeyCode::Char('r')) => Cmd::Refresh,
            _ => return,
        };
        self.cmd(c);
    }

    fn filter_key(&mut self, pane: Pane, k: KeyEvent) {
        let Some(f) = self.filter_mut(pane) else {
            self.filtering = None;
            return;
        };
        let list = matches!(pane, Pane::DbList | Pane::Backups | Pane::ModList);
        match k.code {
            // En una lista, ↑↓ eligen fila sin dejar de escribir.
            KeyCode::Up | KeyCode::Down if list => {
                self.focus = pane;
                return self.move_focus(if k.code == KeyCode::Up { -1 } else { 1 });
            }
            KeyCode::Esc => {
                f.clear();
                self.filtering = None;
            }
            KeyCode::Enter | KeyCode::Down | KeyCode::Tab => self.filtering = None,
            KeyCode::Backspace => {
                f.pop();
            }
            KeyCode::Char(c) => f.push(c),
            _ => return,
        }
        // La selección vuelve arriba al cambiar el filtro.
        if let Some(l) = self.pane_list(pane) {
            l.sel = 0;
            l.offset = 0;
        }
    }

    fn move_focus(&mut self, delta: i32) {
        let pane = self.focus;
        let rows = self.hits.visible(pane);
        if pane.is_log() {
            let max = self.hits.max_scroll(pane);
            if let Some(l) = self.pane_log(pane) {
                l.scroll(delta, max);
            }
            return;
        }
        let len = self.rows_len(pane);
        let before = self.pane_list(pane).map(|l| l.sel);
        if let Some(l) = self.pane_list(pane) {
            l.step(delta, len, rows);
        }
        if self.pane_list(pane).map(|l| l.sel) != before {
            self.after_select(pane);
        }
    }

    /// En la ventana de psql u odoo shell: rueda para el historial y arrastrar
    /// para copiar. `false` si el evento no es suyo (p. ej. el botón Cerrar).
    fn term_mouse(&mut self, m: MouseEvent) -> bool {
        if self.confirm.is_some() {
            return false;
        }
        let Some(t) = &mut self.term else {
            return false;
        };
        match m.kind {
            MouseEventKind::ScrollDown => t.scroll(3),
            MouseEventKind::ScrollUp => t.scroll(-3),
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(from) = self.press
                    && t.contains(from.0, from.1)
                {
                    t.drag(from, (m.column, m.row));
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                t.select = None;
                return false;
            }
            MouseEventKind::Up(MouseButton::Left) if t.select.is_some() => {
                self.press = None;
                if let Some(text) = t.selected_text() {
                    match crate::clip::copy(&text) {
                        Ok(()) => self.toast("✓ copiado"),
                        Err(e) => self.toast(format!("✗ no pude copiar: {e}")),
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, m: MouseEvent) {
        if self.term_mouse(m) {
            return;
        }
        match m.kind {
            MouseEventKind::Moved => {
                self.hover = Some(Position::new(m.column, m.row));
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.intro = None;
                self.press = Some((m.column, m.row));
                self.drag_y = m.row;
            }
            // Un clic cuenta solo si el puntero casi no se movió; así arrastrar
            // para hacer scroll no dispara acciones.
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some((x, y)) = self.press.take()
                    && m.row.abs_diff(y) <= 1
                    && m.column.abs_diff(x) <= 2
                    && let Some(a) = self.hits.at(x, y)
                {
                    self.apply(a);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((x, y)) = self.press {
                    let delta = self.drag_y as i32 - m.row as i32;
                    self.drag_y = m.row;
                    self.scroll_at(x, y, delta);
                }
            }
            MouseEventKind::ScrollDown => self.scroll_at(m.column, m.row, 3),
            MouseEventKind::ScrollUp => self.scroll_at(m.column, m.row, -3),
            _ => {}
        }
    }

    fn scroll_at(&mut self, x: u16, y: u16, delta: i32) {
        let Some((pane, max)) = self.hits.scroll_at(x, y) else {
            return;
        };
        let clamp = |s: &mut usize| *s = (*s as i32 + delta).clamp(0, max as i32) as usize;
        match pane {
            Pane::Form => {
                if let Some(f) = &mut self.form {
                    clamp(&mut f.scroll);
                }
            }
            Pane::Palette => {
                if let Some(p) = &mut self.palette {
                    clamp(&mut p.offset);
                }
            }
            p if p.is_log() => {
                if let Some(l) = self.pane_log(p) {
                    l.scroll(delta, max);
                }
            }
            p => {
                if let Some(l) = self.pane_list(p) {
                    clamp(&mut l.offset);
                }
            }
        }
    }

    pub fn hovered(&self, r: Rect) -> bool {
        self.hover.is_some_and(|h| r.contains(h))
    }

    /// Cada 250 ms: spinner, estado de la instancia y tema del sistema.
    pub fn on_tick(&mut self) {
        self.ticks += 1;
        if self.busy.is_some() || self.dbs_loading || self.mods_loading {
            self.spin = self.spin.wrapping_add(1);
        }
        if self.ticks.is_multiple_of(20) && self.tab == Tab::Instance {
            self.refresh_status();
        }
        if self.ticks.is_multiple_of(4) {
            self.reload_marks(false);
            self.reload_cfg_if_changed();
        }
        // El daemon y los builds: cada segundo en Servidor, si no cada 5.
        let every = if self.tab == Tab::Server { 4 } else { 20 };
        if self.ticks.is_multiple_of(every) {
            self.refresh_server();
        }
        // Cada 3 s: qué Odoo corren (también los lanzados fuera de odotui).
        if self.ticks.is_multiple_of(12) {
            self.refresh_running();
        }
        if self.ticks.is_multiple_of(4) && Theme::follows_system(self.cfg.theme.as_deref()) {
            let stamp = theme::omarchy_stamp();
            if stamp != self.theme_stamp {
                self.theme_stamp = stamp;
                self.theme = Theme::by_name(self.cfg.theme.as_deref());
            }
        }
    }
}

/// Cuándo se modificó la config (para ver si otro proceso la cambió).
fn cfg_stamp(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Qué dice el manifest del backup y si su versión choca con la del perfil.
fn restore_note(b: &Backup, profile: Option<&str>) -> Option<String> {
    let m = b.manifest.as_ref()?;
    let v = restore::major(&m.version);
    let mut note = format!("Odoo {v} · BD «{}» · {} módulo(s)", m.db_name, m.modules);
    if !m.pg_version.is_empty() {
        note += &format!(" · Postgres {}", m.pg_version);
    }
    if let Some(p) = profile
        && !v.is_empty()
        && p != v
    {
        note += &format!("\n⚠ las BDs de este perfil son Odoo {p}: puede no arrancar");
    }
    Some(note)
}

/// Argumentos de una IA en una línea, para el log (el código va aparte).
fn brief(args: &Value) -> String {
    let mut a = args.clone();
    if let Some(o) = a.as_object_mut()
        && let Some(code) = o.get("code").and_then(Value::as_str)
    {
        let n = code.lines().count();
        o.insert("code".into(), Value::String(format!("<{n} línea(s)>")));
    }
    let s = a.to_string();
    if s.chars().count() > 160 {
        format!("{}…", s.chars().take(160).collect::<String>())
    } else {
        s
    }
}

/// Nombre de BD sugerido a partir del de la carpeta de backup.
pub fn sanitize(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    out.trim_start_matches(['-', '.'])
        .chars()
        .take(63)
        .collect()
}

async fn test_profile(p: &Profile, tx: &Tx) -> anyhow::Result<String> {
    let mut problems = 0;
    match pg::version(p).await {
        Ok(v) => tx.log(format!("✓ Postgres {v}")),
        Err(e) => {
            problems += 1;
            tx.log(format!("✗ Postgres: {e:#}"));
        }
    }
    if p.is_docker() {
        for c in [&p.pg_container, &p.odoo_container] {
            if c.is_empty() {
                continue;
            }
            match exec::capture(&Spec::new("docker").args([
                "inspect",
                "-f",
                "{{.State.Status}}",
                c,
            ]))
            .await
            {
                Ok(s) => tx.log(format!("✓ contenedor {c}: {}", s.trim())),
                Err(e) => {
                    problems += 1;
                    tx.log(format!("✗ contenedor {c}: {e:#}"));
                }
            }
        }
    } else if !p.odoo_bin.is_empty() {
        if std::path::Path::new(&p.odoo_bin).is_file() {
            tx.log(format!("✓ {}", p.odoo_bin));
        } else {
            problems += 1;
            tx.log(format!("✗ no existe {}", p.odoo_bin));
        }
    }
    if p.backups_dir.is_empty() {
        tx.log("⚠ sin carpeta de backups");
    } else if std::path::Path::new(&p.backups_dir).is_dir() {
        tx.log(format!("✓ backups en {}", p.backups_dir));
    } else {
        problems += 1;
        tx.log(format!("✗ no existe {}", p.backups_dir));
    }
    if problems > 0 {
        anyhow::bail!("{problems} problema(s) en «{}»", p.name)
    }
    Ok(format!("«{}» funciona", p.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(app: &mut App, c: char) {
        app.on_event(TermEvent::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    }

    #[test]
    fn first_visit_to_each_tab_is_animated() {
        let mut app = App::for_tests();
        app.intro_on = true;
        // Abrir: pantalla entera.
        app.intro = Some(Intro {
            start: Instant::now(),
            whole: true,
        });
        assert!(app.intro_elapsed().is_some_and(|(_, whole)| whole));

        // Una tecla corta la de entrada y además cambia de pestaña, que es
        // nueva: empieza la suya, solo del cuerpo.
        press(&mut app, '2');
        assert_eq!(app.tab, Tab::Restore);
        assert!(app.intro_elapsed().is_some_and(|(_, whole)| !whole));

        // Otra pestaña nueva enseguida: la tecla no se pierde.
        press(&mut app, '5');
        assert_eq!(app.tab, Tab::Profiles);
        assert!(app.intro.is_some());

        // Volver a una ya vista no anima.
        press(&mut app, '2');
        assert_eq!(app.tab, Tab::Restore);
        assert!(app.intro.is_none());

        // Con intro = false, nunca.
        let mut off = App::for_tests();
        off.set_tab(Tab::Restore);
        assert!(off.intro.is_none());
    }

    #[test]
    fn restore_note_warns_on_other_versions() {
        let mut b = App::for_tests().backups[0].clone();
        assert_eq!(restore_note(&b, Some("17.0")), None);
        b.manifest = Some(restore::Manifest {
            version: "16.0".into(),
            db_name: "acme".into(),
            pg_version: "15.4".into(),
            modules: 120,
        });
        let n = restore_note(&b, Some("17.0")).unwrap();
        assert!(
            n.starts_with("Odoo 16.0 · BD «acme» · 120 módulo(s)"),
            "{n}"
        );
        assert!(n.contains("⚠ las BDs de este perfil son Odoo 17.0"));
        assert!(!restore_note(&b, Some("16.0")).unwrap().contains('⚠'));
        assert_eq!(App::for_tests().profile_version().as_deref(), Some("17.0"));
    }

    #[test]
    fn sanitizes_backup_names() {
        assert_eq!(sanitize("prod 2025/04"), "prod_2025_04");
        assert_eq!(sanitize("-x.y"), "x.y");
        assert!(pg::valid_name(&sanitize("Producción ñ")).is_ok());
    }
}
