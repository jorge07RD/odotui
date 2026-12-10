//! El «build» de Odoo.sh en local: trae la rama, ve qué addons cambiaron,
//! los actualiza (`-u`) en la BD del entorno, reinicia Odoo y, si se pidió,
//! corre sus tests. Cada paso va al log del build.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result, bail};
use chrono::Local;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use super::{
    Lock,
    builds::{self, Build, Status},
};
use crate::{
    config::{Env, Profile},
    exec::{self, Spec},
    jobs::{Ev, Sink, Tx},
    odoo::{
        addons, dev,
        instance::{self, Dbs},
        modules, pg,
    },
};

async fn git(repo: &str, args: &[&str]) -> Result<String> {
    let out = exec::capture(
        &Spec::new("git")
            .args(["-C", repo])
            .args(args.iter().copied()),
    )
    .await
    .with_context(|| format!("git {}", args.join(" ")))?;
    Ok(out.trim().to_string())
}

/// Carpeta raíz del repositorio del entorno.
pub async fn repo_dir(env: &Env, p: &Profile) -> Result<String> {
    let base = if env.repo.is_empty() {
        p.addons_host()
    } else {
        &env.repo
    };
    if base.is_empty() {
        bail!(
            "el entorno no sabe dónde está el código: pon `repo` o los addons propios \
             (en esta máquina) del perfil «{}»",
            p.name
        );
    }
    git(base, &["rev-parse", "--show-toplevel"])
        .await
        .with_context(|| format!("{base} no es un repositorio git"))
}

/// Dónde están los addons dentro del repo (`addons`, o vacío si en la raíz).
fn addons_rel(repo: &str, p: &Profile) -> Result<String> {
    let host = p.addons_host();
    if host.is_empty() {
        return Ok(String::new());
    }
    let canon = |s: &str| std::fs::canonicalize(s).unwrap_or_else(|_| PathBuf::from(s));
    let (repo_c, host_c) = (canon(repo), canon(host));
    match host_c.strip_prefix(&repo_c) {
        Ok(rel) => Ok(rel.to_string_lossy().into_owned()),
        Err(_) => bail!(
            "los addons del perfil ({host}) no están dentro del repositorio {repo}: \
             apunta addons_host_dir a una carpeta del repo"
        ),
    }
}

/// Los addons a los que pertenecen los archivos cambiados (`rel` = carpeta de
/// los addons dentro del repo). Solo cuenta lo que está dentro de un addon.
pub fn modules_of(files: &[String], rel: &str) -> BTreeSet<String> {
    let rel = rel.trim_matches('/');
    files
        .iter()
        .filter_map(|f| {
            let inside = if rel.is_empty() {
                f.as_str()
            } else {
                f.strip_prefix(rel)?.strip_prefix('/')?
            };
            let (module, rest) = inside.split_once('/')?;
            (!rest.is_empty() && !module.starts_with('.')).then(|| module.to_string())
        })
        .collect()
}

/// La punta de la rama (trayéndola del remoto si hay).
pub async fn tip(env: &Env, repo: &str, fetch: bool) -> Result<String> {
    if !env.remote.is_empty() && fetch {
        git(repo, &["fetch", "--quiet", &env.remote, &env.branch]).await?;
    }
    git(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", env.target()),
        ],
    )
    .await
    .with_context(|| format!("no encontré la rama {}", env.target()))
}

/// Revisa la rama: `Some(punta)` si hay algo nuevo que desplegar.
pub async fn check(env: &Env, p: &Profile) -> Result<(String, Option<String>)> {
    let repo = repo_dir(env, p).await?;
    let tip = tip(env, &repo, true).await?;
    let all = builds::load(&env.name);
    let new = (builds::deployed(&all) != Some(tip.as_str())).then(|| tip.clone());
    Ok((tip, new))
}

/// Lo que el build ya hizo, aunque luego falle: si los tests fallan tras
/// actualizar y reiniciar, ese código es el que corre y cuenta como desplegado.
#[derive(Default)]
struct Progress {
    /// Desde qué commit se desplegó; solo se pone cuando la BD ya quedó
    /// actualizada. Si `-u` falla queda vacío y el próximo build vuelve a
    /// incluir esos addons en su diff.
    from: Option<String>,
    modules: Vec<String>,
    restarted: bool,
}

/// Lo que dejó el build.
struct Outcome {
    status: Status,
    message: String,
    modules: Vec<String>,
    restarted: bool,
    from: Option<String>,
}

/// Hace un build del entorno. `force` despliega aunque no haya commits nuevos
/// (y entonces actualiza todos los addons propios instalados). Devuelve
/// `None` si no había nada que hacer.
pub async fn run(
    env: &Env,
    p: &Profile,
    trigger: &str,
    force: bool,
    cancel: &CancellationToken,
) -> Result<Option<Build>> {
    let _lock = Lock::take(&env.name)?;
    let repo = repo_dir(env, p).await?;
    let tip = tip(env, &repo, true).await?;
    let history = builds::load(&env.name);
    let prev = builds::deployed(&history).map(String::from);
    if !force && prev.as_deref() == Some(tip.as_str()) {
        return Ok(None);
    }
    let info = git(&repo, &["log", "-1", "--format=%an%x1f%s", &tip])
        .await
        .unwrap_or_default();
    let (author, subject) = info.split_once('\x1f').unwrap_or(("", &info));
    let mut build = Build {
        id: history.iter().map(|b| b.id).max().unwrap_or(0) + 1,
        at: Local::now(),
        trigger: trigger.into(),
        commit: tip.clone(),
        from: None,
        author: author.into(),
        subject: subject.into(),
        status: Status::Running,
        message: String::new(),
        modules: vec![],
        restarted: false,
        secs: 0,
    };
    // La primera vez solo se anota desde dónde se empieza: lo que ya estaba
    // en la BD no se toca.
    if prev.is_none() && !force {
        build.trigger = "base".into();
        build.status = Status::Ok;
        build.message = "línea base: desde aquí se despliega cada commit nuevo".into();
        builds::upsert(&env.name, &build)?;
        return Ok(Some(build));
    }
    builds::upsert(&env.name, &build)?;

    // El log del build se escribe a medida que avanza: la TUI y la web lo
    // leen mientras tanto.
    let log = builds::log_path(&env.name, build.id);
    if let Some(d) = log.parent() {
        std::fs::create_dir_all(d)?;
    }
    let (ltx, mut lrx) = tokio::sync::mpsc::unbounded_channel();
    let writer = {
        let log = log.clone();
        tokio::spawn(async move {
            // La última excepción de Python que pasó por el log: es la mejor
            // razón para un build que falló dentro de Odoo.
            let mut exception = None;
            let Ok(mut f) = tokio::fs::File::create(&log).await else {
                return (None, exception);
            };
            while let Some(ev) = lrx.recv().await {
                if let Ev::Log(_, line) = ev {
                    if let Some(x) = exception_line(&line) {
                        exception = Some(x);
                    }
                    let _ = f.write_all(format!("{line}\n").as_bytes()).await;
                    let _ = f.flush().await;
                }
            }
            (Some(f), exception)
        })
    };
    let tx = Tx::new(ltx, Sink::Server);
    let started = Instant::now();
    tx.log(format!(
        "▶ build #{} de «{}» ({}) · {} · {} {}",
        build.id,
        env.name,
        trigger,
        env.target(),
        &tip[..tip.len().min(7)],
        subject
    ));
    let mut done = Progress::default();
    let r = steps(
        env,
        p,
        &repo,
        &tip,
        prev.as_deref(),
        force,
        &tx,
        cancel,
        &mut done,
    )
    .await;
    let mut out = r.unwrap_or_else(|e| {
        let full = format!("{e:#}");
        if full.contains('\n') {
            tx.log(format!("✗ {full}"));
        }
        Outcome {
            status: Status::Failed,
            message: format!("{e:#}")
                .lines()
                .next()
                .unwrap_or_default()
                .to_string(),
            modules: done.modules,
            restarted: done.restarted,
            from: done.from,
        }
    });
    build.secs = started.elapsed().as_secs();
    drop(tx);
    let (file, exception) = writer.await.unwrap_or((None, None));
    // «odoo terminó con exit status: 255» no dice nada; la excepción sí.
    if out.status == Status::Failed
        && out.message.starts_with("odoo terminó")
        && let Some(x) = exception
    {
        out.message = x;
    }
    let mark = match out.status {
        Status::Ok => "✓",
        Status::Warning => "⚠",
        _ => "✗",
    };
    if let Some(mut f) = file {
        let line = format!("{mark} {} ({} s)\n", out.message, build.secs);
        let _ = f.write_all(line.as_bytes()).await;
        let _ = f.flush().await;
    }
    build.status = out.status;
    build.message = out.message;
    build.modules = out.modules;
    build.restarted = out.restarted;
    build.from = out.from;
    builds::upsert(&env.name, &build)?;
    Ok(Some(build))
}

/// `TypeError: Model 'x' inherits…` → esa línea, si parece el final de un
/// traceback de Python.
fn exception_line(line: &str) -> Option<String> {
    let line = line.trim();
    let (name, rest) = line.split_once(": ")?;
    let ok = !rest.is_empty()
        && (name.ends_with("Error") || name.ends_with("Exception") || name.ends_with("Warning"))
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    ok.then(|| line.chars().take(300).collect())
}

#[allow(clippy::too_many_arguments)]
async fn steps(
    env: &Env,
    p: &Profile,
    repo: &str,
    tip: &str,
    prev: Option<&str>,
    force: bool,
    tx: &Tx,
    cancel: &CancellationToken,
    done: &mut Progress,
) -> Result<Outcome> {
    if !pg::exists(p, &env.db).await? {
        bail!(
            "la BD «{}» no existe en el perfil «{}»: restaura o duplica una con ese nombre",
            env.db,
            p.name
        );
    }
    // 1. El código: la carpeta tiene que estar en la rama y limpia, como un
    //    checkout dedicado (git worktree).
    let branch = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    if branch != env.branch {
        bail!(
            "{repo} está en la rama «{branch}», no en «{b}». Usa una carpeta solo para el \
             entorno: git worktree add <carpeta> {b}",
            b = env.branch
        );
    }
    let dirty = git(repo, &["status", "--porcelain", "--untracked-files=no"]).await?;
    if !dirty.is_empty() {
        bail!("{repo} tiene cambios sin commit; el build no los pisa:\n{dirty}");
    }
    let head = git(repo, &["rev-parse", "HEAD"]).await?;
    if head != tip {
        tx.log(format!("$ git merge --ff-only {}", env.target()));
        git(repo, &["merge", "--ff-only", "--quiet", tip])
            .await
            .context("la rama local se separó del remoto (no es fast-forward)")?;
    }
    let from = prev.unwrap_or(&head).to_string();

    // 2. Qué addons cambiaron.
    let files: Vec<String> = if from != tip {
        git(repo, &["diff", "--name-only", &from, tip])
            .await
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    } else {
        vec![]
    };
    tx.log(format!(
        "· {} archivo(s) cambiado(s) entre {} y {}",
        files.len(),
        &from[..from.len().min(7)],
        &tip[..tip.len().min(7)]
    ));
    let rel = addons_rel(repo, p)?;
    let host = p.addons_host().to_string();
    let has_manifest = |m: &str| Path::new(&host).join(m).join("__manifest__.py").exists();
    let mut changed: BTreeSet<String> = modules_of(&files, &rel)
        .into_iter()
        .filter(|m| has_manifest(m))
        .collect();
    if force && changed.is_empty() {
        changed = addons::scan(&host).into_iter().map(|a| a.name).collect();
        tx.log("· build forzado: se actualizan todos los addons propios instalados");
    }
    let python = files.iter().any(|f| f.ends_with(".py"));

    // 3. Solo los instalados en la BD: los demás no se instalan solos.
    let installed: Vec<String> = if changed.is_empty() {
        vec![]
    } else {
        let list = changed
            .iter()
            .map(|m| pg::literal(m))
            .collect::<Vec<_>>()
            .join(",");
        pg::query(
            p,
            &env.db,
            &format!(
                "SELECT name FROM ir_module_module WHERE state = 'installed' AND name IN ({list}) ORDER BY name"
            ),
        )
        .await?
        .into_iter()
        .filter_map(|r| r.into_iter().next())
        .collect()
    };
    for m in changed.iter().filter(|m| !installed.contains(m)) {
        tx.log(format!(
            "· {m}: cambió pero no está instalado en «{}»; no se toca",
            env.db
        ));
    }
    let mut status = Status::Ok;
    let mut notes = vec![];
    if changed.is_empty() {
        notes.push("ningún addon cambió".to_string());
    } else if installed.is_empty() {
        notes.push("sin módulos instalados que actualizar".to_string());
    } else {
        tx.log(format!("▶ actualizando {}", installed.join(", ")));
        let (msg, errors) = modules::run_counted(p, &env.db, false, &installed, tx, cancel).await?;
        if cancel.is_cancelled() {
            bail!("cancelado");
        }
        if errors > 0 {
            status = Status::Warning;
        }
        notes.push(msg);
    }
    done.from = Some(from.clone());
    done.modules = installed.clone();

    // 4. Reiniciar para cargar el Python nuevo (como Odoo.sh tras cada build).
    let mut restarted = false;
    if (!installed.is_empty() || python) && instance::status(p).await == "running" {
        tx.log("▶ reiniciando Odoo");
        instance::action(p, "restart", false, Dbs::Same, tx).await?;
        restarted = true;
        done.restarted = true;
    }

    // 5. Tests de lo actualizado.
    if env.tests && !installed.is_empty() {
        tx.log("▶ tests");
        let r = dev::run_tests(p, &env.db, &installed, "", tx, cancel).await?;
        let head = r.lines().next().unwrap_or_default().to_string();
        if !head.ends_with("OK") {
            status = Status::Warning;
        }
        notes.push(head);
    }
    Ok(Outcome {
        status,
        message: notes.join(" · "),
        modules: installed,
        restarted,
        from: Some(from),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_python_exception() {
        assert_eq!(
            exception_line(
                "TypeError: Model 'e2e.roto' inherits from non-existing model 'no.existe'."
            )
            .as_deref(),
            Some("TypeError: Model 'e2e.roto' inherits from non-existing model 'no.existe'.")
        );
        assert_eq!(
            exception_line("odoo.exceptions.ValidationError: falta el RNC").as_deref(),
            Some("odoo.exceptions.ValidationError: falta el RNC")
        );
        assert!(
            exception_line("2026-12-09 23:30:54,828 28 ERROR db odoo.modules.registry: Failed")
                .is_none()
        );
        assert!(exception_line("    raise TypeError(\"x\")").is_none());
    }

    #[test]
    fn files_map_to_their_addon() {
        let files: Vec<String> = [
            "addons/acme_ventas/models/sale.py",
            "addons/acme_ventas/__manifest__.py",
            "addons/acme_rrhh/views/x.xml",
            "addons/README.md",
            "docs/guia.md",
            "addons/.github/workflows/ci.yml",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let got: Vec<_> = modules_of(&files, "addons").into_iter().collect();
        assert_eq!(got, ["acme_rrhh", "acme_ventas"]);
        // Addons en la raíz del repo.
        let root: Vec<String> = vec!["acme/models/a.py".into(), "README.md".into()];
        assert_eq!(
            modules_of(&root, "").into_iter().collect::<Vec<_>>(),
            ["acme"]
        );
    }
}
