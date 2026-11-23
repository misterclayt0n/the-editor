//! The editor's state: buffers, panes, and how keys and commands change them.
//!
//! One `Editor` lives in the server process. Every pane is a `Client` with
//! its own mode and its own selection per buffer, so two panes on one buffer
//! move independently and both follow each other's edits.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use the_editor_core::text::{col_at, last_line, line_count, line_end, line_start, prev_grapheme};
use the_editor_core::{ChangeSet, Range, Rope, RopeSlice, Selection};

use crate::commands::{self, Args, CmdResult};
use crate::document::{DocId, DocKind, Document};
use crate::keymap::{Keymap, Lookup};
use crate::protocol::{ServerMsg, absolute};
use crate::ui::{Picker, PickerAction, Prompt};

pub type ClientId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Normal,
    Insert,
    Select,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Normal => "normal",
            Mode::Insert => "insert",
            Mode::Select => "select",
        }
    }
}

/// A pane's position in one buffer.
pub struct ViewState {
    pub selection: Selection,
    /// The first line shown.
    pub top: usize,
    /// The first display column shown.
    pub left: usize,
}

pub struct Message {
    pub text: String,
    pub error: bool,
}

/// One attached pane.
pub struct Client {
    pub id: ClientId,
    pub cols: u16,
    pub rows: u16,
    /// What can split this pane: `rex`, `tmux`, or `none`.
    pub host: String,
    pub doc: DocId,
    pub last_doc: Option<DocId>,
    pub views: HashMap<DocId, ViewState>,
    pub mode: Mode,
    /// Keys typed so far of a multi-key binding.
    pub pending: Vec<String>,
    pub count: Option<usize>,
    /// A command that takes its `char` argument from the next key.
    pub awaiting: Option<(String, Value)>,
    pub prompt: Option<Prompt>,
    pub picker: Option<Picker>,
    pub message: Option<Message>,
    /// Insert mode was entered by appending, so leaving it steps back.
    pub restore_cursor: bool,
    /// When this pane last got input; the newest pane is the CLI's target.
    pub active: u64,
    /// Whether the terminal reports this pane as focused.
    pub focused: bool,
}

/// Something the server must deliver after a command ran.
pub enum Outgoing {
    Send(ClientId, ServerMsg),
    Respond {
        conn: u64,
        id: u64,
        result: Result<Value, String>,
    },
    /// Runs a shell command without waiting for it, for the `spawn` command.
    Background {
        client: ClientId,
        command: String,
    },
}

pub struct Editor {
    pub docs: BTreeMap<DocId, Document>,
    pub clients: BTreeMap<ClientId, Client>,
    pub keymap: Keymap,
    /// Yanked text by register name, one entry per selection.
    pub registers: HashMap<char, Vec<String>>,
    /// The last search pattern.
    pub search: Option<String>,
    pub prompt_history: HashMap<&'static str, Vec<String>>,
    pub cwd: PathBuf,
    pub socket: PathBuf,
    pub exe: PathBuf,
    pub outbox: Vec<Outgoing>,
    pub quit: bool,
    pub tab_width: usize,
    /// Draw with colors for a light terminal background.
    pub light: bool,
    /// Show pickers with the multiplexer's own picker where it has one.
    pub host_pickers: bool,
    /// Errors from the config file, shown to the first pane.
    pub startup_errors: Vec<String>,
    next_doc: DocId,
    pub(crate) tick: u64,
}

/// The char a key types, if it types one.
pub fn key_char(key: &str) -> Option<char> {
    match key {
        "space" => Some(' '),
        "tab" => Some('\t'),
        _ => {
            let mut chars = key.chars();
            let first = chars.next()?;
            chars.next().is_none().then_some(first)
        }
    }
}

/// Lines kept visible above and below the cursor.
pub fn scrolloff(height: usize) -> usize {
    3.min(height.saturating_sub(1) / 2)
}

/// Columns the line-number gutter takes, including its trailing space.
pub fn gutter_width(lines: usize) -> usize {
    lines.to_string().len().max(3) + 1
}

/// Fits a selection to a mode. Insert mode has points. The other modes have
/// ranges at least one char wide, and a cursor past the end of the text
/// moves onto the last char.
fn fit(selection: &Selection, text: RopeSlice, insert: bool) -> Selection {
    let len = text.len_chars();
    selection.transform(|range| {
        if insert {
            Range::point(range.head).with_goal(range.goal_col)
        } else if range.is_empty() && range.head == len && len > 0 {
            Range::new(prev_grapheme(text, len), len).with_goal(range.goal_col)
        } else {
            range.min_width_1(text)
        }
    })
}

impl Editor {
    pub fn new(cwd: PathBuf, socket: PathBuf) -> Self {
        Self {
            docs: BTreeMap::new(),
            clients: BTreeMap::new(),
            keymap: Keymap::default(),
            registers: HashMap::new(),
            search: None,
            prompt_history: HashMap::new(),
            cwd,
            socket,
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("the-editor")),
            outbox: Vec::new(),
            quit: false,
            tab_width: 4,
            light: false,
            host_pickers: true,
            startup_errors: Vec::new(),
            next_doc: 1,
            tick: 0,
        }
    }

    /// Runs the config file: one command line per line, `#` for comments.
    pub fn load_config(&mut self) {
        let path = std::env::var_os("THE_EDITOR_CONFIG").map(PathBuf::from).or_else(|| {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
            Some(base.join("the-editor").join("init"))
        });
        let Some(path) = path else { return };
        let Ok(source) = std::fs::read_to_string(&path) else { return };
        for (number, line) in source.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Err(error) = self.run_line(0, line) {
                self.startup_errors.push(format!("{}:{}: {error}", path.display(), number + 1));
            }
        }
    }

    // Buffers.

    pub fn add_doc(&mut self, title: &str, text: &str, kind: DocKind, readonly: bool) -> DocId {
        let id = self.next_doc;
        self.next_doc += 1;
        self.docs.insert(id, Document::new(id, title, text, kind, readonly));
        id
    }

    /// Opens a file, or returns the buffer that already has it.
    pub fn open_path(&mut self, path: &Path) -> Result<DocId, String> {
        let path = absolute(path, &self.cwd);
        if let Some(doc) = self.docs.values().find(|doc| doc.path.as_deref() == Some(path.as_path())) {
            return Ok(doc.id);
        }
        let doc = Document::open(self.next_doc, &path)?;
        let id = doc.id;
        self.next_doc += 1;
        self.docs.insert(id, doc);
        Ok(id)
    }

    /// Removes a buffer. Panes that show it switch to another one.
    pub fn close_doc(&mut self, id: DocId) {
        if self.docs.remove(&id).is_none() {
            return;
        }
        let showing: Vec<ClientId> =
            self.clients.values().filter(|client| client.doc == id).map(|client| client.id).collect();
        for client in showing {
            let last = self.clients[&client].last_doc.filter(|doc| self.docs.contains_key(doc));
            let next = match last.or_else(|| self.docs.keys().next_back().copied()) {
                Some(doc) => doc,
                None => self.add_doc("[scratch]", "", DocKind::Scratch, false),
            };
            self.show(client, next);
        }
        for client in self.clients.values_mut() {
            client.views.remove(&id);
            if client.last_doc == Some(id) {
                client.last_doc = None;
            }
        }
    }

    // Panes.

    pub fn attach(&mut self, id: ClientId, cols: u16, rows: u16, host: String, doc: Option<DocId>) {
        let doc = match doc.filter(|doc| self.docs.contains_key(doc)) {
            Some(doc) => doc,
            None => match self.docs.values().find(|doc| doc.kind == DocKind::Scratch && doc.text.len_chars() == 0) {
                Some(doc) => doc.id,
                None => self.add_doc("[scratch]", "", DocKind::Scratch, false),
            },
        };
        self.tick += 1;
        let message = (!self.startup_errors.is_empty())
            .then(|| Message { text: std::mem::take(&mut self.startup_errors).join("; "), error: true });
        self.clients.insert(
            id,
            Client {
                id,
                cols,
                rows,
                host,
                doc,
                last_doc: None,
                views: HashMap::new(),
                mode: Mode::Normal,
                pending: Vec::new(),
                count: None,
                awaiting: None,
                prompt: None,
                picker: None,
                message,
                restore_cursor: false,
                active: self.tick,
                focused: true,
            },
        );
        self.show(id, doc);
    }

    pub fn detach(&mut self, id: ClientId) {
        self.set_mode(id, Mode::Normal);
        let Some(pane) = self.clients.remove(&id) else { return };
        // A `pick` request this pane was showing gets its answer: nothing.
        if let Some(Picker { action: PickerAction::Reply { conn, id }, .. }) = pane.picker {
            self.outbox.push(Outgoing::Respond { conn, id, result: Ok(Value::Null) });
        }
    }

    pub fn touch(&mut self, client: ClientId) {
        self.tick += 1;
        if let Some(client) = self.clients.get_mut(&client) {
            client.active = self.tick;
        }
    }

    /// The pane a CLI call acts on: the one named, or the one used last.
    pub fn target(&self, explicit: Option<ClientId>) -> Option<ClientId> {
        match explicit {
            Some(id) => self.clients.contains_key(&id).then_some(id),
            None => self.clients.values().max_by_key(|client| client.active).map(|client| client.id),
        }
    }

    /// Shows a buffer in a pane, at the position the pane last had in it.
    pub fn show(&mut self, client: ClientId, doc: DocId) {
        if !self.docs.contains_key(&doc) {
            return;
        }
        self.set_mode(client, Mode::Normal);
        let Some(pane) = self.clients.get_mut(&client) else { return };
        if pane.doc != doc {
            pane.last_doc = Some(pane.doc);
            pane.doc = doc;
        }
        let view =
            pane.views.entry(doc).or_insert_with(|| ViewState { selection: Selection::point(0), top: 0, left: 0 });
        let selection = view.selection.clone();
        self.set_selection(client, selection);
    }

    /// Puts the cursor on a one-based line and column and centers the line.
    pub fn goto(&mut self, client: ClientId, line: usize, col: Option<usize>) {
        let Some(pane) = self.clients.get(&client) else { return };
        let rope = self.docs[&pane.doc].text.clone();
        let text = rope.slice(..);
        let line = line.saturating_sub(1).min(last_line(text));
        let start = line_start(text, line);
        let pos = (start + col.unwrap_or(1).saturating_sub(1)).min(line_end(text, line));
        let height = (pane.rows as usize).saturating_sub(2);
        self.set_selection(client, Selection::point(pos));
        if let Some(view) = self.view_mut(client) {
            view.top = line.saturating_sub(height / 2);
        }
    }

    pub fn rope(&self, client: ClientId) -> Rope {
        self.docs[&self.clients[&client].doc].text.clone()
    }

    pub fn doc(&self, client: ClientId) -> &Document {
        &self.docs[&self.clients[&client].doc]
    }

    pub fn selection(&self, client: ClientId) -> Selection {
        let pane = &self.clients[&client];
        pane.views[&pane.doc].selection.clone()
    }

    pub fn view_mut(&mut self, client: ClientId) -> Option<&mut ViewState> {
        let pane = self.clients.get_mut(&client)?;
        let doc = pane.doc;
        pane.views.get_mut(&doc)
    }

    /// Sets a pane's selection, fitted to its mode: points in insert mode,
    /// ranges at least one char wide otherwise.
    pub fn set_selection(&mut self, client: ClientId, selection: Selection) {
        let Some(pane) = self.clients.get_mut(&client) else { return };
        let Some(doc) = self.docs.get(&pane.doc) else { return };
        let text = doc.text.slice(..);
        let selection = fit(&selection.clamp(text.len_chars()), text, pane.mode == Mode::Insert);
        let doc = pane.doc;
        if let Some(view) = pane.views.get_mut(&doc) {
            view.selection = selection;
        }
    }

    /// Applies changes to a pane's buffer as one history entry. Every pane's
    /// selection in that buffer follows the changes; this pane's becomes
    /// `selection` when one is given.
    pub fn apply(&mut self, client: ClientId, changes: ChangeSet, selection: Option<Selection>) -> Result<(), String> {
        let pane = self.clients.get(&client).ok_or("no such pane")?;
        let (doc_id, group) = (pane.doc, pane.mode == Mode::Insert);
        if changes.is_empty() {
            if let Some(selection) = selection {
                self.set_selection(client, selection);
            }
            return Ok(());
        }
        let before = pane.views[&doc_id].selection.clone();
        let doc = self.docs.get_mut(&doc_id).ok_or("no such buffer")?;
        if doc.readonly {
            return Err("this buffer is read-only".to_string());
        }
        let inverse = changes.invert(&doc.text);
        changes.apply(&mut doc.text);
        self.remap_views(doc_id, &changes);
        if let Some(selection) = selection {
            self.set_selection(client, selection);
        }
        let after = self.selection(client);
        if let Some(doc) = self.docs.get_mut(&doc_id) {
            doc.history.record(changes, inverse, &before, &after, group);
        }
        Ok(())
    }

    /// Moves every pane's selection in `doc_id` across `changes`.
    fn remap_views(&mut self, doc_id: DocId, changes: &ChangeSet) {
        let Some(doc) = self.docs.get(&doc_id) else { return };
        let text = doc.text.slice(..);
        for pane in self.clients.values_mut() {
            let insert = pane.mode == Mode::Insert && pane.doc == doc_id;
            if let Some(view) = pane.views.get_mut(&doc_id) {
                view.selection = fit(&view.selection.map(changes).clamp(text.len_chars()), text, insert);
            }
        }
    }

    /// Undoes or redoes one history entry. Returns false at the end of the
    /// history.
    pub fn time_travel(&mut self, client: ClientId, redo: bool) -> bool {
        let Some(pane) = self.clients.get(&client) else { return false };
        let doc_id = pane.doc;
        let Some(doc) = self.docs.get_mut(&doc_id) else { return false };
        let revision = if redo { doc.history.redo() } else { doc.history.undo() };
        let Some(revision) = revision else { return false };
        let steps: Vec<&ChangeSet> = if redo {
            revision.steps.iter().map(|(forward, _)| forward).collect()
        } else {
            revision.steps.iter().rev().map(|(_, inverse)| inverse).collect()
        };
        for step in steps {
            if let Some(doc) = self.docs.get_mut(&doc_id) {
                step.apply(&mut doc.text);
            }
            self.remap_views(doc_id, step);
        }
        self.set_selection(client, if redo { revision.after } else { revision.before });
        true
    }

    pub fn set_mode(&mut self, client: ClientId, mode: Mode) {
        let Some(pane) = self.clients.get_mut(&client) else { return };
        let old = pane.mode;
        if old == mode {
            return;
        }
        pane.mode = mode;
        pane.pending.clear();
        pane.count = None;
        let restore = std::mem::take(&mut pane.restore_cursor);
        let doc_id = pane.doc;
        if old != Mode::Insert {
            return;
        }
        let Some(doc) = self.docs.get_mut(&doc_id) else { return };
        doc.history.commit();
        let rope = doc.text.clone();
        let text = rope.slice(..);
        let selection = self.selection(client).transform(|range| {
            let pos = range.head.min(text.len_chars());
            let start = text.line_to_char(text.char_to_line(pos));
            if restore && pos > start { Range::point(prev_grapheme(text, pos)) } else { Range::point(pos) }
        });
        self.set_selection(client, selection);
    }

    pub fn message(&mut self, client: ClientId, text: impl Into<String>) {
        if let Some(pane) = self.clients.get_mut(&client) {
            pane.message = Some(Message { text: text.into(), error: false });
        }
    }

    pub fn error(&mut self, client: ClientId, text: impl Into<String>) {
        if let Some(pane) = self.clients.get_mut(&client) {
            pane.message = Some(Message { text: text.into(), error: true });
        }
    }

    /// Scrolls a pane so that its primary cursor is on screen.
    pub fn sync_view(&mut self, client: ClientId) {
        let tab_width = self.tab_width;
        let Some(pane) = self.clients.get_mut(&client) else { return };
        let Some(doc) = self.docs.get(&pane.doc) else { return };
        let text = doc.text.slice(..);
        let height = (pane.rows as usize).saturating_sub(2).max(1);
        let width = (pane.cols as usize).saturating_sub(gutter_width(line_count(text))).max(1);
        let doc_id = pane.doc;
        let Some(view) = pane.views.get_mut(&doc_id) else { return };
        let cursor = view.selection.primary().cursor(text).min(text.len_chars());
        let line = text.char_to_line(cursor);
        let margin = scrolloff(height);
        if line < view.top + margin {
            view.top = line.saturating_sub(margin);
        }
        if line + margin + 1 > view.top + height {
            view.top = line + margin + 1 - height;
        }
        view.top = view.top.min(last_line(text));
        let col = col_at(text, cursor, tab_width);
        if col < view.left {
            // Show the line from its start again as soon as the cursor fits.
            view.left = if col < width { 0 } else { col };
        } else if col >= view.left + width {
            view.left = col + 1 - width;
        }
    }

    // Keys and commands.

    /// Feeds one key to a pane: to its picker or prompt if one is open,
    /// otherwise through the keymap.
    pub fn handle_key(&mut self, client: ClientId, key: &str) {
        self.touch(client);
        let Some(pane) = self.clients.get_mut(&client) else { return };
        pane.message = None;
        if pane.picker.is_some() {
            return self.picker_key(client, key);
        }
        if pane.prompt.is_some() {
            return self.prompt_key(client, key);
        }
        if let Some((command, mut args)) = pane.awaiting.take() {
            if let Some(ch) = key_char(key) {
                args["char"] = json!(ch.to_string());
                self.invoke(client, &command, args);
            }
            return;
        }
        if pane.mode != Mode::Insert
            && pane.pending.is_empty()
            && let Some(digit) = key_char(key).and_then(|ch| ch.to_digit(10))
            && (digit != 0 || pane.count.is_some())
        {
            pane.count = Some((pane.count.unwrap_or(0) * 10 + digit as usize).min(1_000_000));
            return;
        }
        pane.pending.push(key.to_string());
        let mode = pane.mode;
        match self.keymap.lookup(mode, &pane.pending) {
            Lookup::Pending => {}
            Lookup::Found(binding) => {
                let (command, mut args) = (binding.command.clone(), binding.args.clone());
                pane.pending.clear();
                if let Some(count) = pane.count.take() {
                    args["count"] = json!(count);
                }
                self.invoke(client, &command, args);
            }
            Lookup::None => {
                let typed = pane.pending.len() == 1;
                pane.pending.clear();
                pane.count = None;
                if mode == Mode::Insert
                    && typed
                    && let Some(ch) = key_char(key)
                {
                    self.invoke(client, "insert_text", json!({ "text": ch.to_string() }));
                }
            }
        }
    }

    /// Takes text pasted into a pane's terminal.
    pub fn handle_paste(&mut self, client: ClientId, text: &str) {
        self.touch(client);
        if !self.paste_into_overlay(client, text) {
            self.invoke(client, "insert_text", json!({ "text": text }));
        }
    }

    /// Runs a command for a key or picker. A command that needs a char
    /// waits for the next key, and a failure becomes the pane's message.
    pub fn invoke(&mut self, client: ClientId, name: &str, args: Value) {
        if let Some(spec) = commands::find(name)
            && spec.needs_char
            && args.get("char").is_none()
        {
            if let Some(pane) = self.clients.get_mut(&client) {
                pane.awaiting = Some((name.to_string(), args));
            }
            return;
        }
        if let Err(error) = self.run(client, name, &args) {
            self.error(client, error);
        }
    }

    /// Runs a command by name with JSON arguments.
    pub fn run(&mut self, client: ClientId, name: &str, args: &Value) -> CmdResult {
        let spec = commands::find(name).ok_or_else(|| format!("unknown command: {name}"))?;
        let mode = match self.clients.get(&client) {
            Some(pane) => pane.mode,
            None if spec.global => Mode::Normal,
            None => return Err(format!("{} needs a pane, and none is attached", spec.name)),
        };
        let mut args = if args.is_object() { args.clone() } else { json!({}) };
        if spec.motion && mode == Mode::Select && args.get("extend").is_none() {
            args["extend"] = json!(true);
        }
        (spec.run)(self, client, &Args(&args))
    }

    /// Runs a command line as typed after `:`, such as `write notes.txt`.
    pub fn run_line(&mut self, client: ClientId, line: &str) -> CmdResult {
        let line = line.trim().trim_start_matches(':').trim_start();
        if line.is_empty() {
            return Ok(Value::Null);
        }
        if line.chars().all(|ch| ch.is_ascii_digit()) {
            return self.run(client, "goto_line", &json!({ "line": line.parse::<usize>().unwrap_or(1) }));
        }
        let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let (name, force) = match name.strip_suffix('!') {
            Some(name) => (name, true),
            None => (name, false),
        };
        let spec = commands::find(name).ok_or_else(|| format!("unknown command: {name}"))?;
        let mut args = commands::parse_line_args(spec, rest)?;
        if force {
            args["force"] = json!(true);
        }
        self.run(client, spec.name, &args)
    }

    /// Asks a pane to open a new pane beside itself that shows `doc`, with
    /// the cursor at a one-based line and column.
    pub fn spawn_pane(
        &mut self,
        client: ClientId,
        direction: &str,
        doc: DocId,
        at: Option<(usize, Option<usize>)>,
    ) -> Result<(), String> {
        let pane = self.clients.get(&client).ok_or("no such pane")?;
        if pane.host == "none" {
            return Err("this pane is not inside Rex or tmux, so it has nothing to split".to_string());
        }
        if !matches!(direction, "right" | "below" | "left" | "above") {
            return Err(format!("unknown split direction: {direction} (use right, below, left, or above)"));
        }
        let mut argv = vec![
            self.exe.display().to_string(),
            "--socket".to_string(),
            self.socket.display().to_string(),
            "attach".to_string(),
            "--buffer".to_string(),
            doc.to_string(),
        ];
        if let Some((line, col)) = at {
            argv.extend(["--line".to_string(), line.to_string()]);
            if let Some(col) = col {
                argv.extend(["--col".to_string(), col.to_string()]);
            }
        }
        self.outbox.push(Outgoing::Send(client, ServerMsg::Spawn { direction: direction.to_string(), argv }));
        Ok(())
    }

    /// Runs `sh -c command` in the editor's directory and returns what it
    /// printed. The editor waits for the command, so the command cannot call
    /// the `the-editor` CLI; the `spawn` command runs one that can.
    pub fn shell(&self, client: ClientId, command: &str, stdin: Option<String>) -> Result<String, String> {
        let mut process = Command::new("sh");
        process
            .arg("-c")
            .arg(command)
            .current_dir(&self.cwd)
            .env("THE_EDITOR_SOCKET", &self.socket)
            .env("THE_EDITOR_CLIENT", client.to_string())
            .env("THE_EDITOR_BLOCKING", "1")
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = self.clients.get(&client).and_then(|pane| self.docs[&pane.doc].path.clone()) {
            process.env("THE_EDITOR_FILE", path);
        }
        let mut child = process.spawn().map_err(|error| format!("sh: {error}"))?;
        let writer = child.stdin.take().zip(stdin).map(|(mut pipe, input)| {
            // Written from a thread so a command that prints before it has
            // read everything cannot deadlock against us.
            std::thread::spawn(move || {
                let _ = pipe.write_all(input.as_bytes());
            })
        });
        let output = child.wait_with_output().map_err(|error| format!("sh: {error}"))?;
        if let Some(writer) = writer {
            let _ = writer.join();
        }
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let reason = stderr.lines().next().unwrap_or("").trim().to_string();
            return Err(if reason.is_empty() { format!("`{command}` failed: {}", output.status) } else { reason });
        }
        String::from_utf8(output.stdout).map_err(|_| format!("`{command}` printed text that is not UTF-8"))
    }

    // State for `the-editor get`.

    pub fn describe_clients(&self) -> Value {
        Value::Array(
            self.clients
                .values()
                .map(|pane| {
                    json!({
                        "id": pane.id, "buffer": pane.doc, "mode": pane.mode.name(), "host": pane.host,
                        "cols": pane.cols, "rows": pane.rows,
                    })
                })
                .collect(),
        )
    }

    pub fn describe_buffers(&self) -> Value {
        Value::Array(
            self.docs
                .values()
                .map(|doc| {
                    json!({
                        "id": doc.id, "name": doc.name(&self.cwd), "kind": doc.kind.name(),
                        "path": doc.path.as_ref().map(|path| path.display().to_string()),
                        "modified": doc.is_modified(), "readonly": doc.readonly,
                        "lines": line_count(doc.text.slice(..)),
                    })
                })
                .collect(),
        )
    }

    pub fn describe_selection(&self, client: ClientId) -> Value {
        let pane = &self.clients[&client];
        let rope = &self.docs[&pane.doc].text;
        let text = rope.slice(..);
        let selection = &pane.views[&pane.doc].selection;
        let place = |pos: usize| {
            let line = text.char_to_line(pos);
            json!({ "line": line + 1, "col": pos - text.line_to_char(line) + 1 })
        };
        let ranges: Vec<Value> = selection
            .ranges()
            .iter()
            .map(|range| {
                json!({
                    "anchor": range.anchor, "head": range.head,
                    "start": place(range.from()), "end": place(range.to()),
                    "cursor": place(range.cursor(text)),
                    "text": text.slice(range.from()..range.to()).to_string(),
                })
            })
            .collect();
        json!({ "client": client, "buffer": pane.doc, "mode": pane.mode.name(), "primary": selection.primary_index(), "ranges": ranges })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::PickerItem;

    /// An editor with pane 1 on a buffer that holds `text`.
    fn editor(text: &str) -> Editor {
        let mut ed = Editor::new(PathBuf::from("/"), PathBuf::from("/nonexistent.sock"));
        let doc = ed.add_doc("[test]", text, DocKind::Scratch, false);
        ed.attach(1, 80, 24, "none".to_string(), Some(doc));
        ed
    }

    /// Presses keys given by name, separated by spaces.
    fn press(ed: &mut Editor, client: ClientId, keys: &str) {
        for key in keys.split_whitespace() {
            ed.handle_key(client, key);
        }
    }

    /// Types text one char at a time, as a keyboard would.
    fn type_text(ed: &mut Editor, client: ClientId, text: &str) {
        for ch in text.chars() {
            match ch {
                ' ' => ed.handle_key(client, "space"),
                '\n' => ed.handle_key(client, "enter"),
                ch => ed.handle_key(client, &ch.to_string()),
            }
        }
    }

    fn text(ed: &Editor) -> String {
        ed.rope(1).to_string()
    }

    fn selected(ed: &Editor, client: ClientId) -> Vec<String> {
        let rope = ed.rope(client);
        ed.selection(client).ranges().iter().map(|range| rope.slice(range.from()..range.to()).to_string()).collect()
    }

    fn error(ed: &Editor, client: ClientId) -> Option<&str> {
        ed.clients[&client].message.as_ref().filter(|message| message.error).map(|message| message.text.as_str())
    }

    #[test]
    fn word_motions_select_and_delete_removes_the_selection() {
        let mut ed = editor("one two three\n");
        press(&mut ed, 1, "w");
        assert_eq!(selected(&ed, 1), ["one "]);
        press(&mut ed, 1, "d");
        assert_eq!(text(&ed), "two three\n");
        // A count repeats the motion; the selection is the last word moved over.
        press(&mut ed, 1, "2 w");
        assert_eq!(selected(&ed, 1), ["three"]);
    }

    #[test]
    fn undo_and_redo_step_through_changes_and_restore_the_selection() {
        let mut ed = editor("one two three\n");
        press(&mut ed, 1, "w d w d");
        assert_eq!(text(&ed), "three\n");
        press(&mut ed, 1, "u");
        assert_eq!(text(&ed), "two three\n");
        assert_eq!(selected(&ed, 1), ["two "]);
        press(&mut ed, 1, "u");
        assert_eq!(text(&ed), "one two three\n");
        press(&mut ed, 1, "U U");
        assert_eq!(text(&ed), "three\n");
        press(&mut ed, 1, "U");
        assert_eq!(error(&ed, 1), None);
        assert_eq!(text(&ed), "three\n");
    }

    #[test]
    fn typing_at_every_selection_undoes_as_one_change() {
        let mut ed = editor("a1 b1\nc1\n");
        press(&mut ed, 1, "% s 1 enter");
        assert_eq!(selected(&ed, 1), ["1", "1", "1"]);
        press(&mut ed, 1, "c");
        type_text(&mut ed, 1, "xy");
        press(&mut ed, 1, "esc");
        assert_eq!(text(&ed), "axy bxy\ncxy\n");
        press(&mut ed, 1, "u");
        assert_eq!(text(&ed), "a1 b1\nc1\n");
    }

    #[test]
    fn a_yanked_line_pastes_as_a_line() {
        let mut ed = editor("a\nb\nc\n");
        press(&mut ed, 1, "x d");
        assert_eq!(text(&ed), "b\nc\n");
        // The cursor is in the middle of nothing: the line goes below `b`.
        press(&mut ed, 1, "p");
        assert_eq!(text(&ed), "b\na\nc\n");
        press(&mut ed, 1, "P");
        assert_eq!(text(&ed), "b\na\na\nc\n");
    }

    #[test]
    fn a_line_pastes_after_a_last_line_without_a_line_break() {
        let mut ed = editor("a\nb");
        press(&mut ed, 1, "x y j p");
        assert_eq!(text(&ed), "a\nb\na");
    }

    #[test]
    fn opening_a_line_keeps_the_indentation() {
        let mut ed = editor("    foo\nbar\n");
        press(&mut ed, 1, "o");
        type_text(&mut ed, 1, "x");
        press(&mut ed, 1, "esc");
        assert_eq!(text(&ed), "    foo\n    x\nbar\n");
        press(&mut ed, 1, "g g O");
        type_text(&mut ed, 1, "y");
        press(&mut ed, 1, "esc");
        assert_eq!(text(&ed), "    y\n    foo\n    x\nbar\n");
    }

    #[test]
    fn append_inserts_after_the_selection_and_escape_steps_back() {
        let mut ed = editor("ab\n");
        press(&mut ed, 1, "a");
        type_text(&mut ed, 1, "X");
        press(&mut ed, 1, "esc");
        assert_eq!(text(&ed), "aXb\n");
        assert_eq!(selected(&ed, 1), ["X"]);
        press(&mut ed, 1, "i");
        type_text(&mut ed, 1, "Y");
        press(&mut ed, 1, "esc");
        assert_eq!(text(&ed), "aYXb\n");
        assert_eq!(selected(&ed, 1), ["X"]);
    }

    #[test]
    fn select_mode_extends_and_escape_leaves_it() {
        let mut ed = editor("abcdef\n");
        press(&mut ed, 1, "v l l");
        assert_eq!(selected(&ed, 1), ["abc"]);
        press(&mut ed, 1, "esc l");
        assert_eq!(selected(&ed, 1), ["d"]);
    }

    #[test]
    fn search_selects_matches_and_wraps_around() {
        let mut ed = editor("foo bar foo baz\n");
        press(&mut ed, 1, "/ b a enter");
        assert_eq!(ed.selection(1).primary().from(), 4);
        press(&mut ed, 1, "n");
        assert_eq!(ed.selection(1).primary().from(), 12);
        press(&mut ed, 1, "n");
        assert_eq!(ed.selection(1).primary().from(), 4);
        press(&mut ed, 1, "N");
        assert_eq!(ed.selection(1).primary().from(), 12);
        assert_eq!(selected(&ed, 1), ["ba"]);
        // A cancelled search puts the selection back.
        press(&mut ed, 1, "/ f o esc");
        assert_eq!(ed.selection(1).primary().from(), 12);
    }

    #[test]
    fn panes_on_one_buffer_follow_each_others_edits() {
        let mut ed = editor("hello world\n");
        let doc = ed.clients[&1].doc;
        ed.attach(2, 80, 24, "none".to_string(), Some(doc));
        press(&mut ed, 2, "w w");
        assert_eq!(selected(&ed, 2), ["world"]);
        press(&mut ed, 1, "i");
        type_text(&mut ed, 1, "XY ");
        // The other pane still selects the same word, now further along.
        assert_eq!(selected(&ed, 2), ["world"]);
        assert_eq!(ed.selection(2).primary().from(), 9);
        press(&mut ed, 2, "d");
        assert_eq!(text(&ed), "XY hello \n");
        // The first pane is still typing where it was.
        type_text(&mut ed, 1, "Z");
        assert_eq!(text(&ed), "XY Zhello \n");
    }

    #[test]
    fn a_read_only_buffer_refuses_changes() {
        let mut ed = Editor::new(PathBuf::from("/"), PathBuf::from("/nonexistent.sock"));
        let doc = ed.add_doc("[diff]", "-a\n+b\n", DocKind::Diff, true);
        ed.attach(1, 80, 24, "none".to_string(), Some(doc));
        press(&mut ed, 1, "x d");
        assert_eq!(text(&ed), "-a\n+b\n");
        assert_eq!(error(&ed, 1), Some("this buffer is read-only"));
        press(&mut ed, 1, "i");
        assert_eq!(ed.clients[&1].mode, Mode::Normal);
    }

    #[test]
    fn command_lines_bind_keys_and_run_commands() {
        let mut ed = editor("b\na\n");
        ed.run_line(0, r#"bind normal "space s" pipe sort"#).unwrap();
        press(&mut ed, 1, "% space s");
        assert_eq!(text(&ed), "a\nb\n");
        assert!(ed.run_line(1, "nonsense").is_err());
        assert!(ed.run_line(1, "bind normal x nonsense").is_err());
        ed.run_line(1, "2").unwrap();
        assert_eq!(selected(&ed, 1), ["b"]);
    }

    #[test]
    fn a_pick_request_is_answered_with_the_chosen_item() {
        let mut ed = editor("");
        let items = ["alpha", "beta", "gamma"]
            .map(|label| PickerItem { label: label.to_string(), detail: String::new(), value: json!(label) })
            .to_vec();
        ed.open_picker(1, Picker::new("pick", items.clone(), PickerAction::Reply { conn: 7, id: 3 }));
        press(&mut ed, 1, "m m enter");
        assert!(matches!(
            ed.outbox.as_slice(),
            [Outgoing::Respond { conn: 7, id: 3, result: Ok(value) }] if value == "gamma"
        ));
        // Cancelling answers too, so the caller is not left waiting.
        ed.outbox.clear();
        ed.open_picker(1, Picker::new("pick", items, PickerAction::Reply { conn: 7, id: 4 }));
        press(&mut ed, 1, "esc");
        assert!(matches!(ed.outbox.as_slice(), [Outgoing::Respond { conn: 7, id: 4, result: Ok(Value::Null) }]));
    }

    /// The `HostPick` a pane was last sent: its request and its item labels.
    fn host_pick(ed: &Editor, client: ClientId) -> Option<(u64, String, Vec<String>)> {
        ed.outbox.iter().rev().find_map(|outgoing| match outgoing {
            Outgoing::Send(to, ServerMsg::HostPick { id, title, items, .. }) if *to == client => {
                Some((*id, title.clone(), items.iter().map(|item| item.label.clone()).collect()))
            }
            _ => None,
        })
    }

    fn pick_request(ed: &mut Editor, reply: u64) -> u64 {
        let items = ["alpha", "beta", "gamma"]
            .map(|label| PickerItem { label: label.to_string(), detail: String::new(), value: json!(label) })
            .to_vec();
        ed.open_picker(1, Picker::new("pick", items, PickerAction::Reply { conn: 7, id: reply }));
        host_pick(ed, 1).expect("a pane in Rex asks Rex to show its picker").0
    }

    fn replies(ed: &Editor) -> Vec<(u64, Value)> {
        ed.outbox
            .iter()
            .filter_map(|outgoing| match outgoing {
                Outgoing::Respond { id, result: Ok(value), .. } => Some((*id, value.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_pane_in_rex_hands_its_picker_to_rex() {
        let mut ed = editor("");
        ed.clients.get_mut(&1).unwrap().host = "rex".to_string();

        // Rex answers with the index of the item among those it was sent.
        let request = pick_request(&mut ed, 3);
        assert_eq!(host_pick(&ed, 1).unwrap().2, ["alpha", "beta", "gamma"]);
        ed.host_picked(1, request, Ok(Some(1)));
        assert_eq!(replies(&ed), [(3, json!("beta"))]);
        assert!(ed.clients[&1].picker.is_none());

        // Closing the picker in Rex answers with nothing.
        ed.outbox.clear();
        let request = pick_request(&mut ed, 4);
        ed.host_picked(1, request, Ok(None));
        assert_eq!(replies(&ed), [(4, Value::Null)]);

        // Escape in the pane closes the picker in Rex too, and a late
        // answer from Rex for it is ignored.
        ed.outbox.clear();
        let request = pick_request(&mut ed, 5);
        press(&mut ed, 1, "esc");
        assert!(
            ed.outbox
                .iter()
                .any(|outgoing| matches!(outgoing, Outgoing::Send(1, ServerMsg::HostPickEnd { id }) if *id == request))
        );
        ed.host_picked(1, request, Ok(Some(0)));
        assert_eq!(replies(&ed), [(5, Value::Null)]);

        // So is an answer for a picker that another one has replaced.
        ed.outbox.clear();
        let replaced = pick_request(&mut ed, 8);
        let current = pick_request(&mut ed, 9);
        ed.host_picked(1, replaced, Ok(Some(0)));
        assert_eq!(replies(&ed), [(8, Value::Null)]);
        ed.host_picked(1, current, Ok(Some(2)));
        assert_eq!(replies(&ed), [(8, Value::Null), (9, json!("gamma"))]);
    }

    #[test]
    fn the_editor_shows_a_picker_that_rex_cannot() {
        let mut ed = editor("");
        ed.clients.get_mut(&1).unwrap().host = "rex".to_string();
        let request = pick_request(&mut ed, 3);
        // Typed before Rex answered: it becomes the query.
        press(&mut ed, 1, "g a enter");
        assert!(replies(&ed).is_empty(), "enter must not choose an item nobody can see");
        ed.host_picked(1, request, Err("no Rex app is connected".to_string()));
        assert_eq!(error(&ed, 1), Some("no Rex app is connected"));
        let picker = ed.clients[&1].picker.as_ref().expect("the picker stays open");
        assert_eq!((picker.host, picker.query.as_str()), (None, "ga"));
        press(&mut ed, 1, "enter");
        assert_eq!(replies(&ed), [(3, json!("gamma"))]);

        // With `picker_host editor`, Rex is not asked at all.
        ed.outbox.clear();
        ed.run_line(0, "picker_host editor").unwrap();
        let items = vec![PickerItem { label: "one".to_string(), detail: String::new(), value: json!(1) }];
        ed.open_picker(1, Picker::new("pick", items, PickerAction::Reply { conn: 7, id: 6 }));
        assert!(host_pick(&ed, 1).is_none());
    }
}
