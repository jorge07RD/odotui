//! `odotui daemon`: el bucle que mantiene vivos los entornos, revisa sus
//! ramas, atiende los pedidos de build (de la TUI o la web) y sirve la página.
//! Relee la config en cada vuelta: lo que se cambia en la TUI vale enseguida.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use chrono::Local;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{EnvStatus, Snapshot, builds, deploy, slug};
use crate::{
    config::{Config, Env, Profile},
    jobs::Tx,
    odoo::{
        instance::{self, Dbs},
        running,
    },
};

/// Cada cuánto se mira si Odoo sigue vivo.
const ALIVE_EVERY: Duration = Duration::from_secs(20);

fn say(msg: impl AsRef<str>) {
    println!("{} {}", Local::now().format("%F %T"), msg.as_ref());
}

/// Lo que comparten el bucle, las tareas y la web.
pub struct Shared {
    pub cfg_path: PathBuf,
    pub snap: Mutex<Snapshot>,
    /// Entornos con un build en curso en este proceso.
    building: Mutex<HashSet<String>>,
}

impl Shared {
    pub fn config(&self) -> Result<Config> {
        Config::load(&self.cfg_path)
    }

    fn with_env(&self, name: &str, f: impl FnOnce(&mut EnvStatus)) {
        if let Ok(mut s) = self.snap.lock() {
            if !s.envs.iter().any(|e| e.name == name) {
                s.envs.push(EnvStatus {
                    name: name.into(),
                    ..Default::default()
                });
            }
            if let Some(e) = s.envs.iter_mut().find(|e| e.name == name) {
                f(e);
            }
        }
    }

    fn is_building(&self, env: &str) -> bool {
        self.building.lock().is_ok_and(|b| b.contains(env)) || super::locked(env)
    }
}

/// Lanza un build del entorno en segundo plano, si no hay otro.
pub fn spawn_build(shared: &Arc<Shared>, env: Env, p: Profile, trigger: String, force: bool) {
    {
        let Ok(mut b) = shared.building.lock() else {
            return;
        };
        if !b.insert(env.name.clone()) {
            return;
        }
    }
    shared.with_env(&env.name, |e| e.building = true);
    let shared = shared.clone();
    tokio::spawn(async move {
        let r = deploy::run(&env, &p, &trigger, force, &CancellationToken::new()).await;
        match &r {
            Ok(Some(b)) => {
                say(format!(
                    "{}: build #{} {} — {}",
                    env.name,
                    b.id,
                    b.status.label(),
                    b.message
                ));
                if b.trigger != "base" {
                    let mark = match b.status {
                        builds::Status::Ok => "✓",
                        builds::Status::Warning => "⚠",
                        _ => "✗",
                    };
                    crate::clip::notify(
                        "odotui",
                        &format!("{mark} {} · build #{} {}", env.name, b.id, b.status.label()),
                    );
                }
            }
            Ok(None) => {}
            Err(e) => say(format!("{}: ✗ {e:#}", env.name)),
        }
        let all = builds::load(&env.name);
        shared.with_env(&env.name, |e| {
            e.building = false;
            e.deployed = builds::deployed(&all).map(String::from);
            match &r {
                Err(err) => e.error = Some(format!("{err:#}")),
                Ok(_) => {
                    e.error = None;
                    if e.pending.as_deref() == e.deployed.as_deref() {
                        e.pending = None;
                    }
                }
            }
        });
        if let Ok(mut b) = shared.building.lock() {
            b.remove(&env.name);
        }
    });
}

/// Revisa la rama del entorno; con auto_deploy, despliega lo nuevo.
fn spawn_check(shared: &Arc<Shared>, env: Env, p: Profile) {
    let shared = shared.clone();
    tokio::spawn(async move {
        let r = deploy::check(&env, &p).await;
        let all = builds::load(&env.name);
        match r {
            Ok((tip, new)) => {
                shared.with_env(&env.name, |e| {
                    e.checked = Some(Local::now());
                    e.error = None;
                    e.deployed = builds::deployed(&all).map(String::from);
                    e.pending = new.clone();
                });
                // Un commit que ya falló no se reintenta solo (se puede
                // forzar con «Deploy»).
                let failed_before = all
                    .first()
                    .is_some_and(|b| b.commit == tip && b.status == builds::Status::Failed);
                let first = builds::deployed(&all).is_none();
                if new.is_some() && (env.auto_deploy || first) && !failed_before {
                    spawn_build(&shared, env, p, "push".into(), false);
                }
            }
            Err(e) => {
                shared.with_env(&env.name, |s| {
                    s.checked = Some(Local::now());
                    s.error = Some(format!("{e:#}"));
                });
            }
        }
    });
}

/// Si Odoo del entorno no corre, lo levanta.
async fn keep_alive(env: &Env, p: &Profile) -> Result<Option<String>> {
    let st = instance::status(p).await;
    if st == "running" {
        return Ok(None);
    }
    let tx = Tx::detached();
    if p.is_docker() {
        if !p.pg_container.is_empty() {
            let _ = crate::exec::capture(
                &crate::exec::Spec::new("docker").args(["start", &p.pg_container]),
            )
            .await;
        }
        instance::action(p, "start", false, Dbs::All, &tx).await?;
    } else {
        if instance::local_pid(p).is_some() {
            return Ok(None);
        }
        instance::action(p, "start", false, Dbs::Only(env.db.clone()), &tx).await?;
    }
    Ok(Some(format!(
        "Odoo estaba «{st}»: levantado a las {}",
        Local::now().format("%H:%M")
    )))
}

/// Escucha la web en `addr`; `Err` si el puerto está ocupado.
async fn start_web(shared: &Arc<Shared>, addr: &str) -> Result<JoinHandle<()>> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let shared = shared.clone();
    Ok(tokio::spawn(async move {
        super::web::serve(listener, shared).await;
    }))
}

pub async fn run(cfg_path: PathBuf) -> Result<()> {
    if let Some(pid) = super::pid()
        && pid != std::process::id() as i32
    {
        bail!("el daemon ya corre (pid {pid})");
    }
    std::fs::create_dir_all(super::dir())?;
    std::fs::write(
        super::dir().join("daemon.pid"),
        std::process::id().to_string(),
    )?;
    say(format!(
        "daemon iniciado (pid {}) con {}",
        std::process::id(),
        cfg_path.display()
    ));
    let shared = Arc::new(Shared {
        cfg_path,
        snap: Mutex::new(Snapshot {
            pid: std::process::id() as i32,
            started: Some(Local::now()),
            ..Default::default()
        }),
        building: Mutex::new(HashSet::new()),
    });

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut int = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    let mut web: Option<(String, JoinHandle<()>)> = None;
    let mut last_check: HashMap<String, Instant> = HashMap::new();
    let mut last_alive: HashMap<String, Instant> = HashMap::new();
    // Si levantar Odoo falla, se espera más cada vez (hasta 10 min).
    let mut backoff: HashMap<String, (u32, Instant)> = HashMap::new();
    let mut last_scan = Instant::now() - Duration::from_secs(60);
    let mut cfg = Config::default();
    let mut first = true;

    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = int.recv() => break,
            _ = tick.tick() => {}
        }
        match Config::load(&shared.cfg_path) {
            Ok(c) => cfg = c,
            Err(e) => say(format!("config: {e:#} (sigo con la anterior)")),
        }
        let server = cfg.server();
        if first {
            first = false;
            // Builds que quedaron «en curso» porque su proceso murió.
            for env in &cfg.envs {
                for mut b in builds::load(&env.name) {
                    if builds::abandoned(&b, &env.name) {
                        b.status = builds::Status::Failed;
                        b.message = "interrumpido: el proceso que lo hacía terminó".into();
                        let _ = builds::upsert(&env.name, &b);
                    }
                }
            }
        }

        // La página web: se enciende y se apaga según la config.
        let want = server
            .web
            .then(|| format!("{}:{}", server.bind(), server.port));
        if web.as_ref().map(|(a, _)| a) != want.as_ref() {
            if let Some((addr, h)) = web.take() {
                h.abort();
                say(format!("web apagada ({addr})"));
            }
            let (url, err) = match &want {
                Some(addr) if !server.loopback() && server.token.is_empty() => (
                    None,
                    Some(format!(
                        "no abro {addr} sin token: fuera de esta máquina cualquiera podría usarla"
                    )),
                ),
                Some(addr) => match start_web(&shared, addr).await {
                    Ok(h) => {
                        say(format!("web en {}", server.url()));
                        web = Some((addr.clone(), h));
                        (Some(server.url()), None)
                    }
                    Err(e) => (None, Some(format!("{addr}: {e}"))),
                },
                None => (None, None),
            };
            if let Some(e) = &err {
                say(format!("web: {e}"));
            }
            if let Ok(mut s) = shared.snap.lock() {
                s.web = url;
                s.web_error = err;
            }
        }

        // Entornos que ya no existen salen del estado.
        if let Ok(mut s) = shared.snap.lock() {
            s.envs.retain(|e| cfg.env(&e.name).is_some());
        }

        // Pedidos de build (TUI, web): un archivo por entorno.
        for (name, trigger) in super::take_requests() {
            let Some(env) = cfg.envs.iter().find(|e| slug(&e.name) == name).cloned() else {
                continue;
            };
            let Some(p) = cfg.profile(&env.profile).cloned() else {
                continue;
            };
            let trigger = if trigger.is_empty() {
                "manual".to_string()
            } else {
                trigger
            };
            say(format!("{}: build pedido ({trigger})", env.name));
            spawn_build(&shared, env, p, trigger, true);
        }

        for env in &cfg.envs {
            let Some(p) = cfg.profile(&env.profile).cloned() else {
                shared.with_env(&env.name, |e| {
                    e.error = Some(format!("no existe el perfil «{}»", env.profile))
                });
                continue;
            };
            let busy = shared.is_building(&env.name);
            shared.with_env(&env.name, |e| e.building = busy);

            // Las ramas, cada `interval` segundos.
            let every = Duration::from_secs(server.interval.max(5));
            if env.follows_branch()
                && !busy
                && last_check
                    .get(&env.name)
                    .is_none_or(|t| t.elapsed() >= every)
            {
                last_check.insert(env.name.clone(), Instant::now());
                spawn_check(&shared, env.clone(), p.clone());
            }

            // Odoo vivo; no durante un build (que reinicia a propósito).
            let due = last_alive
                .get(&env.name)
                .is_none_or(|t| t.elapsed() >= ALIVE_EVERY);
            let waiting = backoff.get(&env.name).is_some_and(|(n, at)| {
                at.elapsed() < Duration::from_secs((30u64 << (*n).min(5)).min(600))
            });
            if due {
                last_alive.insert(env.name.clone(), Instant::now());
                if env.keep_alive && !busy && !waiting {
                    match keep_alive(env, &p).await {
                        Ok(Some(note)) => {
                            say(format!("{}: {note}", env.name));
                            backoff.remove(&env.name);
                            shared.with_env(&env.name, |e| e.alive_note = Some(note));
                        }
                        Ok(None) => {
                            backoff.remove(&env.name);
                        }
                        Err(err) => {
                            let n = backoff.get(&env.name).map_or(0, |(n, _)| n + 1);
                            backoff.insert(env.name.clone(), (n, Instant::now()));
                            let note = format!("no pude levantar Odoo: {err:#}");
                            say(format!("{}: {note}", env.name));
                            shared.with_env(&env.name, |e| e.alive_note = Some(note));
                        }
                    }
                }
                let st = instance::status(&p).await;
                shared.with_env(&env.name, |e| e.odoo = st);
            }
        }

        if last_scan.elapsed() >= Duration::from_secs(6) {
            last_scan = Instant::now();
            let found = running::scan(&cfg.profiles).await;
            if let Ok(mut s) = shared.snap.lock() {
                s.running = found;
            }
        }

        let snap = shared.snap.lock().map(|mut s| {
            s.updated = Some(Local::now());
            s.clone()
        });
        if let Ok(s) = snap
            && let Err(e) = s.save()
        {
            say(format!("no pude guardar el estado: {e:#}"));
        }
    }

    say("daemon detenido");
    let _ = std::fs::remove_file(super::dir().join("daemon.pid"));
    let _ = std::fs::remove_file(super::dir().join("state.json"));
    Ok(())
}
