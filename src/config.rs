//! Perfiles de conexión en `~/.config/odotui/config.toml`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Odoo y/o Postgres en contenedores: los comandos van por `docker exec`.
    #[default]
    Docker,
    /// Odoo con `odoo-bin` y Postgres en el sistema.
    Local,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Docker => "docker",
            Mode::Local => "local",
        }
    }
}

fn is_empty(s: &str) -> bool {
    s.is_empty()
}

fn default_port() -> u16 {
    5432
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub mode: Mode,
    /// Host de Postgres tal como lo ve Odoo (en docker suele ser `db`).
    #[serde(default, skip_serializing_if = "is_empty")]
    pub pg_host: String,
    #[serde(default = "default_port")]
    pub pg_port: u16,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub pg_user: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub pg_password: String,
    /// Contenedor de Postgres; si hay, `psql` corre dentro (contra 127.0.0.1).
    #[serde(default, skip_serializing_if = "is_empty")]
    pub pg_container: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub odoo_container: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub odoo_url: String,
    /// Carpetas `<nombre>/dump.sql` en esta máquina.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub backups_dir: String,
    /// En docker es la ruta dentro del contenedor de Odoo.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub filestore_dir: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub odoo_bin: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub python: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub odoo_conf: String,
    /// Carpeta de addons propios tal como la ve Odoo (para `scaffold`).
    #[serde(default, skip_serializing_if = "is_empty")]
    pub addons_dir: String,
    /// La misma carpeta en esta máquina (el bind mount en docker); vacío en
    /// local = `addons_dir`. Sirve para leer los `__manifest__.py`.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub addons_host_dir: String,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            name: String::new(),
            mode: Mode::Docker,
            pg_host: String::new(),
            pg_port: default_port(),
            pg_user: String::new(),
            pg_password: String::new(),
            pg_container: String::new(),
            odoo_container: String::new(),
            odoo_url: String::new(),
            backups_dir: String::new(),
            filestore_dir: String::new(),
            odoo_bin: String::new(),
            python: String::new(),
            odoo_conf: String::new(),
            addons_dir: String::new(),
            addons_host_dir: String::new(),
        }
    }
}

impl Profile {
    pub fn is_docker(&self) -> bool {
        self.mode == Mode::Docker
    }

    pub fn url(&self) -> &str {
        if self.odoo_url.is_empty() {
            "http://localhost:8069"
        } else {
            &self.odoo_url
        }
    }

    /// Dónde leer los addons propios en esta máquina.
    pub fn addons_host(&self) -> &str {
        if !self.addons_host_dir.is_empty() || self.is_docker() {
            &self.addons_host_dir
        } else {
            &self.addons_dir
        }
    }

    pub fn filestore(&self) -> String {
        if !self.filestore_dir.is_empty() {
            return self.filestore_dir.clone();
        }
        match self.mode {
            Mode::Docker => "/var/lib/odoo/filestore".into(),
            Mode::Local => dirs::data_local_dir()
                .map(|d| d.join("Odoo/filestore").display().to_string())
                .unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile: Option<String>,
    /// Íconos de Nerd Font (por defecto sí); `false` para terminales sin ella.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icons: Option<bool>,
    /// Animación de entrada al abrir la TUI (por defecto sí).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intro: Option<bool>,
    #[serde(default, rename = "profile")]
    pub profiles: Vec<Profile>,
    /// El daemon (`odotui daemon`): página web y cada cuánto revisa.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<Server>,
    /// Entornos que el daemon cuida, como las ramas de Odoo.sh.
    #[serde(default, rename = "env", skip_serializing_if = "Vec::is_empty")]
    pub envs: Vec<Env>,
}

fn default_web_port() -> u16 {
    8099
}

fn default_interval() -> u64 {
    30
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// `[server]`: lo que hace el daemon además de cuidar los entornos.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// Servir la página web.
    #[serde(default, skip_serializing_if = "is_false")]
    pub web: bool,
    #[serde(default = "default_web_port")]
    pub port: u16,
    /// Dirección donde escucha; vacío = 127.0.0.1 (solo esta máquina). Fuera
    /// de ella exige `token`.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub bind: String,
    /// Clave para entrar desde otra máquina (`/?token=…`).
    #[serde(default, skip_serializing_if = "is_empty")]
    pub token: String,
    /// Segundos entre revisiones de las ramas.
    #[serde(default = "default_interval")]
    pub interval: u64,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            web: false,
            port: default_web_port(),
            bind: String::new(),
            token: String::new(),
            interval: default_interval(),
        }
    }
}

impl Server {
    pub fn bind(&self) -> &str {
        if self.bind.is_empty() {
            "127.0.0.1"
        } else {
            &self.bind
        }
    }

    /// Solo se puede entrar desde esta máquina.
    pub fn loopback(&self) -> bool {
        matches!(self.bind(), "127.0.0.1" | "localhost" | "::1")
    }

    pub fn url(&self) -> String {
        let host = if self.loopback() || self.bind() == "0.0.0.0" {
            "localhost"
        } else {
            self.bind()
        };
        format!("http://{host}:{}", self.port)
    }
}

/// `[[env]]`: una BD de un perfil que el daemon mantiene viva y, si sigue
/// una rama de git, actualiza al subir a ella (el «build» de Odoo.sh).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Env {
    pub name: String,
    pub profile: String,
    pub db: String,
    /// Si Odoo se cae (o el contenedor se para), volver a levantarlo.
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep_alive: bool,
    /// Rama a seguir; vacía = sin despliegues.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub branch: String,
    /// Remoto del que traer la rama (`origin`); vacío = la rama local.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub remote: String,
    /// Carpeta del repositorio en esta máquina; vacío = la que contiene los
    /// addons propios del perfil.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub repo: String,
    /// Al llegar commits nuevos, desplegarlos solo.
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_deploy: bool,
    /// Correr los tests de los módulos actualizados en cada build.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tests: bool,
    /// Clave del webhook (`POST /hook/<entorno>?secret=…`); vacía = sin webhook.
    #[serde(default, skip_serializing_if = "is_empty")]
    pub secret: String,
}

impl Env {
    pub fn follows_branch(&self) -> bool {
        !self.branch.is_empty()
    }

    /// `origin/testing` o `testing`.
    pub fn target(&self) -> String {
        if self.remote.is_empty() {
            self.branch.clone()
        } else {
            format!("{}/{}", self.remote, self.branch)
        }
    }
}

pub fn default_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("odotui/config.toml")
}

impl Config {
    /// Sin archivo = config vacía (se crea al guardar el primer perfil).
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(raw) => toml::from_str(&raw).with_context(|| format!("{}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("{}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let raw = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, raw)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn server(&self) -> Server {
        self.server.clone().unwrap_or_default()
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    pub fn env(&self, name: &str) -> Option<&Env> {
        self.envs.iter().find(|e| e.name == name)
    }

    pub fn default_index(&self) -> usize {
        self.default_profile
            .as_ref()
            .and_then(|n| self.profiles.iter().position(|p| &p.name == n))
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let cfg = Config {
            theme: Some("gruvbox".into()),
            default_profile: Some("dev".into()),
            icons: Some(false),
            intro: Some(false),
            profiles: vec![
                Profile {
                    name: "dev".into(),
                    mode: Mode::Docker,
                    pg_host: "db".into(),
                    pg_port: 5432,
                    pg_user: "odoo".into(),
                    pg_password: "odoo".into(),
                    pg_container: "odoo-db-1".into(),
                    odoo_container: "odoo-web-1".into(),
                    ..Default::default()
                },
                Profile {
                    name: "local".into(),
                    mode: Mode::Local,
                    pg_host: "localhost".into(),
                    pg_port: 5433,
                    pg_user: "jorge".into(),
                    odoo_bin: "/opt/odoo/odoo-bin".into(),
                    ..Default::default()
                },
            ],
            server: Some(Server {
                web: true,
                ..Default::default()
            }),
            envs: vec![Env {
                name: "testing".into(),
                profile: "dev".into(),
                db: "acme_testing".into(),
                keep_alive: true,
                branch: "testing".into(),
                remote: "origin".into(),
                auto_deploy: true,
                ..Default::default()
            }],
        };
        let raw = toml::to_string_pretty(&cfg).unwrap();
        assert!(raw.contains("[[profile]]"));
        assert!(raw.contains("[[env]]") && raw.contains("[server]"), "{raw}");
        let back: Config = toml::from_str(&raw).unwrap();
        assert_eq!(back, cfg);
        assert_eq!(back.default_index(), 0);
    }

    #[test]
    fn example_parses() {
        let cfg: Config = toml::from_str(include_str!("../config.example.toml")).unwrap();
        assert_eq!(cfg.profiles.len(), 2);
        assert_eq!(cfg.profiles[1].mode, Mode::Local);
        assert_eq!(cfg.server().port, 8099);
        assert_eq!(cfg.envs[0].target(), "origin/testing");
    }
}
