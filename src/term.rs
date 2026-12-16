//! Un programa interactivo (`psql`, `odoo shell`) en una ventana de la TUI: corre
//! en su propia pseudoterminal y aquí se guarda lo que habría en su pantalla.
//!
//! Tres hilos: uno lee lo que escribe el programa, otro le manda las teclas
//! (así un pegado grande no congela la TUI) y otro espera a que termine.

use std::{
    cell::Cell,
    fs::File,
    io::{self, Read, Write},
    num::NonZeroU16,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc::UnboundedSender;

use crate::{exec::Spec, jobs::Ev};

/// Líneas que se pueden recorrer hacia atrás.
const SCROLLBACK: usize = 10_000;

/// Celda (fila, columna) de la pantalla visible.
pub type Pos = (u16, u16);

/// Contesta lo que algunos programas preguntan a la terminal (IPython y
/// prompt_toolkit piden la posición del cursor y esperan la respuesta).
pub struct Replies(mpsc::Sender<Vec<u8>>);

impl vt100::Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let arg = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        let reply = match (i1, c, arg) {
            (None, 'n', 5) => "\x1b[0n".to_string(),
            (None, 'n', 6) => {
                let (row, col) = screen.cursor_position();
                format!("\x1b[{};{}R", row + 1, col + 1)
            }
            (None, 'c', 0) => "\x1b[?6c".to_string(),
            _ => return,
        };
        let _ = self.0.send(reply.into_bytes());
    }
}

type Parser = vt100::Parser<Replies>;

pub struct Term {
    /// Para descartar los avisos de una ventana ya cerrada.
    pub id: u64,
    pub label: String,
    parser: Arc<Mutex<Parser>>,
    input: mpsc::Sender<Vec<u8>>,
    master: OwnedFd,
    pid: i32,
    /// El programa terminó (su pid ya puede ser de otro).
    gone: Arc<AtomicBool>,
    /// Hay un aviso de redibujo en camino.
    dirty: Arc<AtomicBool>,
    /// (filas, columnas), según el último cuadro dibujado.
    size: Cell<Pos>,
    /// Esquina de la pantalla del programa en la de odotui, para el mouse.
    pub origin: Cell<(u16, u16)>,
    /// Lo que se está marcando con el mouse: desde dónde y hasta dónde.
    pub select: Option<(Pos, Pos)>,
    /// Cómo terminó, si falló: la ventana sigue abierta para poder leerlo.
    pub failed: Option<String>,
}

fn nz(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

fn winsize((rows, cols): Pos) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

/// Las dos puntas de una pseudoterminal nueva; ningún otro programa que lance
/// odotui las hereda.
fn open_pty(size: Pos) -> io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty rellena los dos descriptores o devuelve -1.
    let r = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &winsize(size),
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: recién abiertos y de nadie más.
    let pair = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [&pair.0, &pair.1] {
        // SAFETY: fcntl sobre un descriptor propio.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(pair)
}

impl Term {
    pub fn open(
        id: u64,
        label: String,
        spec: &Spec,
        tx: UnboundedSender<Ev>,
    ) -> Result<Self, String> {
        let size = (24, 80);
        let start = || -> io::Result<_> {
            let (master, slave) = open_pty(size)?;
            let mut cmd = spec.interactive();
            cmd.env("TERM", "xterm-256color")
                .stdin(Stdio::from(slave.try_clone()?))
                .stdout(Stdio::from(slave.try_clone()?))
                .stderr(Stdio::from(slave));
            // SAFETY: solo llamadas permitidas entre fork y exec: sesión propia
            // con la pseudoterminal como la suya (así Ctrl+C le llega a él).
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = cmd.spawn()?;
            let reader = File::from(master.try_clone()?);
            let writer = File::from(master.try_clone()?);
            Ok((master, reader, writer, child))
        };
        let (master, mut reader, mut writer, mut child) = start().map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => format!("no encontré `{}`", spec.program),
            _ => e.to_string(),
        })?;

        let (input, keys) = mpsc::channel::<Vec<u8>>();
        let parser = Arc::new(Mutex::new(Parser::new_with_callbacks(
            nz(size.0),
            nz(size.1),
            SCROLLBACK,
            Replies(input.clone()),
        )));
        let dirty = Arc::new(AtomicBool::new(false));
        let gone = Arc::new(AtomicBool::new(false));
        let pid = child.id() as i32;

        std::thread::spawn(move || {
            while let Ok(bytes) = keys.recv() {
                if writer.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        let (screen, flag, ev) = (parser.clone(), dirty.clone(), tx.clone());
        std::thread::spawn(move || {
            let mut buf = [0; 16 * 1024];
            // Al cerrarse la otra punta, Linux devuelve EIO.
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                lock(&screen).process(&buf[..n]);
                // Un aviso por cuadro: una salida enorme no llena la cola.
                if !flag.swap(true, Ordering::AcqRel) && ev.send(Ev::TermOutput).is_err() {
                    break;
                }
            }
        });
        let done = gone.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            done.store(true, Ordering::Release);
            let failed = match status {
                Ok(s) if s.success() => None,
                Ok(s) => Some(match s.code() {
                    Some(c) => format!("terminó con código {c}"),
                    None => "se cerró a la fuerza".into(),
                }),
                Err(e) => Some(e.to_string()),
            };
            let _ = tx.send(Ev::TermExit(id, failed));
        });

        Ok(Self {
            id,
            label,
            parser,
            input,
            master,
            pid,
            gone,
            dirty,
            size: Cell::new(size),
            origin: Cell::new((0, 0)),
            select: None,
            failed: None,
        })
    }

    /// La pantalla, para dibujarla.
    pub fn screen(&self) -> MutexGuard<'_, Parser> {
        self.dirty.store(false, Ordering::Release);
        lock(&self.parser)
    }

    /// Ajusta el programa al hueco que tiene en este cuadro.
    pub fn fit(&self, rows: u16, cols: u16) {
        let size = (rows.max(1), cols.max(1));
        if self.size.replace(size) == size {
            return;
        }
        lock(&self.parser).set_size(nz(size.0), nz(size.1));
        // SAFETY: TIOCSWINSZ lee la estructura; avisa al programa con SIGWINCH.
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &winsize(size)) };
    }

    fn send(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.input.send(bytes.into());
    }

    pub fn key(&mut self, k: KeyEvent) {
        self.select = None;
        let mut p = lock(&self.parser);
        let bytes = encode(k, p.screen().application_cursor());
        if bytes.is_empty() {
            return;
        }
        // Al escribir se vuelve al final, como en cualquier terminal.
        p.screen_mut().set_scrollback(0);
        drop(p);
        self.send(bytes);
    }

    pub fn paste(&mut self, text: &str) {
        let mut p = lock(&self.parser);
        p.screen_mut().set_scrollback(0);
        let bracketed = p.screen().bracketed_paste();
        drop(p);
        // Sin el escape, lo pegado no puede cerrar el pegado ni mover el cursor.
        let text = text
            .replace("\r\n", "\r")
            .replace('\n', "\r")
            .replace('\x1b', "");
        self.send(if bracketed {
            format!("\x1b[200~{text}\x1b[201~")
        } else {
            text
        });
    }

    /// Rueda: el historial, o flechas si el programa ocupa la pantalla (`less`).
    pub fn scroll(&mut self, delta: i32) {
        self.select = None;
        let mut p = lock(&self.parser);
        if p.screen().alternate_screen() {
            let code = if delta < 0 {
                KeyCode::Up
            } else {
                KeyCode::Down
            };
            let key = encode(
                KeyEvent::new(code, KeyModifiers::NONE),
                p.screen().application_cursor(),
            );
            drop(p);
            return self.send(key.repeat(delta.unsigned_abs() as usize));
        }
        let at = p.screen().scrollback() as i32 - delta;
        p.screen_mut().set_scrollback(at.max(0) as usize);
    }

    /// La celda bajo el puntero; fuera de la ventana, la más cercana.
    fn cell_at(&self, x: u16, y: u16) -> Pos {
        let ((ox, oy), (rows, cols)) = (self.origin.get(), self.size.get());
        (
            y.saturating_sub(oy).min(rows - 1),
            x.saturating_sub(ox).min(cols - 1),
        )
    }

    pub fn contains(&self, x: u16, y: u16) -> bool {
        let ((ox, oy), (rows, cols)) = (self.origin.get(), self.size.get());
        x >= ox && x < ox + cols && y >= oy && y < oy + rows
    }

    pub fn drag(&mut self, from: (u16, u16), to: (u16, u16)) {
        self.select = Some((self.cell_at(from.0, from.1), self.cell_at(to.0, to.1)));
    }

    /// Lo marcado, de principio a fin del texto.
    pub fn selection(&self) -> Option<(Pos, Pos)> {
        self.select
            .map(|(a, b)| if a <= b { (a, b) } else { (b, a) })
    }

    pub fn selected_text(&self) -> Option<String> {
        let ((r0, c0), (r1, c1)) = self.selection()?;
        let text = lock(&self.parser)
            .screen()
            .contents_between(r0, c0, r1, c1 + 1);
        (!text.trim().is_empty()).then_some(text)
    }

    /// Cierra el programa: se lo pide como a mano (Ctrl+C y Ctrl+D, que también
    /// llega al que corre dentro de un contenedor) y, si no hace caso, a la
    /// fuerza.
    pub fn close(self) {
        if self.gone.load(Ordering::Acquire) {
            return;
        }
        self.send(*b"\x03");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            self.send(*b"\x04");
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(100));
                if self.gone.load(Ordering::Acquire) {
                    return;
                }
            }
            self.signal(libc::SIGHUP);
            std::thread::sleep(Duration::from_secs(1));
            self.signal(libc::SIGKILL);
        });
    }

    fn signal(&self, sig: i32) {
        if !self.gone.load(Ordering::Acquire) {
            // SAFETY: es el líder de su propia sesión, así que su grupo es solo
            // suyo, y aún no se ha recogido.
            unsafe { libc::kill(-self.pid, sig) };
        }
    }
}

/// Si la TUI se cierra con la ventana abierta, el programa no se queda suelto.
impl Drop for Term {
    fn drop(&mut self) {
        self.signal(libc::SIGHUP);
    }
}

fn lock(p: &Mutex<Parser>) -> MutexGuard<'_, Parser> {
    p.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Lo que manda una terminal xterm al pulsar esa tecla.
fn encode(k: KeyEvent, app_cursor: bool) -> Vec<u8> {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    let shift = k.modifiers.contains(KeyModifiers::SHIFT);
    // Modificadores de las teclas especiales: 1 + mayús + 2·alt + 4·ctrl.
    let m = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let letter = |c: char| match (m, app_cursor) {
        (1, true) => format!("\x1bO{c}"),
        (1, false) => format!("\x1b[{c}"),
        _ => format!("\x1b[1;{m}{c}"),
    };
    let tilde = |n: u8| match m {
        1 => format!("\x1b[{n}~"),
        _ => format!("\x1b[{n};{m}~"),
    };
    let plain = |s: String| {
        if alt {
            format!("\x1b{s}").into_bytes()
        } else {
            s.into_bytes()
        }
    };
    match k.code {
        KeyCode::Char(c) if ctrl => {
            let c = match c.to_ascii_lowercase() {
                c @ 'a'..='z' => c as u8 - b'a' + 1,
                ' ' | '@' | '2' => 0,
                '[' | '3' => 27,
                '\\' | '4' => 28,
                ']' | '5' => 29,
                '^' | '6' => 30,
                '_' | '/' | '7' | '-' => 31,
                _ => return vec![],
            };
            plain((c as char).to_string())
        }
        KeyCode::Char(c) => plain(c.to_string()),
        KeyCode::Enter => plain("\r".into()),
        KeyCode::Tab => b"\t".to_vec(),
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        // Ctrl+Retroceso borra la palabra, como en la mayoría de terminales.
        KeyCode::Backspace if ctrl => b"\x17".to_vec(),
        KeyCode::Backspace => plain("\x7f".into()),
        KeyCode::Esc => b"\x1b".to_vec(),
        KeyCode::Up => letter('A').into(),
        KeyCode::Down => letter('B').into(),
        KeyCode::Right => letter('C').into(),
        KeyCode::Left => letter('D').into(),
        KeyCode::Home => letter('H').into(),
        KeyCode::End => letter('F').into(),
        KeyCode::Insert => tilde(2).into(),
        KeyCode::Delete => tilde(3).into(),
        KeyCode::PageUp => tilde(5).into(),
        KeyCode::PageDown => tilde(6).into(),
        KeyCode::F(n @ 1..=4) if m == 1 => format!("\x1bO{}", (b'P' + n - 1) as char).into(),
        KeyCode::F(n @ 1..=4) => format!("\x1b[1;{m}{}", (b'P' + n - 1) as char).into(),
        KeyCode::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][n as usize - 5]).into(),
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    fn key(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, m)
    }

    fn sh(script: &str) -> (Term, UnboundedReceiver<Ev>) {
        let (tx, rx) = unbounded_channel();
        let spec = Spec::new("sh").args(["-c", script]);
        (Term::open(7, "sh".into(), &spec, tx).unwrap(), rx)
    }

    fn until(t: &Term, text: &str) {
        for _ in 0..200 {
            if t.screen().screen().contents().contains(text) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("no apareció «{text}»:\n{}", t.screen().screen().contents());
    }

    fn exit(rx: &mut UnboundedReceiver<Ev>) -> Option<String> {
        for _ in 0..200 {
            while let Ok(ev) = rx.try_recv() {
                if let Ev::TermExit(id, r) = ev {
                    assert_eq!(id, 7);
                    return r;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("no terminó");
    }

    #[test]
    fn keys_like_xterm() {
        let none = KeyModifiers::NONE;
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(encode(key(KeyCode::Char('ñ'), none), false), "ñ".as_bytes());
        assert_eq!(encode(key(KeyCode::Char('c'), ctrl), false), b"\x03");
        assert_eq!(encode(key(KeyCode::Char('d'), ctrl), false), b"\x04");
        assert_eq!(encode(key(KeyCode::Up, none), false), b"\x1b[A");
        assert_eq!(encode(key(KeyCode::Up, none), true), b"\x1bOA");
        assert_eq!(encode(key(KeyCode::Left, ctrl), true), b"\x1b[1;5D");
        assert_eq!(
            encode(key(KeyCode::Char('b'), KeyModifiers::ALT), false),
            b"\x1bb"
        );
        assert_eq!(encode(key(KeyCode::Delete, none), false), b"\x1b[3~");
        assert_eq!(encode(key(KeyCode::F(5), none), false), b"\x1b[15~");
    }

    #[test]
    fn talks_to_a_program_and_resizes() {
        let (mut t, mut rx) = sh("test -t 0 && echo tty; read a; echo \"<$a>\"; stty size");
        until(&t, "tty");
        t.fit(30, 101);
        t.paste("hola");
        t.key(key(KeyCode::Enter, KeyModifiers::NONE));
        until(&t, "<hola>");
        until(&t, "30 101");
        assert_eq!(exit(&mut rx), None);
        // Marcar al revés da lo mismo que al derecho.
        t.origin.set((2, 1));
        t.drag((4, 1), (2, 1));
        assert_eq!(t.selected_text().as_deref(), Some("tty"));
    }

    #[test]
    fn ctrl_c_goes_to_the_program() {
        let (mut t, mut rx) =
            sh("trap 'echo int; exit 3' INT; echo listo; while :; do sleep 0.1; done");
        until(&t, "listo");
        t.key(key(KeyCode::Char('c'), KeyModifiers::CONTROL));
        until(&t, "int");
        assert_eq!(exit(&mut rx).as_deref(), Some("terminó con código 3"));
    }

    #[test]
    fn answers_cursor_position() {
        let (t, mut rx) =
            sh("stty raw -echo; printf 'ab\\033[6n'; dd bs=1 count=6 2>/dev/null | tail -c 5");
        until(&t, "1;3R");
        exit(&mut rx);
    }

    #[test]
    fn close_stops_stubborn_programs() {
        let (t, mut rx) = sh("trap '' INT; echo listo; while :; do sleep 0.1; done");
        until(&t, "listo");
        t.close();
        assert!(exit(&mut rx).is_some());
    }
}
