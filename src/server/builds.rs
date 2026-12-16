//! Historial de builds por entorno (`builds/<entorno>.json`) y el log de cada
//! uno (`builds/<entorno>/<n>.log`).

use std::path::PathBuf;

use anyhow::Result;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use super::{dir, slug, write_atomic};

/// Cuántos builds se guardan por entorno.
const KEEP: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Ok,
    /// Desplegado, pero con errores en el log o tests fallidos.
    Warning,
    Failed,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Running => "en curso",
            Status::Ok => "ok",
            Status::Warning => "con avisos",
            Status::Failed => "falló",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Build {
    pub id: u64,
    pub at: DateTime<Local>,
    /// `push`, `manual`, `webhook`, `base` (la línea base, sin desplegar nada).
    pub trigger: String,
    pub commit: String,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub subject: String,
    pub status: Status,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub modules: Vec<String>,
    #[serde(default)]
    pub restarted: bool,
    #[serde(default)]
    pub secs: u64,
}

impl Build {
    pub fn short(&self) -> &str {
        &self.commit[..self.commit.len().min(7)]
    }
}

fn history_path(env: &str) -> PathBuf {
    dir().join("builds").join(format!("{}.json", slug(env)))
}

pub fn log_path(env: &str, id: u64) -> PathBuf {
    dir()
        .join("builds")
        .join(slug(env))
        .join(format!("{id}.log"))
}

/// Los builds del entorno, el más reciente primero.
pub fn load(env: &str) -> Vec<Build> {
    std::fs::read(history_path(env))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn save(env: &str, builds: &[Build]) -> Result<()> {
    let keep = &builds[..builds.len().min(KEEP)];
    write_atomic(&history_path(env), &serde_json::to_vec_pretty(keep)?)?;
    // Los logs de los que ya no están en el historial sobran.
    if let Some(oldest) = keep.last()
        && let Ok(rd) = std::fs::read_dir(dir().join("builds").join(slug(env)))
    {
        for e in rd.flatten() {
            let id = e
                .file_name()
                .to_string_lossy()
                .trim_end_matches(".log")
                .parse::<u64>();
            if id.is_ok_and(|id| id < oldest.id) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Ok(())
}

/// Pone (o reemplaza, por id) un build al principio del historial.
pub fn upsert(env: &str, b: &Build) -> Result<()> {
    let mut all = load(env);
    all.retain(|x| x.id != b.id);
    all.insert(0, b.clone());
    all.sort_by_key(|b| std::cmp::Reverse(b.id));
    save(env, &all)
}

/// El commit desplegado: el del último build que tocó el código.
pub fn deployed(builds: &[Build]) -> Option<&str> {
    builds
        .iter()
        .find(|b| {
            b.status != Status::Running
                && !(b.status == Status::Failed && b.from.is_none() && b.trigger != "base")
        })
        .map(|b| b.commit.as_str())
}

/// Un build que quedó «en curso» porque su proceso murió.
pub fn abandoned(b: &Build, env: &str) -> bool {
    b.status == Status::Running && !super::locked(env)
}

/// Las últimas `n` líneas del log de un build.
pub fn read_log(env: &str, id: u64, n: usize) -> Vec<String> {
    let raw = std::fs::read(log_path(env, id)).unwrap_or_default();
    let text = String::from_utf8_lossy(&raw);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(id: u64, status: Status, trigger: &str, from: Option<&str>) -> Build {
        Build {
            id,
            at: Local::now(),
            trigger: trigger.into(),
            commit: format!("c{id}"),
            from: from.map(String::from),
            author: String::new(),
            subject: String::new(),
            status,
            message: String::new(),
            modules: vec![],
            restarted: false,
            secs: 0,
        }
    }

    #[test]
    fn deployed_skips_running_and_builds_that_never_pulled() {
        let all = vec![
            b(4, Status::Running, "push", Some("c3")),
            // Falló antes de traer el código (rama equivocada): no cuenta.
            b(3, Status::Failed, "push", None),
            b(2, Status::Warning, "push", Some("c1")),
            b(1, Status::Ok, "base", None),
        ];
        assert_eq!(deployed(&all), Some("c2"));
        assert_eq!(deployed(&all[3..]), Some("c1"));
        assert_eq!(deployed(&[]), None);
    }
}
