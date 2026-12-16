//! odotui: herramientas de desarrollo para Odoo en la terminal, usables
//! igual con el mouse que con el teclado.

use std::{io::stdout, path::PathBuf, time::Duration};

use anyhow::Result;
use ratatui::crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    },
    execute,
};
use tokio::sync::mpsc;

use odotui::{ai, app::App, config, config::Config, input::HitMap, ui};

const USAGE: &str = "\
odotui — herramientas de desarrollo para Odoo

uso: odotui [mcp | daemon] [-c config.toml] [--init]

  mcp                 servidor MCP por stdio para que una IA maneje odotui
                      (si la TUI está abierta, lo hace en ella y se ve en vivo)
  daemon              servidor de desarrollo a lo Odoo.sh: mantiene vivos los
                      entornos, despliega lo que llega a su rama y sirve la web
                      (se enciende y apaga desde la pestaña Servidor)
  -c, --config RUTA   config a usar (por defecto ~/.config/odotui/config.toml)
      --init          escribe una config de ejemplo y sale
  -h, --help          esta ayuda";

#[tokio::main]
async fn main() -> Result<()> {
    let mut cfg_path = config::default_path();
    let mut init = false;
    let mut mcp = false;
    let mut daemon = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-c" | "--config" => match args.next() {
                Some(p) => cfg_path = PathBuf::from(p),
                None => anyhow::bail!("falta la ruta tras {a}"),
            },
            "--init" => init = true,
            "mcp" => mcp = true,
            "daemon" => daemon = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => anyhow::bail!("argumento desconocido: {other}\n\n{USAGE}"),
        }
    }
    if init {
        if cfg_path.exists() {
            anyhow::bail!("{} ya existe", cfg_path.display());
        }
        if let Some(dir) = cfg_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&cfg_path, include_str!("../config.example.toml"))?;
        println!("config de ejemplo en {}", cfg_path.display());
        return Ok(());
    }
    if mcp {
        // stdout es del protocolo: nada más puede escribir ahí.
        return ai::mcp::serve(cfg_path).await;
    }
    if daemon {
        return odotui::server::daemon::run(cfg_path).await;
    }
    let cfg = Config::load(&cfg_path)?;

    let (job_tx, mut jobs) = mpsc::unbounded_channel();
    // Mientras la TUI esté abierta, la IA trabaja a través de ella.
    let bridge = ai::bridge::serve(job_tx.clone()).await;
    let mut app = App::new(cfg, cfg_path, job_tx);
    match &bridge {
        Ok(_) => app.ai_listening = true,
        Err(e) => app.toast(format!("IA: {e}")),
    }

    let mut terminal = ratatui::init();
    execute!(stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
        hook(info);
    }));

    // crossterm bloquea al leer; un hilo aparte reenvía los eventos.
    let (ev_tx, mut events) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        loop {
            match event::poll(Duration::from_millis(100)) {
                Ok(true) => {
                    let Ok(ev) = event::read() else { break };
                    if ev_tx.send(ev).is_err() {
                        break;
                    }
                }
                Ok(false) => {}
                Err(_) => break,
            }
        }
    });

    app.start();
    // Spinner, toasts que caducan y sondeo del estado de la instancia.
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    // Solo mientras dura la animación de entrada: ~60 cuadros por segundo.
    let mut frame = tokio::time::interval(Duration::from_millis(16));
    frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let result: Result<()> = loop {
        let mut hits = HitMap::default();
        if let Err(e) = terminal.draw(|f| ui::draw(f, &app, &mut hits)) {
            break Err(e.into());
        }
        app.hits = hits;

        tokio::select! {
            Some(ev) = events.recv() => app.on_event(ev),
            Some(ev) = jobs.recv() => app.on_ev(ev),
            _ = tick.tick() => app.on_tick(),
            _ = frame.tick(), if app.animating() => {}
        }
        // Agrupa lo que haya llegado mientras tanto en un solo redibujo.
        while let Ok(ev) = events.try_recv() {
            app.on_event(ev);
        }
        while let Ok(ev) = jobs.try_recv() {
            app.on_ev(ev);
        }
        if app.quit {
            break Ok(());
        }
    };

    execute!(stdout(), DisableMouseCapture, DisableBracketedPaste)?;
    ratatui::restore();
    drop(bridge);
    result
}
