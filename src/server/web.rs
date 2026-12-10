//! La página del daemon y su API: HTTP/1.1 mínimo, una petición por conexión.
//!
//! Seguridad: por defecto escucha solo en 127.0.0.1 y exige que el `Host` sea
//! local (contra DNS rebinding); fuera de la máquina exige `token`. Toda
//! acción (POST) pide la cabecera `X-Odotui`, que un formulario de otra web no
//! puede poner. Los webhooks (`/hook/<entorno>`) se validan con el `secret`
//! del entorno: `?secret=`, `X-Gitlab-Token` o la firma `X-Hub-Signature-256`
//! de GitHub.

use std::{collections::HashMap, sync::Arc};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use super::{builds, daemon::Shared};
use crate::{
    config::{Config, Env, Server},
    jobs::Tx,
    odoo::{
        instance::{self, Dbs},
        login,
    },
};

const PAGE: &str = include_str!("index.html");
/// Public Sans y JetBrains Mono (SIL Open Font License), servidas desde aquí:
/// la página no carga nada de fuera.
const SANS: &[u8] = include_bytes!("fonts/public-sans.woff2");
const MONO: &[u8] = include_bytes!("fonts/jetbrains-mono.woff2");
const MAX_HEAD: usize = 16 << 10;
/// Los push de GitHub pueden ser grandes.
const MAX_BODY: usize = 8 << 20;

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    fn header(&self, k: &str) -> Option<&str> {
        self.headers
            .get(&k.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn cookie(&self, name: &str) -> Option<&str> {
        self.header("cookie")?.split(';').find_map(|c| {
            let (k, v) = c.trim().split_once('=')?;
            (k == name).then_some(v)
        })
    }
}

pub struct Response {
    status: u16,
    ctype: &'static str,
    body: Vec<u8>,
    extra: Vec<String>,
}

impl Response {
    fn json(status: u16, v: Value) -> Self {
        Self {
            status,
            ctype: "application/json; charset=utf-8",
            body: v.to_string().into_bytes(),
            extra: vec![],
        }
    }

    fn error(status: u16, msg: impl Into<String>) -> Self {
        Self::json(status, json!({"ok": false, "error": msg.into()}))
    }

    fn ok(msg: impl Into<String>) -> Self {
        Self::json(200, json!({"ok": true, "message": msg.into()}))
    }

    fn bytes(&self) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            202 => "Accepted",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            413 => "Payload Too Large",
            _ => "Error",
        };
        let mut head = format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
             X-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n",
            self.status,
            self.ctype,
            self.body.len()
        );
        for h in &self.extra {
            head.push_str(h);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let digit = |c: u8| (c as char).to_digit(16);
                match (digit(b[i + 1]), digit(b[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// La cabecera y el cuerpo de la petición; `Err` con la respuesta si no vale.
pub fn parse(head: &str, body: Vec<u8>) -> Result<Request, Response> {
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Err(Response::error(400, "petición inválida"));
    };
    let (path, qs) = target.split_once('?').unwrap_or((target, ""));
    let query = qs
        .split('&')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (!k.is_empty()).then(|| (unescape(k), unescape(v)))
        })
        .collect();
    let headers = lines
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect();
    Ok(Request {
        method: method.to_string(),
        path: unescape(path),
        query,
        headers,
        body,
    })
}

async fn read_request(sock: &mut TcpStream) -> Result<Request, Response> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(Response::error(413, "cabecera demasiado grande"));
        }
        match sock.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(Response::error(400, "conexión cerrada")),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut body = buf[end + 4..].to_vec();
    let len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    if len > MAX_BODY {
        return Err(Response::error(413, "cuerpo demasiado grande"));
    }
    while body.len() < len {
        match sock.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(len);
    parse(&head, body)
}

pub async fn serve(listener: TcpListener, shared: Arc<Shared>) {
    while let Ok((mut sock, _)) = listener.accept().await {
        let shared = shared.clone();
        tokio::spawn(async move {
            let resp = match tokio::time::timeout(
                std::time::Duration::from_secs(15),
                read_request(&mut sock),
            )
            .await
            {
                Ok(Ok(req)) => handle(&req, &shared).await,
                Ok(Err(resp)) => resp,
                Err(_) => Response::error(400, "tardó demasiado"),
            };
            let _ = sock.write_all(&resp.bytes()).await;
            let _ = sock.shutdown().await;
        });
    }
}

/// Comparación en tiempo constante.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    let inner = Sha256::new()
        .chain_update(&ipad)
        .chain_update(msg)
        .finalize();
    Sha256::new()
        .chain_update(&opad)
        .chain_update(inner)
        .finalize()
        .into()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Si el webhook trae el secreto del entorno (en cualquiera de sus formas).
pub fn hook_allowed(req: &Request, secret: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    if let Some(s) = req.query.get("secret") {
        return same(s.as_bytes(), secret.as_bytes());
    }
    if let Some(t) = req.header("x-gitlab-token") {
        return same(t.as_bytes(), secret.as_bytes());
    }
    if let Some(sig) = req.header("x-hub-signature-256") {
        let want = format!("sha256={}", hex(&hmac_sha256(secret.as_bytes(), &req.body)));
        return same(sig.as_bytes(), want.as_bytes());
    }
    false
}

/// El `Host` es esta máquina (si la web es solo local).
pub fn host_allowed(req: &Request, server: &Server) -> bool {
    if !server.loopback() {
        return true;
    }
    let host = req.header("host").unwrap_or_default();
    let name = if host.starts_with('[') {
        host.split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        host.split(':').next().unwrap_or_default().to_string()
    };
    matches!(name.as_str(), "localhost" | "127.0.0.1" | "[::1]")
}

fn token_ok(req: &Request, server: &Server) -> bool {
    if server.token.is_empty() {
        return true;
    }
    let t = server.token.as_bytes();
    req.query
        .get("token")
        .is_some_and(|q| same(q.as_bytes(), t))
        || req
            .cookie("odotui_token")
            .is_some_and(|c| same(c.as_bytes(), t))
}

pub async fn handle(req: &Request, shared: &Arc<Shared>) -> Response {
    let cfg = match shared.config() {
        Ok(c) => c,
        Err(e) => return Response::error(500, format!("config: {e:#}")),
    };
    let server = cfg.server();
    let segs: Vec<&str> = req.path.trim_matches('/').split('/').collect();

    if let ["hook", name] = segs.as_slice() {
        return hook(req, &cfg, name, shared);
    }
    if !host_allowed(req, &server) {
        return Response::error(403, "solo desde esta máquina (Host no local)");
    }
    if !token_ok(req, &server) {
        return Response::error(403, "falta el token: entra con /?token=…");
    }
    if req.method == "POST" && req.header("x-odotui").is_none() {
        return Response::error(403, "falta la cabecera X-Odotui");
    }

    match (req.method.as_str(), segs.as_slice()) {
        ("GET", [""]) => {
            let mut r = Response {
                status: 200,
                ctype: "text/html; charset=utf-8",
                body: PAGE.as_bytes().to_vec(),
                extra: vec![
                    "Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; \
                     script-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'"
                        .into(),
                ],
            };
            if let Some(t) = req.query.get("token")
                && !server.token.is_empty()
            {
                r.extra.push(format!(
                    "Set-Cookie: odotui_token={t}; Path=/; HttpOnly; SameSite=Strict"
                ));
            }
            r
        }
        ("GET", ["fonts", font]) => {
            let body = match *font {
                "public-sans.woff2" => SANS,
                "jetbrains-mono.woff2" => MONO,
                _ => return Response::error(404, "no existe"),
            };
            Response {
                status: 200,
                ctype: "font/woff2",
                body: body.to_vec(),
                extra: vec![],
            }
        }
        ("GET", ["api", "state"]) => Response::json(200, state(&cfg, shared)),
        ("GET", ["api", "log", env, id]) => {
            let Ok(id) = id.parse::<u64>() else {
                return Response::error(400, "id inválido");
            };
            if cfg.env(env).is_none() {
                return Response::error(404, "no existe ese entorno");
            }
            let n = req
                .query
                .get("n")
                .and_then(|n| n.parse().ok())
                .unwrap_or(600usize)
                .min(5000);
            Response::json(200, json!({"lines": builds::read_log(env, id, n)}))
        }
        ("GET", ["api", "daemon-log"]) => {
            let raw = std::fs::read(super::log_path()).unwrap_or_default();
            let text = String::from_utf8_lossy(&raw);
            let lines: Vec<&str> = text.lines().collect();
            let tail = &lines[lines.len().saturating_sub(200)..];
            Response::json(200, json!({"lines": tail}))
        }
        ("POST", ["api", "env", name, action]) => env_action(&cfg, name, action, shared).await,
        ("GET", _) => Response::error(404, "no existe"),
        _ => Response::error(405, "método no permitido"),
    }
}

fn hook(req: &Request, cfg: &Config, name: &str, shared: &Arc<Shared>) -> Response {
    let Some(env) = cfg.env(name) else {
        return Response::error(404, "no existe");
    };
    if req.method != "POST" {
        return Response::error(405, "usa POST");
    }
    if !hook_allowed(req, &env.secret) {
        return Response::error(403, "secreto inválido");
    }
    // Un push a otra rama no es para este entorno.
    if let Ok(v) = serde_json::from_slice::<Value>(&req.body)
        && let Some(r) = v.get("ref").and_then(Value::as_str)
        && r != format!("refs/heads/{}", env.branch)
    {
        return Response::ok(format!(
            "{r} no es la rama de «{}»; nada que hacer",
            env.name
        ));
    }
    let Some(p) = cfg.profile(&env.profile).cloned() else {
        return Response::error(409, format!("no existe el perfil «{}»", env.profile));
    };
    super::daemon::spawn_build(shared, env.clone(), p, "webhook".into(), false);
    Response::json(202, json!({"ok": true, "message": "build en camino"}))
}

fn env_json(env: &Env, cfg: &Config, shared: &Shared) -> Value {
    let p = cfg.profile(&env.profile);
    let status = shared
        .snap
        .lock()
        .ok()
        .and_then(|s| s.env(&env.name).cloned())
        .unwrap_or_default();
    let all = builds::load(&env.name);
    json!({
        "name": env.name,
        "profile": env.profile,
        "db": env.db,
        "mode": p.map(|p| p.mode.as_str()),
        "odoo_url": p.map(|p| p.url()),
        "keep_alive": env.keep_alive,
        "auto_deploy": env.auto_deploy,
        "tests": env.tests,
        "branch": env.branch,
        "remote": env.remote,
        "target": env.target(),
        "hook": !env.secret.is_empty(),
        "status": status,
        "builds": &all[..all.len().min(12)],
    })
}

fn state(cfg: &Config, shared: &Shared) -> Value {
    let server = cfg.server();
    let snap = shared.snap.lock().map(|s| s.clone()).unwrap_or_default();
    json!({
        "now": chrono::Local::now(),
        "version": env!("CARGO_PKG_VERSION"),
        "daemon": {
            "pid": snap.pid,
            "started": snap.started,
            "web": snap.web,
            "interval": server.interval,
        },
        "envs": cfg.envs.iter().map(|e| env_json(e, cfg, shared)).collect::<Vec<_>>(),
        "running": snap.running,
        "profiles": cfg.profiles.iter().map(|p| json!({
            "name": p.name, "mode": p.mode.as_str(), "url": p.url(),
        })).collect::<Vec<_>>(),
    })
}

/// Cambia una casilla del entorno en la config (la TUI la relee sola).
fn toggle(cfg_path: &std::path::Path, name: &str, field: &str) -> anyhow::Result<bool> {
    let mut cfg = Config::load(cfg_path)?;
    let Some(env) = cfg.envs.iter_mut().find(|e| e.name == name) else {
        anyhow::bail!("no existe ese entorno");
    };
    let slot = match field {
        "keep_alive" => &mut env.keep_alive,
        "auto_deploy" => &mut env.auto_deploy,
        "tests" => &mut env.tests,
        _ => anyhow::bail!("no se puede cambiar «{field}»"),
    };
    *slot = !*slot;
    let now = *slot;
    cfg.save(cfg_path)?;
    Ok(now)
}

async fn env_action(cfg: &Config, name: &str, action: &str, shared: &Arc<Shared>) -> Response {
    let Some(env) = cfg.env(name).cloned() else {
        return Response::error(404, "no existe ese entorno");
    };
    let Some(p) = cfg.profile(&env.profile).cloned() else {
        return Response::error(409, format!("no existe el perfil «{}»", env.profile));
    };
    match action {
        "deploy" => {
            if !env.follows_branch() {
                return Response::error(409, "el entorno no sigue ninguna rama");
            }
            super::daemon::spawn_build(shared, env, p, "manual".into(), true);
            Response::json(202, json!({"ok": true, "message": "build en camino"}))
        }
        "start" | "stop" | "restart" => {
            let dbs = if p.is_docker() {
                Dbs::All
            } else {
                Dbs::Only(env.db.clone())
            };
            match instance::action(&p, action, false, dbs, &Tx::detached()).await {
                Ok(msg) => Response::ok(msg),
                Err(e) => Response::error(409, format!("{e:#}")),
            }
        }
        "login" => match login::connect(&p, &env.db, None, false).await {
            Ok(msg) => {
                let url = msg
                    .split_whitespace()
                    .find(|w| w.starts_with("http"))
                    .unwrap_or_default()
                    .to_string();
                Response::json(200, json!({"ok": true, "url": url, "message": msg}))
            }
            Err(e) => Response::error(409, format!("{e:#}")),
        },
        "keep_alive" | "auto_deploy" | "tests" => match toggle(&shared.cfg_path, name, action) {
            Ok(on) => Response::json(200, json!({"ok": true, "on": on})),
            Err(e) => Response::error(409, format!("{e:#}")),
        },
        _ => Response::error(404, "acción desconocida"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(head: &str, body: &[u8]) -> Request {
        parse(head, body.to_vec()).unwrap_or_else(|_| panic!("no parsea"))
    }

    #[test]
    fn hmac_matches_rfc4231() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn parses_path_query_and_headers() {
        let r = req(
            "GET /api/log/rd%20test/3?n=50&x HTTP/1.1\r\nHost: localhost:8099\r\nX-Odotui: 1",
            b"",
        );
        assert_eq!(r.path, "/api/log/rd test/3");
        assert_eq!(r.query.get("n").map(String::as_str), Some("50"));
        assert_eq!(r.header("X-ODOTUI"), Some("1"));
    }

    #[test]
    fn only_local_hosts_when_loopback() {
        let local = Server::default();
        let ok = |h: &str| host_allowed(&req(&format!("GET / HTTP/1.1\r\nHost: {h}"), b""), &local);
        assert!(ok("localhost:8099"));
        assert!(ok("127.0.0.1:8099"));
        assert!(ok("[::1]:8099"));
        assert!(!ok("evil.example:8099"), "DNS rebinding");
        let open = Server {
            bind: "0.0.0.0".into(),
            token: "t".into(),
            ..Default::default()
        };
        assert!(host_allowed(
            &req("GET / HTTP/1.1\r\nHost: 10.0.0.5:8099", b""),
            &open
        ));
    }

    #[test]
    fn token_by_query_or_cookie() {
        let s = Server {
            token: "abc".into(),
            ..Default::default()
        };
        assert!(token_ok(&req("GET /?token=abc HTTP/1.1", b""), &s));
        assert!(token_ok(
            &req(
                "GET /api/state HTTP/1.1\r\nCookie: a=1; odotui_token=abc",
                b""
            ),
            &s
        ));
        assert!(!token_ok(&req("GET /api/state HTTP/1.1", b""), &s));
        assert!(token_ok(&req("GET / HTTP/1.1", b""), &Server::default()));
    }

    #[test]
    fn webhook_secrets() {
        let body = br#"{"ref":"refs/heads/testing"}"#;
        assert!(hook_allowed(
            &req("POST /hook/t?secret=s3 HTTP/1.1", body),
            "s3"
        ));
        assert!(!hook_allowed(
            &req("POST /hook/t?secret=no HTTP/1.1", body),
            "s3"
        ));
        assert!(hook_allowed(
            &req("POST /hook/t HTTP/1.1\r\nX-Gitlab-Token: s3", body),
            "s3"
        ));
        let sig = format!("sha256={}", hex(&hmac_sha256(b"s3", body)));
        assert!(hook_allowed(
            &req(
                &format!("POST /hook/t HTTP/1.1\r\nX-Hub-Signature-256: {sig}"),
                body
            ),
            "s3"
        ));
        assert!(!hook_allowed(
            &req(
                &format!("POST /hook/t HTTP/1.1\r\nX-Hub-Signature-256: {sig}"),
                b"otro"
            ),
            "s3"
        ));
        assert!(!hook_allowed(
            &req("POST /hook/t?secret= HTTP/1.1", body),
            ""
        ));
    }
}
