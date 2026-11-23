//! The client side: the pane that shows a buffer in a terminal, the
//! requests the CLI makes, and the multiplexer that splits panes.

use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{execute, terminal};
use serde_json::Value;

use crate::protocol::{ClientMsg, ServerMsg};
use crate::rex::{self, Picked, Showing};

/// What a pane runs inside, which decides how it can split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Rex,
    Tmux,
    None,
}

/// Runs a multiplexer's CLI and turns a failure into its first line of
/// error output.
pub(crate) fn run_tool(program: &str, args: &[String]) -> Result<(), String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => Err(format!("{program}: {line}")),
        None => Err(format!("{program} failed: {}", output.status)),
    }
}

impl Host {
    /// Finds the multiplexer this process's terminal belongs to.
    /// `THE_EDITOR_HOST` overrides the guess.
    pub fn detect() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        match var("THE_EDITOR_HOST").as_deref() {
            Some("rex") => return Host::Rex,
            Some("tmux") => return Host::Tmux,
            Some(_) => return Host::None,
            None => {}
        }
        let (rex, tmux) = (var("REX_BLOCK").is_some(), var("TMUX_PANE").is_some());
        // With one inside the other, both leave their variables behind;
        // TERM_PROGRAM names the innermost.
        match var("TERM_PROGRAM").as_deref() {
            Some("rex") if rex => Host::Rex,
            Some("tmux") if tmux => Host::Tmux,
            _ if rex => Host::Rex,
            _ if tmux => Host::Tmux,
            _ => Host::None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Host::Rex => "rex",
            Host::Tmux => "tmux",
            Host::None => "none",
        }
    }

    /// Opens a pane beside this one that runs `argv`. `direction` is
    /// right, below, left, or above.
    pub fn split(self, direction: &str, argv: &[String]) -> Result<(), String> {
        let cwd = std::env::current_dir().map(|cwd| cwd.display().to_string()).ok();
        let mut args: Vec<String> = Vec::new();
        match self {
            Host::Rex => {
                // --shell=none starts argv as given, with no shell to quote for.
                args.extend(["split".to_string(), format!("--split={direction}"), "--shell=none".to_string()]);
                if let Ok(block) = std::env::var("REX_BLOCK") {
                    args.extend(["-b".to_string(), block]);
                }
                if let Some(cwd) = cwd {
                    args.extend(["-c".to_string(), cwd]);
                }
                args.push("--".to_string());
                args.extend(argv.iter().cloned());
                run_tool(&rex::program(), &args)
            }
            Host::Tmux => {
                let flags: &[&str] = match direction {
                    "right" => &["-h"],
                    "left" => &["-h", "-b"],
                    "above" => &["-v", "-b"],
                    _ => &["-v"],
                };
                args.push("split-window".to_string());
                args.extend(flags.iter().map(|flag| flag.to_string()));
                if let Ok(pane) = std::env::var("TMUX_PANE") {
                    args.extend(["-t".to_string(), pane]);
                }
                if let Some(cwd) = cwd {
                    args.extend(["-c".to_string(), cwd]);
                }
                // tmux starts several arguments directly, without a shell.
                args.extend(argv.iter().cloned());
                run_tool("tmux", &args)
            }
            Host::None => Err("this terminal is not inside Rex or tmux, so it has nothing to split".to_string()),
        }
    }

    /// Moves focus to the pane left, right, up, or down of this one.
    pub fn focus(self, direction: &str) -> Result<(), String> {
        match self {
            Host::Rex => run_tool(&rex::program(), &["focus".to_string(), direction.to_string()]),
            Host::Tmux => {
                let flag = match direction {
                    "left" => "-L",
                    "right" => "-R",
                    "up" => "-U",
                    _ => "-D",
                };
                let mut args = vec!["select-pane".to_string(), flag.to_string()];
                if let Ok(pane) = std::env::var("TMUX_PANE") {
                    args.extend(["-t".to_string(), pane]);
                }
                run_tool("tmux", &args)
            }
            Host::None => Err("this terminal is not inside Rex or tmux, so it has no neighbors".to_string()),
        }
    }
}

/// Starts a server for `socket` that outlives this process's terminal.
fn start_server(socket: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
    let mut server = Command::new(exe);
    server.arg("--socket").arg(socket).arg("server").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches no memory, so it is
    // sound to call between fork and exec.
    unsafe {
        server.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    server.spawn().map(drop).map_err(|error| format!("cannot start the server: {error}"))
}

/// Connects to the server on `socket`. With `start`, starts one if none is
/// running.
pub fn connect(socket: &Path, start: bool) -> Result<UnixStream, String> {
    if let Ok(stream) = UnixStream::connect(socket) {
        return Ok(stream);
    }
    if !start {
        return Err(format!("no editor is running on {}", socket.display()));
    }
    start_server(socket)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match UnixStream::connect(socket) {
            Ok(stream) => return Ok(stream),
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Err(error) => {
                return Err(format!("the server did not start ({error}); run `the-editor server` to see why"));
            }
        }
    }
}

/// Sends one request to a running server and waits for its answer.
pub fn request(socket: &Path, method: &str, params: Value) -> Result<Value, String> {
    if std::env::var_os("THE_EDITOR_BLOCKING").is_some() {
        return Err(
            "the editor is waiting for this command to finish and cannot answer it; run it with :spawn".to_string()
        );
    }
    let mut stream = connect(socket, false)?;
    let message = ClientMsg::Request { id: 1, method: method.to_string(), params };
    let mut line = serde_json::to_string(&message).map_err(|error| error.to_string())?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(|error| format!("cannot reach the editor: {error}"))?;
    for line in BufReader::new(stream).lines() {
        let line = line.map_err(|error| format!("cannot reach the editor: {error}"))?;
        if let Ok(ServerMsg::Response { id: 1, result, error }) = serde_json::from_str(&line) {
            return match error {
                Some(error) => Err(error),
                None => Ok(result),
            };
        }
    }
    Err("the editor closed the connection without answering".to_string())
}

/// What a new pane shows.
#[derive(Default)]
pub struct Attach {
    /// Absolute paths to open.
    pub open: Vec<String>,
    pub buffer: Option<u64>,
    pub line: Option<usize>,
    pub col: Option<usize>,
    /// Command lines to run in the pane once it is attached.
    pub exec: Vec<String>,
}

/// The name of a key as the keymap spells it, such as `ctrl+w`, `alt+;`,
/// `space`, or `shift+tab`. Shift is part of a char: `W`, not `shift+w`.
fn key_name(key: KeyEvent) -> Option<String> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let mut shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let name = match key.code {
        KeyCode::Char(' ') | KeyCode::Null => "space".to_string(),
        KeyCode::Char(ch) => {
            shift = false;
            // A terminal cannot tell ctrl+w from ctrl+W.
            if ctrl { ch.to_lowercase().collect() } else { ch.to_string() }
        }
        KeyCode::Enter => "enter".to_string(),
        KeyCode::Esc => "esc".to_string(),
        KeyCode::Tab => "tab".to_string(),
        KeyCode::BackTab => {
            shift = true;
            "tab".to_string()
        }
        KeyCode::Backspace => "backspace".to_string(),
        KeyCode::Delete => "delete".to_string(),
        KeyCode::Insert => "insert".to_string(),
        KeyCode::Left => "left".to_string(),
        KeyCode::Right => "right".to_string(),
        KeyCode::Up => "up".to_string(),
        KeyCode::Down => "down".to_string(),
        KeyCode::Home => "home".to_string(),
        KeyCode::End => "end".to_string(),
        KeyCode::PageUp => "pageup".to_string(),
        KeyCode::PageDown => "pagedown".to_string(),
        KeyCode::F(number) => format!("f{number}"),
        _ => return None,
    };
    let mut out = String::new();
    if ctrl || key.code == KeyCode::Null {
        out.push_str("ctrl+");
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        out.push_str("alt+");
    }
    if shift {
        out.push_str("shift+");
    }
    out.push_str(&name);
    Some(out)
}

/// Gives the terminal back as it was before the pane took it over.
fn restore_terminal() {
    let mut out = std::io::stdout();
    // The first sequence returns the cursor to the terminal's own shape.
    let _ = out.write_all(b"\x1b[0 q\x1b[?25h");
    let _ = execute!(out, event::DisableFocusChange, event::DisableBracketedPaste, terminal::LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
}

/// Restores the terminal when the pane ends for any reason, a panic too.
struct Screen;

impl Drop for Screen {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Runs a pane in this terminal until the server tells it to exit.
pub fn attach(socket: &Path, options: Attach) -> Result<(), String> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(
            "a pane needs a terminal; see `the-editor --help` for the commands that script the editor".to_string()
        );
    }
    let stream = connect(socket, true)?;
    let host = Host::detect();
    let terminal_error = |error: std::io::Error| format!("cannot set up the terminal: {error}");
    let output = Arc::new(Mutex::new(stream.try_clone().map_err(terminal_error)?));
    let send = move |message: &ClientMsg| -> bool {
        let Ok(mut line) = serde_json::to_string(message) else { return false };
        line.push('\n');
        output.lock().is_ok_and(|mut output| output.write_all(line.as_bytes()).is_ok())
    };

    let (cols, rows) = terminal::size().map_err(terminal_error)?;
    terminal::enable_raw_mode().map_err(terminal_error)?;
    let _screen = Screen;
    execute!(std::io::stdout(), terminal::EnterAlternateScreen, event::EnableBracketedPaste, event::EnableFocusChange)
        .map_err(terminal_error)?;

    let Attach { open, buffer, line, col, exec } = options;
    send(&ClientMsg::Attach { cols, rows, host: host.name().to_string(), open, buffer, line, col, exec });

    // Frames are written from their own thread, so drawing never waits for
    // the next key. That thread also ends the process, because the main
    // thread is blocked reading the terminal.
    let report = send.clone();
    let showing = Showing::default();
    let picker = showing.clone();
    thread::spawn(move || {
        let picked = |id: u64, picked: Picked| match picked {
            Picked::Item(index) => ClientMsg::Picked { id, index: Some(index), error: None },
            Picked::Closed => ClientMsg::Picked { id, index: None, error: None },
            Picked::Unavailable(reason) => ClientMsg::Picked { id, index: None, error: Some(reason) },
        };
        let mut out = std::io::stdout();
        let mut farewell = Some("the editor's server went away".to_string());
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str::<ServerMsg>(&line) {
                Ok(ServerMsg::Frame { data }) => {
                    let _ = out.write_all(data.as_bytes());
                    let _ = out.flush();
                }
                Ok(ServerMsg::Spawn { direction, argv }) => {
                    if let Err(error) = host.split(&direction, &argv) {
                        report(&ClientMsg::Report { text: error });
                    }
                }
                Ok(ServerMsg::HostFocus { direction }) => {
                    if let Err(error) = host.focus(&direction) {
                        report(&ClientMsg::Report { text: error });
                    }
                }
                Ok(ServerMsg::HostPick { id, title, icon, items }) => {
                    let started = match host {
                        Host::Rex => picker.start(id, &title, icon.as_deref(), &items),
                        _ => Err("this pane is not inside Rex, so it has no picker but the editor's".to_string()),
                    };
                    match started {
                        Err(reason) => {
                            report(&picked(id, Picked::Unavailable(reason)));
                        }
                        // The answer can take as long as the person does.
                        Ok(pending) => {
                            let (picker, report) = (picker.clone(), report.clone());
                            thread::spawn(move || {
                                if let Some(answer) = picker.wait(pending) {
                                    report(&picked(id, answer));
                                }
                            });
                        }
                    }
                }
                Ok(ServerMsg::HostPickEnd { id }) => picker.end(Some(id)),
                Ok(ServerMsg::Exit { message }) => {
                    farewell = message;
                    break;
                }
                Ok(ServerMsg::Response { .. }) | Err(_) => {}
            }
        }
        picker.end(None);
        restore_terminal();
        if let Some(farewell) = &farewell {
            eprintln!("the-editor: {farewell}");
        }
        std::process::exit(if farewell.is_some() { 1 } else { 0 });
    });

    loop {
        let message = match event::read().map_err(|error| format!("cannot read the terminal: {error}"))? {
            Event::Key(key) => match key_name(key) {
                Some(key) => ClientMsg::Key { key },
                None => continue,
            },
            Event::Paste(text) => ClientMsg::Paste { text },
            Event::Resize(cols, rows) => ClientMsg::Resize { cols, rows },
            Event::FocusGained => ClientMsg::Focus { gained: true },
            Event::FocusLost => ClientMsg::Focus { gained: false },
            _ => continue,
        };
        if !send(&message) {
            showing.end(None);
            return Err("the editor's server went away".to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(code: KeyCode, modifiers: KeyModifiers) -> Option<String> {
        key_name(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn keys_are_named_as_the_keymap_spells_them() {
        let none = KeyModifiers::NONE;
        assert_eq!(name(KeyCode::Char('w'), none).as_deref(), Some("w"));
        assert_eq!(name(KeyCode::Char('W'), KeyModifiers::SHIFT).as_deref(), Some("W"));
        assert_eq!(name(KeyCode::Char('W'), KeyModifiers::CONTROL | KeyModifiers::SHIFT).as_deref(), Some("ctrl+w"));
        assert_eq!(name(KeyCode::Char('C'), KeyModifiers::ALT | KeyModifiers::SHIFT).as_deref(), Some("alt+C"));
        assert_eq!(name(KeyCode::Char(';'), KeyModifiers::ALT).as_deref(), Some("alt+;"));
        assert_eq!(name(KeyCode::Char(' '), none).as_deref(), Some("space"));
        assert_eq!(name(KeyCode::BackTab, KeyModifiers::SHIFT).as_deref(), Some("shift+tab"));
        assert_eq!(
            name(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT).as_deref(),
            Some("ctrl+shift+left")
        );
        assert_eq!(name(KeyCode::CapsLock, none), None);
    }
}
