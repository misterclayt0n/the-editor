//! Commands for files, buffers, search, pickers, panes, and scripting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use serde_json::{Value, json};
use the_editor_core::{Change, ChangeSet, Range, RopeSlice, Selection, object, search as text_search};

use super::{Args, COMMANDS, CmdResult, done, find, parse_line_args};
use crate::document::{DocId, DocKind};
use crate::editor::{ClientId, Editor, Mode, Outgoing};
use crate::keymap::{Binding, parse_mode};
use crate::protocol::{ServerMsg, absolute, split_location};
use crate::ui::{Picker, PickerAction, PickerItem, PromptKind};

/// The most files a picker or a search walks.
const MAX_FILES: usize = 50_000;
/// The most matches a global search lists.
const MAX_MATCHES: usize = 5_000;
/// Files larger than this are skipped by global search.
const MAX_SEARCHED_BYTES: u64 = 1024 * 1024;

/// Makes a path as typed absolute: `~/` is the home directory, and a
/// relative path starts at the editor's directory.
fn resolve(ed: &Editor, path: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => absolute(Path::new(path), &ed.cwd),
    }
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

// Files and buffers.

pub fn open(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let given = args.str("path").ok_or("open needs a path")?;
    let (path, line, col) = split_location(given, &ed.cwd);
    let line = args.usize("line").or(line);
    let col = args.usize("col").or(col);
    let doc = ed.open_path(&resolve(ed, &path))?;
    match args.str("split") {
        Some(direction) => ed.spawn_pane(client, direction, doc, line.map(|line| (line, col)))?,
        None => {
            ed.show(client, doc);
            if let Some(line) = line {
                ed.goto(client, line, col);
            }
        }
    }
    Ok(json!({ "buffer": doc }))
}

pub fn write(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let path = args.str("path").map(|path| resolve(ed, path));
    let id = ed.clients[&client].doc;
    let doc = ed.docs.get_mut(&id).ok_or("no such buffer")?;
    if doc.readonly && path.is_none() {
        return Err("this buffer is read-only; pass a path to save a copy".to_string());
    }
    let bytes = doc.save(path)?;
    let saved = doc.path.as_deref().map(shown);
    let name = doc.name(&ed.cwd);
    ed.message(client, format!("wrote {bytes} bytes to {name}"));
    Ok(json!({ "path": saved, "bytes": bytes }))
}

fn check_unsaved(ed: &Editor) -> Result<(), String> {
    let names: Vec<String> = ed.docs.values().filter(|doc| doc.is_modified()).map(|doc| doc.name(&ed.cwd)).collect();
    if names.is_empty() {
        Ok(())
    } else {
        Err(format!("unsaved changes in {} (add ! to discard them)", names.join(", ")))
    }
}

pub fn quit(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    // Buffers stay open while another pane is attached. The last pane
    // takes the server with it.
    if ed.clients.len() == 1 {
        if !args.flag("force") {
            check_unsaved(ed)?;
        }
        ed.quit = true;
    }
    ed.outbox.push(Outgoing::Send(client, ServerMsg::Exit { message: None }));
    done()
}

pub fn write_quit(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    write(ed, client, args)?;
    quit(ed, client, args)
}

pub fn quit_all(ed: &mut Editor, _client: ClientId, args: &Args) -> CmdResult {
    if !args.flag("force") {
        check_unsaved(ed)?;
    }
    let panes: Vec<ClientId> = ed.clients.keys().copied().collect();
    for pane in panes {
        ed.outbox.push(Outgoing::Send(pane, ServerMsg::Exit { message: None }));
    }
    ed.quit = true;
    done()
}

pub fn new(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let doc = ed.add_doc("[scratch]", "", DocKind::Scratch, false);
    ed.show(client, doc);
    Ok(json!({ "buffer": doc }))
}

pub fn reload(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let doc = ed.doc(client);
    let id = doc.id;
    let path = doc.path.clone().ok_or("this buffer has no file to read again")?;
    if doc.is_modified() && !args.flag("force") {
        return Err("unsaved changes (use reload! to discard them)".to_string());
    }
    let fresh = std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if doc.text == fresh.as_str() {
        ed.message(client, "the file has not changed");
        return done();
    }
    let len = doc.text.len_chars();
    ed.set_mode(client, Mode::Normal);
    let selection = ed.selection(client);
    ed.apply(client, ChangeSet::new(vec![Change::new(0, len, fresh)]), Some(selection))?;
    if let Some(doc) = ed.docs.get_mut(&id) {
        doc.history.mark_saved();
    }
    ed.message(client, "read the file again");
    done()
}

pub fn buffer(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let id = args.usize("id").ok_or("buffer needs a buffer number")? as DocId;
    if !ed.docs.contains_key(&id) {
        return Err(format!("no buffer {id}"));
    }
    ed.show(client, id);
    done()
}

fn cycle(ed: &mut Editor, client: ClientId, forward: bool) -> CmdResult {
    let current = ed.clients[&client].doc;
    let ids: Vec<DocId> = ed.docs.keys().copied().collect();
    let at = ids.iter().position(|id| *id == current).unwrap_or(0);
    let next = if forward { (at + 1) % ids.len() } else { (at + ids.len() - 1) % ids.len() };
    ed.show(client, ids[next]);
    done()
}

pub fn buffer_next(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    cycle(ed, client, true)
}

pub fn buffer_previous(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    cycle(ed, client, false)
}

pub fn buffer_close(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let doc = ed.doc(client);
    if doc.is_modified() && !args.flag("force") {
        return Err("unsaved changes (use buffer_close! to discard them)".to_string());
    }
    let id = doc.id;
    ed.close_doc(id);
    done()
}

pub fn goto_last_accessed_file(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let last = ed.clients[&client]
        .last_doc
        .filter(|doc| ed.docs.contains_key(doc))
        .ok_or("this pane has not shown another buffer")?;
    ed.show(client, last);
    done()
}

/// The old length, new start, and new length of a `@@ -a,b +c,d @@` header,
/// given the text after `@@ `.
fn hunk_header(rest: &str) -> Option<(usize, usize, usize)> {
    let mut parts = rest.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let len = |spec: &str| spec.split_once(',').map_or(Some(1), |(_, len)| len.parse().ok());
    Some((len(old)?, new.split(',').next()?.parse().ok()?, len(new)?))
}

/// The file and line a line of a unified diff is about. A removed line maps
/// to the line that took its place.
fn diff_target(text: RopeSlice, target: usize) -> Option<(String, usize)> {
    let mut path: Option<String> = None;
    let (mut old_left, mut new_left, mut new_line) = (0usize, 0usize, 1usize);
    for index in 0..=target.min(text.len_lines().saturating_sub(1)) {
        let line = text.line(index).to_string();
        if old_left > 0 || new_left > 0 {
            if index == target {
                return Some((path?, new_line));
            }
            match line.chars().next() {
                Some('+') => {
                    new_left = new_left.saturating_sub(1);
                    new_line += 1;
                }
                Some('-') => old_left = old_left.saturating_sub(1),
                Some('\\') => {}
                _ => {
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                    new_line += 1;
                }
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            let name = rest.split('\t').next().unwrap_or(rest).trim_end();
            path = (name != "/dev/null").then(|| name.strip_prefix("b/").unwrap_or(name).to_string());
            if index == target {
                return Some((path?, 1));
            }
        } else if let Some(rest) = line.strip_prefix("@@ ") {
            (old_left, new_line, new_left) = hunk_header(rest)?;
            if index == target {
                return Some((path?, new_line.max(1)));
            }
        }
    }
    None
}

/// Finds a path from a diff, which is relative to the repository's root, by
/// trying the editor's directory and then each directory above it.
fn locate(cwd: &Path, relative: &str) -> Option<PathBuf> {
    cwd.ancestors().map(|dir| dir.join(relative)).find(|path| path.exists())
}

pub fn goto_file(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let range = ed.selection(client).primary();
    let cursor = range.cursor(text).min(text.len_chars());
    let split = args.str("split");

    if ed.doc(client).kind == DocKind::Diff {
        let (path, line) =
            diff_target(text, text.char_to_line(cursor)).ok_or("this line is not part of a file's diff")?;
        let found = locate(&ed.cwd, &path).ok_or_else(|| format!("cannot find {path} under {}", ed.cwd.display()))?;
        return open(ed, client, &Args(&json!({ "path": shown(&found), "line": line, "split": split })));
    }

    let word = if range.len() > 1 {
        text.slice(range.from()..range.to()).to_string()
    } else {
        let (from, to) = object::word_at(text, cursor, true);
        text.slice(from..to).to_string()
    };
    let word = word
        .trim()
        .trim_matches(|ch: char| matches!(ch, '"' | '\'' | '`' | '(' | ')' | '<' | '>' | '[' | ']' | ',' | ';'))
        .trim_end_matches([':', '.']);
    if word.is_empty() {
        return Err("there is no path under the cursor".to_string());
    }
    let (path, line, col) = split_location(word, &ed.cwd);
    // A relative path may be meant from the file it is written in.
    let beside = ed.doc(client).path.as_ref().and_then(|file| file.parent()).map(|dir| dir.join(&path));
    let found = beside.filter(|path| path.exists()).unwrap_or_else(|| resolve(ed, &path));
    if !found.exists() {
        return Err(format!("{path} does not exist"));
    }
    open(ed, client, &Args(&json!({ "path": shown(&found), "line": line, "col": col, "split": split })))
}

pub fn diff(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let (title, patch) = match args.0.get("text").and_then(Value::as_str) {
        Some(patch) => (args.str("title").unwrap_or("[diff]").to_string(), patch.to_string()),
        None => {
            let extra = args.str("args").unwrap_or("");
            let patch = ed.shell(client, &format!("git --no-pager diff --no-color --no-ext-diff {extra}"), None)?;
            (format!("[diff] {extra}").trim_end().to_string(), patch)
        }
    };
    if patch.trim().is_empty() {
        ed.message(client, "there are no changes to show");
        return Ok(json!({ "buffer": null }));
    }
    // A diff with the same name replaces the old one, unless another pane
    // still shows it.
    let stale = ed.docs.values().find(|doc| doc.kind == DocKind::Diff && doc.title == title).map(|doc| doc.id);
    if let Some(stale) = stale
        && !ed.clients.values().any(|pane| pane.id != client && pane.doc == stale)
    {
        ed.close_doc(stale);
    }
    let doc = ed.add_doc(&title, &patch, DocKind::Diff, true);
    match args.str("split") {
        Some(direction) => ed.spawn_pane(client, direction, doc, None)?,
        None => ed.show(client, doc),
    }
    Ok(json!({ "buffer": doc }))
}

// Prompts and search.

pub fn command_mode(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    ed.open_prompt(client, PromptKind::Command);
    done()
}

/// Selects the next or previous match of the last search, `count` times.
/// With `extend`, each match is added to the selection.
fn search_step(ed: &mut Editor, client: ClientId, args: &Args, backward: bool) -> CmdResult {
    let pattern = ed.search.clone().ok_or("nothing has been searched for yet")?;
    let regex = text_search::compile(&pattern)?;
    let rope = ed.rope(client);
    let mut selection = ed.selection(client);
    for _ in 0..args.count() {
        let primary = selection.primary();
        let found = if backward {
            text_search::prev_match(&rope, &regex, primary.from(), true)
        } else {
            text_search::next_match(&rope, &regex, primary.to(), true)
        };
        let (from, to) = found.ok_or_else(|| format!("no match for {pattern}"))?;
        selection = if args.extend() {
            let mut ranges = selection.ranges().to_vec();
            ranges.push(Range::new(from, to));
            let last = ranges.len() - 1;
            Selection::new(ranges, last)
        } else {
            Selection::single(from, to)
        };
    }
    ed.set_selection(client, selection);
    done()
}

fn search_for(ed: &mut Editor, client: ClientId, args: &Args, backward: bool) -> CmdResult {
    let Some(pattern) = args.str("pattern") else {
        ed.open_prompt(client, PromptKind::Search { backward });
        return done();
    };
    text_search::compile(pattern)?;
    ed.search = Some(pattern.to_string());
    search_step(ed, client, args, backward)
}

pub fn search(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    search_for(ed, client, args, false)
}

pub fn rsearch(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    search_for(ed, client, args, true)
}

pub fn search_next(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    search_step(ed, client, args, false)
}

pub fn search_prev(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    search_step(ed, client, args, true)
}

pub fn search_selection(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let rope = ed.rope(client);
    let range = ed.selection(client).primary();
    let selected = rope.slice(range.from()..range.to()).to_string();
    ed.search = Some(regex::escape(&selected));
    ed.message(client, format!("search: {}", selected.lines().next().unwrap_or("")));
    done()
}

pub fn select_regex(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    match args.str("pattern") {
        Some(pattern) => {
            let within = ed.selection(client);
            ed.select_regex(client, &within, pattern)?;
        }
        None => ed.open_prompt(client, PromptKind::SelectRegex),
    }
    done()
}

// Pickers.

/// The files under `root`, skipping what `.gitignore` excludes.
fn walk(root: &Path) -> impl Iterator<Item = PathBuf> {
    WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|entry| !matches!(entry.file_name().to_str(), Some(".git" | ".jj")))
        .sort_by_file_name(|a, b| a.cmp(b))
        .build()
        .flatten()
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .map(|entry| entry.into_path())
        .take(MAX_FILES)
}

pub fn file_picker(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let items: Vec<PickerItem> = walk(&ed.cwd)
        .map(|path| PickerItem {
            label: shown(path.strip_prefix(&ed.cwd).unwrap_or(&path)),
            detail: String::new(),
            value: json!({ "path": shown(&path) }),
        })
        .collect();
    if items.is_empty() {
        return Err(format!("there are no files under {}", ed.cwd.display()));
    }
    ed.open_picker(client, Picker::new("files", items, PickerAction::Run(Some("open".to_string()))).icon("document"));
    done()
}

pub fn buffer_picker(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let items = ed
        .docs
        .values()
        .map(|doc| PickerItem {
            label: doc.name(&ed.cwd),
            detail: if doc.is_modified() { "[+]".to_string() } else { String::new() },
            value: json!({ "id": doc.id }),
        })
        .collect();
    ed.open_picker(
        client,
        Picker::new("buffers", items, PickerAction::Run(Some("buffer".to_string()))).icon("document"),
    );
    done()
}

pub fn command_palette(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let mut keys: HashMap<String, Vec<String>> = HashMap::new();
    for (mode, sequence, binding) in ed.keymap.bindings() {
        if mode == Mode::Normal && binding.args.as_object().is_some_and(|args| args.is_empty()) {
            keys.entry(binding.command.clone()).or_default().push(sequence);
        }
    }
    let items = COMMANDS
        .iter()
        .map(|spec| {
            let hint = keys.get(spec.name).map(|keys| format!("  [{}]", keys.join(", "))).unwrap_or_default();
            PickerItem {
                label: spec.name.to_string(),
                detail: format!("{}{hint}", spec.doc),
                value: json!({ "command": spec.name }),
            }
        })
        .collect();
    ed.open_picker(client, Picker::new("commands", items, PickerAction::Run(None)).icon("gear"));
    done()
}

pub fn global_search(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let Some(pattern) = args.str("pattern") else {
        ed.open_prompt(client, PromptKind::GlobalSearch);
        return done();
    };
    let regex = text_search::compile(pattern)?;
    let mut items = Vec::new();
    'files: for path in walk(&ed.cwd) {
        if path.metadata().map_or(true, |meta| meta.len() > MAX_SEARCHED_BYTES) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else { continue };
        let name = shown(path.strip_prefix(&ed.cwd).unwrap_or(&path));
        for (index, line) in content.lines().enumerate() {
            if !regex.is_match(line) {
                continue;
            }
            items.push(PickerItem {
                label: format!("{name}:{}", index + 1),
                detail: line.trim().chars().take(200).collect(),
                value: json!({ "path": shown(&path), "line": index + 1 }),
            });
            if items.len() >= MAX_MATCHES {
                break 'files;
            }
        }
    }
    if items.is_empty() {
        return Err(format!("no match for {pattern} under {}", ed.cwd.display()));
    }
    // `n` and `N` then step through the matches in an opened file.
    ed.search = Some(pattern.to_string());
    let title = format!("search: {pattern}");
    ed.open_picker(client, Picker::new(title, items, PickerAction::Run(Some("open".to_string()))).icon("document"));
    done()
}

// Panes.

fn split(ed: &mut Editor, client: ClientId, direction: &str) -> CmdResult {
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let cursor = ed.selection(client).primary().cursor(text).min(text.len_chars());
    let doc = ed.clients[&client].doc;
    let line = text.char_to_line(cursor);
    ed.spawn_pane(client, direction, doc, Some((line + 1, Some(cursor - text.line_to_char(line) + 1))))?;
    done()
}

pub fn vsplit(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    split(ed, client, "right")
}

pub fn hsplit(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    split(ed, client, "below")
}

pub fn focus_pane(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let direction = args.str("direction").filter(|direction| matches!(*direction, "left" | "right" | "up" | "down"));
    let direction = direction.ok_or("focus_pane needs a direction: left, right, up, or down")?.to_string();
    if ed.clients[&client].host == "none" {
        return Err("this pane is not inside Rex or tmux, so it has no neighbors".to_string());
    }
    ed.outbox.push(Outgoing::Send(client, ServerMsg::HostFocus { direction }));
    done()
}

// Scripting.

pub fn pipe(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let Some(command) = args.str("command") else {
        ed.open_prompt(client, PromptKind::Pipe);
        return done();
    };
    let rope = ed.rope(client);
    let mut changes = Vec::new();
    for range in ed.selection(client).ranges() {
        let input = rope.slice(range.from()..range.to()).to_string();
        let mut output = ed.shell(client, command, Some(input.clone()))?;
        // Most commands end their output with a line break the input lacked.
        if !input.ends_with('\n') && output.ends_with('\n') {
            output.pop();
            if output.ends_with('\r') {
                output.pop();
            }
        }
        changes.push(Change::new(range.from(), range.to(), output));
    }
    ed.apply(client, ChangeSet::new(changes), None)?;
    done()
}

pub fn shell(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let command = args.str("command").ok_or("shell needs a command")?;
    let output = ed.shell(client, command, None)?;
    let printed = output.trim_end();
    match printed.lines().count() {
        0 => ed.message(client, format!("`{command}` printed nothing")),
        1 => ed.message(client, printed),
        _ => {
            let doc = ed.add_doc(&format!("[sh] {command}"), &output, DocKind::Scratch, true);
            ed.show(client, doc);
        }
    }
    Ok(json!({ "output": output }))
}

pub fn spawn(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let command = args.str("command").ok_or("spawn needs a command")?.to_string();
    ed.outbox.push(Outgoing::Background { client, command });
    done()
}

pub fn echo(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    ed.message(client, args.str("text").unwrap_or(""));
    done()
}

pub fn bind(ed: &mut Editor, _client: ClientId, args: &Args) -> CmdResult {
    let usage = "usage: bind MODE \"KEYS\" COMMAND [ARGUMENTS]";
    let mode = args.str("mode").and_then(parse_mode).ok_or(usage)?;
    let keys: Vec<String> = args.str("keys").ok_or(usage)?.split_whitespace().map(str::to_string).collect();
    let name = args.str("command").ok_or(usage)?;
    let spec = find(name).ok_or_else(|| format!("unknown command: {name}"))?;
    let bound = match args.0.get("args") {
        Some(Value::String(line)) => parse_line_args(spec, line)?,
        Some(object @ Value::Object(_)) => object.clone(),
        _ => json!({}),
    };
    ed.keymap.bind(mode, &keys, Binding { command: spec.name.to_string(), args: bound });
    done()
}

pub fn theme(ed: &mut Editor, _client: ClientId, args: &Args) -> CmdResult {
    ed.light = match args.str("name") {
        Some("light") => true,
        Some("dark") => false,
        _ => return Err("theme takes dark or light".to_string()),
    };
    done()
}

pub fn picker_host(ed: &mut Editor, _client: ClientId, args: &Args) -> CmdResult {
    ed.host_pickers = match args.str("host") {
        Some("auto") => true,
        Some("editor") => false,
        _ => return Err("picker_host takes auto or editor".to_string()),
    };
    done()
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let (b0, b1, b2) = (chunk[0], chunk.get(1).copied(), chunk.get(2).copied());
        let bits = u32::from(b0) << 16 | u32::from(b1.unwrap_or(0)) << 8 | u32::from(b2.unwrap_or(0));
        let digit = |shift: u32| TABLE[(bits >> shift) as usize & 63] as char;
        out.push(digit(18));
        out.push(digit(12));
        out.push(if b1.is_some() { digit(6) } else { '=' });
        out.push(if b2.is_some() { digit(0) } else { '=' });
    }
    out
}

/// Copies the selections with the OSC 52 escape sequence, which asks the
/// pane's terminal to set the system clipboard.
pub fn yank_to_clipboard(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let rope = ed.rope(client);
    let texts: Vec<String> =
        ed.selection(client).ranges().iter().map(|range| rope.slice(range.from()..range.to()).to_string()).collect();
    let data = format!("\x1b]52;c;{}\x07", base64(texts.join("\n").as_bytes()));
    ed.outbox.push(Outgoing::Send(client, ServerMsg::Frame { data }));
    ed.message(
        client,
        format!("sent {} selection{} to the clipboard", texts.len(), if texts.len() == 1 { "" } else { "s" }),
    );
    done()
}

#[cfg(test)]
mod tests {
    use super::*;
    use the_editor_core::Rope;

    #[test]
    fn base64_pads_short_groups() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn diff_lines_map_to_the_new_file() {
        let patch = "\
diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -10,4 +10,4 @@ fn main() {
 context
-removed
+added one
+added two
 context
--- not a header: a removed line that starts with two dashes
@@ -40 +41,2 @@
 last
+tail
";
        let rope = Rope::from_str(patch);
        let text = rope.slice(..);
        let at = |line: usize| diff_target(text, line);
        let file = |line: usize| Some(("src/a.rs".to_string(), line));
        assert_eq!(at(0), None);
        assert_eq!(at(3), file(1));
        assert_eq!(at(4), file(10));
        assert_eq!(at(5), file(10));
        // The removed line maps to the line that replaced it.
        assert_eq!(at(6), file(11));
        assert_eq!(at(7), file(11));
        assert_eq!(at(8), file(12));
        assert_eq!(at(9), file(13));
        // Inside a hunk, a line of dashes is a removed line, not a file header.
        assert_eq!(at(10), file(14));
        assert_eq!(at(12), file(41));
        assert_eq!(at(13), file(42));
    }
}
