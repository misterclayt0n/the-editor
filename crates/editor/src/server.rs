//! The server: one loop that owns the editor and takes events from every
//! connection, so a key is handled and drawn without waiting on anything.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};

use crate::commands::{COMMANDS, CmdResult};
use crate::document::DocId;
use crate::editor::{ClientId, Editor, Outgoing};
use crate::protocol::{ClientMsg, ServerMsg};
use crate::render::{self, Frame};
use crate::ui::{Picker, PickerAction, PickerItem};

enum Event {
    Connected {
        conn: u64,
        lines: Sender<String>,
        writer: JoinHandle<()>,
    },
    Message {
        conn: u64,
        message: ClientMsg,
    },
    Closed {
        conn: u64,
    },
    /// A `spawn` command failed.
    Failed {
        client: ClientId,
        reason: String,
    },
}

struct Server {
    ed: Editor,
    /// Where to write lines for each connection.
    conns: HashMap<u64, Sender<String>>,
    writers: Vec<JoinHandle<()>>,
    /// What each pane's terminal shows now.
    frames: HashMap<ClientId, Frame>,
    events: Sender<Event>,
    /// Whether a pane has ever attached.
    used: bool,
}

/// Creates the socket's directory, private to this user. A directory that
/// another user owns or can enter is refused, because any process that can
/// reach the socket can edit files as this user.
fn prepare_dir(socket: &Path) -> Result<(), String> {
    let Some(dir) = socket.parent().filter(|dir| !dir.as_os_str().is_empty()) else { return Ok(()) };
    let fail = |error: std::io::Error| format!("{}: {error}", dir.display());
    if !dir.exists() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(fail)?;
        return Ok(());
    }
    if dir.file_name().is_some_and(|name| name.to_string_lossy().starts_with("the-editor")) {
        let meta = std::fs::symlink_metadata(dir).map_err(fail)?;
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(format!("{} must be a directory only you can open", dir.display()));
        }
    }
    Ok(())
}

/// Runs the server until its last pane closes or `quit_all` runs.
pub fn run(socket: &Path, cwd: PathBuf) -> Result<(), String> {
    prepare_dir(socket)?;
    if socket.exists() {
        if UnixStream::connect(socket).is_ok() {
            return Err(format!("a server is already running on {}", socket.display()));
        }
        // A server that was killed leaves its socket behind.
        std::fs::remove_file(socket).map_err(|error| format!("{}: {error}", socket.display()))?;
    }
    let listener = UnixListener::bind(socket).map_err(|error| format!("{}: {error}", socket.display()))?;

    let (events, inbox) = channel();
    let accepted = events.clone();
    thread::spawn(move || accept(listener, accepted));

    let mut ed = Editor::new(cwd, socket.to_path_buf());
    ed.load_config();
    let mut server =
        Server { ed, conns: HashMap::new(), writers: Vec::new(), frames: HashMap::new(), events, used: false };
    server.serve(inbox);

    // Dropping the senders ends the writer threads once they have written
    // what is queued, such as the message that tells a pane to exit.
    server.conns.clear();
    for writer in server.writers {
        let _ = writer.join();
    }
    let _ = std::fs::remove_file(socket);
    Ok(())
}

/// Gives each connection a number, a thread that reads its messages, and a
/// thread that writes to it, so a slow terminal cannot stall the editor.
fn accept(listener: UnixListener, events: Sender<Event>) {
    for (conn, stream) in (1u64..).zip(listener.incoming().flatten()) {
        let Ok(mut output) = stream.try_clone() else { continue };
        let _ = output.set_write_timeout(Some(Duration::from_secs(5)));
        let (lines, queued) = channel::<String>();
        let writer = thread::spawn(move || {
            for mut line in queued {
                line.push('\n');
                if output.write_all(line.as_bytes()).is_err() {
                    break;
                }
            }
            let _ = output.shutdown(std::net::Shutdown::Both);
        });
        if events.send(Event::Connected { conn, lines, writer }).is_err() {
            return;
        }
        let events = events.clone();
        thread::spawn(move || {
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                // A line that is not a message is skipped: a newer client
                // may send kinds this server does not know.
                let Ok(message) = serde_json::from_str::<ClientMsg>(&line) else { continue };
                if events.send(Event::Message { conn, message }).is_err() {
                    return;
                }
            }
            let _ = events.send(Event::Closed { conn });
        });
    }
}

impl Server {
    fn serve(&mut self, inbox: Receiver<Event>) {
        while let Ok(event) = inbox.recv() {
            self.handle(event);
            // Keys that arrived together, such as a paste a terminal sent as
            // keys, are drawn once.
            while let Ok(event) = inbox.try_recv() {
                self.handle(event);
            }
            self.deliver();
            let idle = self.used && self.ed.clients.is_empty();
            if self.ed.quit || (idle && !self.ed.docs.values().any(|doc| doc.is_modified())) {
                for pane in self.ed.clients.keys() {
                    self.send(*pane, &ServerMsg::Exit { message: None });
                }
                return;
            }
            self.paint();
        }
    }

    fn send(&self, conn: u64, message: &ServerMsg) {
        if let (Some(lines), Ok(line)) = (self.conns.get(&conn), serde_json::to_string(message)) {
            let _ = lines.send(line);
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Connected { conn, lines, writer } => {
                self.conns.insert(conn, lines);
                self.writers.retain(|writer| !writer.is_finished());
                self.writers.push(writer);
            }
            Event::Closed { conn } => {
                self.conns.remove(&conn);
                self.frames.remove(&conn);
                self.ed.detach(conn);
                self.ed.drop_replies_to(conn);
            }
            Event::Failed { client, reason } => self.ed.error(client, reason),
            Event::Message { conn, message } => self.message(conn, message),
        }
    }

    fn message(&mut self, conn: u64, message: ClientMsg) {
        let is_pane = self.ed.clients.contains_key(&conn);
        match message {
            ClientMsg::Attach { cols, rows, host, open, buffer, line, col, exec } => {
                if is_pane {
                    return;
                }
                let mut errors = Vec::new();
                let mut first = buffer;
                for path in &open {
                    match self.ed.open_path(Path::new(path)) {
                        Ok(doc) => first = first.or(Some(doc)),
                        Err(error) => errors.push(error),
                    }
                }
                // A pane that asks for nothing gets unsaved work, if a
                // closed terminal left any behind.
                let first = first.or_else(|| self.ed.docs.values().find(|doc| doc.is_modified()).map(|doc| doc.id));
                self.ed.attach(conn, cols, rows, host, first);
                self.used = true;
                if let Some(line) = line {
                    self.ed.goto(conn, line, col);
                }
                for line in &exec {
                    if let Err(error) = self.ed.run_line(conn, line) {
                        errors.push(error);
                    }
                }
                if !errors.is_empty() {
                    self.ed.error(conn, errors.join("; "));
                }
            }
            ClientMsg::Key { key } if is_pane => self.ed.handle_key(conn, &key),
            ClientMsg::Paste { text } if is_pane => self.ed.handle_paste(conn, &text),
            ClientMsg::Resize { cols, rows } if is_pane => {
                if let Some(pane) = self.ed.clients.get_mut(&conn) {
                    (pane.cols, pane.rows) = (cols, rows);
                }
                // The terminal's content is gone, so draw every row again.
                self.frames.remove(&conn);
            }
            ClientMsg::Focus { gained } if is_pane => {
                if let Some(pane) = self.ed.clients.get_mut(&conn) {
                    pane.focused = gained;
                }
                if gained {
                    self.ed.touch(conn);
                }
            }
            ClientMsg::Report { text } if is_pane => self.ed.error(conn, text),
            ClientMsg::Picked { id, index, error } if is_pane => {
                self.ed.host_picked(conn, id, error.map_or(Ok(index), Err));
            }
            ClientMsg::Request { id, method, params } => {
                // A `pick` answers later, when the person has chosen.
                if let Some(result) = self.request(conn, id, &method, &params) {
                    self.ed.outbox.push(Outgoing::Respond { conn, id, result });
                }
            }
            _ => {}
        }
    }

    /// Answers a CLI request. Requests act on the pane named by `client`,
    /// or else on the pane used last.
    fn request(&mut self, conn: u64, id: u64, method: &str, params: &Value) -> Option<CmdResult> {
        let named = params.get("client").and_then(Value::as_u64);
        let target = self.ed.target(named);
        if let (Some(named), None) = (named, target) {
            return Some(Err(format!("no pane {named}")));
        }
        let pane = || target.ok_or_else(|| "no pane is attached".to_string());
        let text = |key: &str| params.get(key).and_then(Value::as_str).ok_or_else(|| format!("{method} needs {key}"));
        // What the pane said about an earlier key is not about this request.
        if let (Some(pane), "run" | "exec") = (target.and_then(|pane| self.ed.clients.get_mut(&pane)), method) {
            pane.message = None;
        }
        Some(match method {
            "run" => text("command").and_then(|name| {
                let args = params.get("args").cloned().unwrap_or_else(|| json!({}));
                self.ed.run(target.unwrap_or(0), name, &args)
            }),
            "exec" => text("line").and_then(|line| self.ed.run_line(target.unwrap_or(0), line)),
            "keys" => pane().and_then(|pane| {
                let keys = text("keys")?;
                for key in keys.split_whitespace() {
                    self.ed.handle_key(pane, key);
                }
                // A key's failure is the pane's message; pass it on.
                match self.ed.clients.get(&pane).and_then(|pane| pane.message.as_ref()) {
                    Some(message) if message.error => Err(message.text.clone()),
                    _ => Ok(Value::Null),
                }
            }),
            "get" => self.get(target, params),
            "pick" => match pane().and_then(|pane| Ok((pane, pick_items(params)?))) {
                Ok((pane, items)) => {
                    let title = params.get("title").and_then(Value::as_str).unwrap_or("pick");
                    self.ed.open_picker(pane, Picker::new(title, items, PickerAction::Reply { conn, id }));
                    return None;
                }
                Err(error) => Err(error),
            },
            _ => Err(format!("unknown method: {method}")),
        })
    }

    fn get(&self, target: Option<ClientId>, params: &Value) -> CmdResult {
        let pane = || target.ok_or_else(|| "no pane is attached".to_string());
        match params.get("what").and_then(Value::as_str).unwrap_or("state") {
            "buffers" => Ok(self.ed.describe_buffers()),
            "clients" => Ok(self.ed.describe_clients()),
            "selection" => Ok(self.ed.describe_selection(pane()?)),
            "text" => {
                let doc: DocId = match params.get("buffer").and_then(Value::as_u64) {
                    Some(doc) => doc,
                    None => self.ed.clients[&pane()?].doc,
                };
                let doc = self.ed.docs.get(&doc).ok_or_else(|| format!("no buffer {doc}"))?;
                Ok(json!(doc.text.to_string()))
            }
            "commands" => Ok(COMMANDS
                .iter()
                .map(|spec| json!({ "name": spec.name, "aliases": spec.aliases, "doc": spec.doc, "params": spec.params }))
                .collect()),
            "bindings" => Ok(self
                .ed
                .keymap
                .bindings()
                .into_iter()
                .map(|(mode, keys, binding)| {
                    json!({ "mode": mode.name(), "keys": keys, "command": binding.command, "args": binding.args })
                })
                .collect()),
            "state" => Ok(json!({
                "cwd": self.ed.cwd.display().to_string(),
                "socket": self.ed.socket.display().to_string(),
                "search": self.ed.search,
                "buffers": self.ed.describe_buffers(),
                "clients": self.ed.describe_clients(),
            })),
            other => Err(format!("unknown state: {other} (use buffers, clients, selection, text, commands, bindings, or state)")),
        }
    }

    /// Sends what commands queued: messages to panes, answers to requests,
    /// and background commands to start.
    fn deliver(&mut self) {
        // Detaching a pane can queue an answer, so loop until nothing is left.
        while !self.ed.outbox.is_empty() {
            for outgoing in std::mem::take(&mut self.ed.outbox) {
                match outgoing {
                    Outgoing::Send(client, message) => {
                        self.send(client, &message);
                        if matches!(message, ServerMsg::Exit { .. }) {
                            self.frames.remove(&client);
                            self.ed.detach(client);
                        }
                    }
                    Outgoing::Respond { conn, id, result } => {
                        let message = match result {
                            Ok(result) => ServerMsg::Response { id, result, error: None },
                            Err(error) => ServerMsg::Response { id, result: Value::Null, error: Some(error) },
                        };
                        self.send(conn, &message);
                    }
                    Outgoing::Background { client, command } => self.background(client, command),
                }
            }
        }
    }

    /// Starts `sh -c command` without waiting for it. Unlike a command the
    /// editor waits for, this one can call the `the-editor` CLI.
    fn background(&mut self, client: ClientId, command: String) {
        let mut process = Command::new("sh");
        process
            .arg("-c")
            .arg(&command)
            .current_dir(&self.ed.cwd)
            .env("THE_EDITOR_SOCKET", &self.ed.socket)
            .env("THE_EDITOR_CLIENT", client.to_string())
            .env_remove("THE_EDITOR_BLOCKING")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(path) = self.ed.clients.get(&client).and_then(|pane| self.ed.docs[&pane.doc].path.clone()) {
            process.env("THE_EDITOR_FILE", path);
        }
        let child = match process.spawn() {
            Ok(child) => child,
            Err(error) => return self.ed.error(client, format!("sh: {error}")),
        };
        let events = self.events.clone();
        thread::spawn(move || {
            let reason = match child.wait_with_output() {
                Ok(output) if output.status.success() => return,
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    match stderr.lines().next().map(str::trim).filter(|line| !line.is_empty()) {
                        Some(line) => line.to_string(),
                        None => format!("`{command}` failed: {}", output.status),
                    }
                }
                Err(error) => format!("sh: {error}"),
            };
            let _ = events.send(Event::Failed { client, reason });
        });
    }

    /// Sends each pane the rows of its terminal that changed.
    fn paint(&mut self) {
        let panes: Vec<ClientId> = self.ed.clients.keys().copied().collect();
        for pane in panes {
            self.ed.sync_view(pane);
            let Some(frame) = render::draw(&self.ed, pane) else { continue };
            if let Some(data) = frame.delta(self.frames.get(&pane)) {
                self.send(pane, &ServerMsg::Frame { data });
            }
            self.frames.insert(pane, frame);
        }
    }
}

/// The items of a `pick` request: strings, or objects with a `label` and
/// optionally a `detail` and the `value` to answer with.
fn pick_items(params: &Value) -> Result<Vec<PickerItem>, String> {
    let items = params.get("items").and_then(Value::as_array).ok_or("pick needs items")?;
    if items.is_empty() {
        return Err("pick needs at least one item".to_string());
    }
    items
        .iter()
        .map(|item| match item {
            Value::String(label) => Ok(PickerItem { label: label.clone(), detail: String::new(), value: item.clone() }),
            Value::Object(fields) => {
                let label = fields.get("label").and_then(Value::as_str).ok_or("a pick item needs a label")?;
                Ok(PickerItem {
                    label: label.to_string(),
                    detail: fields.get("detail").and_then(Value::as_str).unwrap_or("").to_string(),
                    value: fields.get("value").cloned().unwrap_or_else(|| json!(label)),
                })
            }
            _ => Err("a pick item must be a string or an object".to_string()),
        })
        .collect()
}
