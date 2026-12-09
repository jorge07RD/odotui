//! El servidor de desarrollo, a lo Odoo.sh: `odotui daemon` corre aparte de
//! la TUI (sobrevive a ella), mantiene vivos los entornos, despliega lo que
//! llega a su rama y sirve una página web. La TUI lo enciende, lo apaga y lo
//! ve por los archivos de `~/.local/state/odotui/server/`.

pub mod builds;
pub mod daemon;
pub mod deploy;
pub mod web;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::odoo::{instance, running::Running};

pub fn dir() -> PathBuf {
    instance::state_dir().join("server")
}

fn pid_path() -> PathBuf {
    dir().join("daemon.pid")
}

pub fn log_path() -> PathBuf {
    dir().join("daemon.log")
}

fn snapshot_path() -> PathBuf {
    dir().join("state.json")
}

/// Nombre de archivo seguro para un entorno.
pub fn slug(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Un proceso vivo (no zombi).
pub fn alive(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    !stat
        .rsplit_once(')')
        .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
}

/// Pid del daemon si está corriendo.
pub fn pid() -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(pid_path())
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let ours = String::from_utf8_lossy(&cmdline).contains("daemon");
    (ours && alive(pid)).then_some(pid)
}

/// Lanza `odotui daemon` en segundo plano con la misma config.
pub fn start(cfg_path: &Path) -> Result<i32> {
    if let Some(pid) = pid() {
        bail!("el daemon ya corre (pid {pid})");
    }
    use std::os::unix::process::CommandExt;
    std::fs::create_dir_all(dir())?;
    let exe = std::env::current_exe().context("¿dónde está odotui?")?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())?;
    let mut child = std::process::Command::new(exe)
        .arg("daemon")
        .arg("-c")
        .arg(cfg_path)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        // Grupo propio: un Ctrl+C en la terminal de la TUI no le llega.
        .process_group(0)
        .spawn()
        .context("no pude lanzar el daemon")?;
    let pid = child.id() as i32;
    // Alguien tiene que recogerlo al morir para que no quede zombi.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// SIGTERM y, si no cierra en 5 s, SIGKILL.
pub async fn stop() -> Result<()> {
    let Some(pid) = pid() else {
        bail!("el daemon no está corriendo");
    };
    // SAFETY: kill(2) con un pid verificado en /proc.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if !alive(pid) {
            let _ = std::fs::remove_file(pid_path());
            return Ok(());
        }
    }
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let _ = std::fs::remove_file(pid_path());
    Ok(())
}

/// Lo que ve el daemon de cada entorno.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnvStatus {
    pub name: String,
    /// `running`, `detenido`, `exited`…
    pub odoo: String,
    /// Commit desplegado (el del último build).
    #[serde(default)]
    pub deployed: Option<String>,
    /// La punta de la rama si es distinta de lo desplegado.
    #[serde(default)]
    pub pending: Option<String>,
    #[serde(default)]
    pub building: bool,
    #[serde(default)]
    pub checked: Option<DateTime<Local>>,
    /// Lo último que hizo el keep-alive («levantado a las 10:32»).
    #[serde(default)]
    pub alive_note: Option<String>,
    /// Por qué no se pudo revisar la rama.
    #[serde(default)]
    pub error: Option<String>,
}

/// El estado del daemon, en `state.json` (lo leen la TUI y la web).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub pid: i32,
    pub started: Option<DateTime<Local>>,
    pub updated: Option<DateTime<Local>>,
    /// URL de la página, si está activa.
    #[serde(default)]
    pub web: Option<String>,
    /// Por qué no pudo abrir el puerto.
    #[serde(default)]
    pub web_error: Option<String>,
    #[serde(default)]
    pub envs: Vec<EnvStatus>,
    #[serde(default)]
    pub running: Vec<Running>,
}

impl Snapshot {
    pub fn env(&self, name: &str) -> Option<&EnvStatus> {
        self.envs.iter().find(|e| e.name == name)
    }

    pub fn save(&self) -> Result<()> {
        write_atomic(&snapshot_path(), &serde_json::to_vec_pretty(self)?)
    }
}

/// El último estado escrito por el daemon, si corre.
pub fn snapshot() -> Option<Snapshot> {
    pid()?;
    serde_json::from_slice(&std::fs::read(snapshot_path()).ok()?).ok()
}

pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn trigger_dir() -> PathBuf {
    dir().join("trigger")
}

/// Pide al daemon un build del entorno (lo recoge en unos segundos).
pub fn request_build(env: &str, trigger: &str) -> Result<()> {
    std::fs::create_dir_all(trigger_dir())?;
    std::fs::write(trigger_dir().join(slug(env)), trigger)?;
    Ok(())
}

/// Los pedidos pendientes (entorno en slug, origen); los borra al leerlos.
pub fn take_requests() -> Vec<(String, String)> {
    let Ok(rd) = std::fs::read_dir(trigger_dir()) else {
        return vec![];
    };
    rd.flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let what = std::fs::read_to_string(e.path()).unwrap_or_default();
            std::fs::remove_file(e.path()).ok()?;
            Some((name, what.trim().to_string()))
        })
        .collect()
}

/// Un build a la vez por entorno, aunque lo pidan la TUI y el daemon.
pub struct Lock(PathBuf);

impl Lock {
    pub fn take(env: &str) -> Result<Self> {
        let path = dir().join("builds").join(format!("{}.lock", slug(env)));
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(pid) = raw.trim().parse::<i32>()
            && alive(pid)
        {
            bail!("ya hay un build de «{env}» en curso (pid {pid})");
        }
        std::fs::write(&path, std::process::id().to_string())?;
        Ok(Self(path))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Si hay un build en curso de ese entorno (de cualquier proceso).
pub fn locked(env: &str) -> bool {
    let path = dir().join("builds").join(format!("{}.lock", slug(env)));
    std::fs::read_to_string(path)
        .ok()
        .and_then(|r| r.trim().parse::<i32>().ok())
        .is_some_and(alive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_file_safe() {
        assert_eq!(slug("testing"), "testing");
        assert_eq!(slug("rd/prueba 1"), "rd_prueba_1");
    }
}
