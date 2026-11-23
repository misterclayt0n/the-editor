//! The prompt on the bottom line and the picker: their state and their keys.

use std::path::Path;

use serde_json::{Value, json};
use the_editor_core::fuzzy::fuzzy_match;
use the_editor_core::search;
use the_editor_core::{Range, Selection};

use crate::commands;
use crate::editor::{ClientId, Editor, Outgoing, key_char};
use crate::protocol::{HostItem, ServerMsg};

/// The most items Rex's picker lists.
const HOST_ITEMS: usize = 2_000;
/// The most bytes of item text sent to Rex, which refuses a request over
/// 1 MiB. This leaves room for the JSON around the text.
const HOST_BYTES: usize = 600 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    Command,
    Search { backward: bool },
    SelectRegex,
    Pipe,
    GlobalSearch,
}

impl PromptKind {
    /// What the bottom line shows before the input.
    pub fn label(self) -> &'static str {
        match self {
            PromptKind::Command => ":",
            PromptKind::Search { backward: false } => "/",
            PromptKind::Search { backward: true } => "?",
            PromptKind::SelectRegex => "select:",
            PromptKind::Pipe => "pipe:",
            PromptKind::GlobalSearch => "search:",
        }
    }

    fn history_key(self) -> &'static str {
        match self {
            PromptKind::Command => "command",
            PromptKind::Search { .. } | PromptKind::SelectRegex | PromptKind::GlobalSearch => "search",
            PromptKind::Pipe => "pipe",
        }
    }
}

pub struct Prompt {
    pub kind: PromptKind,
    pub input: String,
    /// The cursor, as a char index into `input`.
    pub cursor: usize,
    /// The selection when the prompt opened, restored on cancel.
    pub origin: Selection,
    history_at: Option<usize>,
    completions: Vec<String>,
    completion_at: usize,
}

impl Prompt {
    pub fn new(kind: PromptKind, origin: Selection) -> Self {
        Self {
            kind,
            input: String::new(),
            cursor: 0,
            origin,
            history_at: None,
            completions: Vec::new(),
            completion_at: 0,
        }
    }

    fn byte(&self, char_index: usize) -> usize {
        self.input.char_indices().nth(char_index).map_or(self.input.len(), |(byte, _)| byte)
    }

    fn len(&self) -> usize {
        self.input.chars().count()
    }

    fn set(&mut self, text: String) {
        self.input = text;
        self.cursor = self.len();
    }

    fn insert(&mut self, text: &str) {
        let at = self.byte(self.cursor);
        self.input.insert_str(at, text);
        self.cursor += text.chars().count();
    }

    fn remove(&mut self, from: usize, to: usize) {
        let (from_byte, to_byte) = (self.byte(from), self.byte(to));
        self.input.replace_range(from_byte..to_byte, "");
        self.cursor = from;
    }

    fn word_start(&self) -> usize {
        let chars: Vec<char> = self.input.chars().collect();
        let mut at = self.cursor;
        while at > 0 && chars[at - 1].is_whitespace() {
            at -= 1;
        }
        while at > 0 && !chars[at - 1].is_whitespace() {
            at -= 1;
        }
        at
    }
}

#[derive(Clone)]
pub struct PickerItem {
    pub label: String,
    /// Quieter text after the label, such as a matching line.
    pub detail: String,
    /// What choosing the item passes on: command arguments, or the reply.
    pub value: Value,
}

pub enum PickerAction {
    /// Runs this command with the item's value as its arguments. `None`
    /// runs the command named by the value's `command` field.
    Run(Option<String>),
    /// Answers a `pick` request from the CLI with the item's value.
    Reply { conn: u64, id: u64 },
}

pub struct Picker {
    pub title: String,
    pub items: Vec<PickerItem>,
    pub query: String,
    /// Indices of the items that match the query, best first, each with the
    /// char positions in its label that matched.
    pub matches: Vec<(usize, Vec<usize>)>,
    pub selected: usize,
    pub action: PickerAction,
    /// A picture for the items where the pane's multiplexer shows the
    /// picker, by one of Rex's icon names.
    pub icon: Option<&'static str>,
    /// The `HostPick` request that is showing this picker in the pane's
    /// multiplexer. The editor does not draw the picker meanwhile.
    pub host: Option<u64>,
}

impl Picker {
    pub fn new(title: impl Into<String>, items: Vec<PickerItem>, action: PickerAction) -> Self {
        let mut picker = Self {
            title: title.into(),
            items,
            query: String::new(),
            matches: Vec::new(),
            selected: 0,
            action,
            icon: None,
            host: None,
        };
        picker.update();
        picker
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    /// The title and items to give Rex's picker: the first items that fit
    /// its limits, with a title that says so when some are left out.
    fn for_host(&self) -> (String, Vec<HostItem>) {
        let mut bytes = 0;
        let items: Vec<HostItem> = self
            .items
            .iter()
            .take(HOST_ITEMS)
            .take_while(|item| {
                bytes += item.label.len() + item.detail.len();
                bytes <= HOST_BYTES
            })
            .map(|item| HostItem { label: item.label.clone(), detail: item.detail.clone() })
            .collect();
        let title = if items.len() < self.items.len() {
            format!("{} (first {} of {})", self.title, items.len(), self.items.len())
        } else {
            self.title.clone()
        };
        (title, items)
    }

    /// Recomputes the matches after the query changed.
    pub fn update(&mut self) {
        self.selected = 0;
        if self.query.trim().is_empty() {
            self.matches = (0..self.items.len()).map(|index| (index, Vec::new())).collect();
            return;
        }
        // A match in the label ranks above any match that needs the detail.
        let mut scored: Vec<(bool, i64, usize, Vec<usize>)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                if let Some(found) = fuzzy_match(&self.query, &item.label) {
                    return Some((false, found.score, index, found.positions));
                }
                if item.detail.is_empty() {
                    return None;
                }
                let found = fuzzy_match(&self.query, &format!("{} {}", item.label, item.detail))?;
                Some((true, found.score, index, found.positions))
            })
            .collect();
        scored.sort_by_key(|(in_detail, score, index, _)| (*in_detail, -score, *index));
        self.matches = scored.into_iter().map(|(_, _, index, positions)| (index, positions)).collect();
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.matches.is_empty() {
            return;
        }
        let last = self.matches.len() as isize - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
    }

    pub fn current(&self) -> Option<&PickerItem> {
        self.matches.get(self.selected).map(|(index, _)| &self.items[*index])
    }
}

/// Completions for a command line: command names for the first word, then
/// paths. Each candidate is the whole line.
fn complete(input: &str, cwd: &Path) -> Vec<String> {
    let Some((command, rest)) = input.split_once(' ') else {
        let mut names: Vec<String> = commands::COMMANDS
            .iter()
            .map(|spec| spec.name.to_string())
            .filter(|name| name.starts_with(input))
            .collect();
        names.sort();
        return names;
    };
    let partial = rest.rsplit(' ').next().unwrap_or("");
    let head = &rest[..rest.len() - partial.len()];
    let (dir_part, file_part) = match partial.rfind('/') {
        Some(slash) => (&partial[..=slash], &partial[slash + 1..]),
        None => ("", partial),
    };
    let dir = if dir_part.starts_with('/') { Path::new(dir_part).to_path_buf() } else { cwd.join(dir_part) };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !name.starts_with(file_part) || (name.starts_with('.') && !file_part.starts_with('.')) {
                return None;
            }
            let slash = if entry.path().is_dir() { "/" } else { "" };
            Some(format!("{command} {head}{dir_part}{name}{slash}"))
        })
        .collect();
    found.sort();
    found
}

impl Editor {
    pub fn open_prompt(&mut self, client: ClientId, kind: PromptKind) {
        let origin = self.selection(client);
        if let Some(pane) = self.clients.get_mut(&client) {
            pane.prompt = Some(Prompt::new(kind, origin));
        }
    }

    /// Opens a picker in a pane, in place of any it had. A pane inside Rex
    /// asks Rex to show it; `host_picked` takes the answer.
    pub fn open_picker(&mut self, client: ClientId, mut picker: Picker) {
        self.close_picker(client, false, None);
        let Some(pane) = self.clients.get_mut(&client) else { return };
        if self.host_pickers && pane.host == "rex" {
            self.tick += 1;
            picker.host = Some(self.tick);
            let (title, items) = picker.for_host();
            let icon = picker.icon.map(str::to_string);
            self.outbox.push(Outgoing::Send(client, ServerMsg::HostPick { id: self.tick, title, icon, items }));
        }
        pane.picker = Some(picker);
    }

    /// Removes a pane's picker. A pane whose multiplexer is showing it is
    /// told to close it there.
    fn take_picker(&mut self, client: ClientId) -> Option<Picker> {
        let picker = self.clients.get_mut(&client)?.picker.take()?;
        if let Some(id) = picker.host {
            self.outbox.push(Outgoing::Send(client, ServerMsg::HostPickEnd { id }));
        }
        Some(picker)
    }

    /// Takes a pane's answer to `HostPick`: the index of the chosen item,
    /// `None` if the person closed the picker, or why the multiplexer could
    /// not show it. In that last case the editor draws the picker itself.
    pub fn host_picked(&mut self, client: ClientId, id: u64, outcome: Result<Option<usize>, String>) {
        let waiting = self.clients.get_mut(&client).and_then(|pane| pane.picker.as_mut());
        // An answer for a picker that has closed since is of no use.
        let Some(picker) = waiting.filter(|picker| picker.host == Some(id)) else { return };
        picker.host = None;
        match outcome {
            Err(reason) => self.error(client, reason),
            Ok(index) => {
                let Some(picker) = self.take_picker(client) else { return };
                let chosen = index.and_then(|index| picker.items.get(index).cloned());
                self.finish_picker(client, picker.action, chosen, None);
            }
        }
    }

    pub(crate) fn prompt_key(&mut self, client: ClientId, key: &str) {
        let Some(prompt) = self.clients.get_mut(&client).and_then(|pane| pane.prompt.as_mut()) else { return };
        let mut changed = false;
        match key {
            "esc" | "ctrl+c" => return self.close_prompt(client, false),
            "enter" => return self.close_prompt(client, true),
            "backspace" => {
                if prompt.input.is_empty() {
                    return self.close_prompt(client, false);
                }
                if prompt.cursor > 0 {
                    prompt.remove(prompt.cursor - 1, prompt.cursor);
                    changed = true;
                }
            }
            "delete" => {
                if prompt.cursor < prompt.len() {
                    prompt.remove(prompt.cursor, prompt.cursor + 1);
                    changed = true;
                }
            }
            "left" => prompt.cursor = prompt.cursor.saturating_sub(1),
            "right" => prompt.cursor = (prompt.cursor + 1).min(prompt.len()),
            "home" | "ctrl+a" => prompt.cursor = 0,
            "end" | "ctrl+e" => prompt.cursor = prompt.len(),
            "ctrl+w" => {
                prompt.remove(prompt.word_start(), prompt.cursor);
                changed = true;
            }
            "ctrl+u" => {
                prompt.remove(0, prompt.cursor);
                changed = true;
            }
            "up" | "ctrl+p" | "down" | "ctrl+n" => {
                let history = self.prompt_history.get(prompt.kind.history_key()).map(Vec::as_slice).unwrap_or(&[]);
                let older = matches!(key, "up" | "ctrl+p");
                let next = match (prompt.history_at, older) {
                    (None, true) => history.len().checked_sub(1),
                    (None, false) => None,
                    (Some(at), true) => Some(at.saturating_sub(1)),
                    (Some(at), false) => (at + 1 < history.len()).then_some(at + 1),
                };
                prompt.history_at = next;
                prompt.set(next.map(|at| history[at].clone()).unwrap_or_default());
                changed = true;
            }
            "tab" | "shift+tab" => {
                if prompt.kind != PromptKind::Command {
                    return;
                }
                if prompt.completions.is_empty() {
                    prompt.completions = complete(&prompt.input, &self.cwd);
                    prompt.completion_at = 0;
                } else if key == "tab" {
                    prompt.completion_at = (prompt.completion_at + 1) % prompt.completions.len();
                } else {
                    prompt.completion_at =
                        (prompt.completion_at + prompt.completions.len() - 1) % prompt.completions.len();
                }
                if let Some(candidate) = prompt.completions.get(prompt.completion_at).cloned() {
                    prompt.set(candidate);
                }
                return;
            }
            _ => {
                if let Some(ch) = key_char(key) {
                    prompt.insert(ch.encode_utf8(&mut [0; 4]));
                    changed = true;
                }
            }
        }
        prompt.completions.clear();
        if changed {
            self.prompt_changed(client);
        }
    }

    /// Text pasted while a prompt or picker is open goes into its input.
    pub(crate) fn paste_into_overlay(&mut self, client: ClientId, text: &str) -> bool {
        let Some(pane) = self.clients.get_mut(&client) else { return false };
        let line = text.lines().next().unwrap_or("");
        if let Some(picker) = pane.picker.as_mut() {
            if picker.host.is_none() {
                picker.query.push_str(line);
                picker.update();
            }
            return true;
        }
        if let Some(prompt) = pane.prompt.as_mut() {
            prompt.insert(line);
            prompt.completions.clear();
            self.prompt_changed(client);
            return true;
        }
        false
    }

    /// The match a search from `origin` lands on.
    fn search_from(
        &self,
        client: ClientId,
        pattern: &str,
        origin: &Selection,
        backward: bool,
    ) -> Result<Option<(usize, usize)>, String> {
        let regex = search::compile(pattern)?;
        let rope = &self.doc(client).text;
        let primary = origin.primary();
        Ok(if backward {
            search::prev_match(rope, &regex, primary.from(), true)
        } else {
            search::next_match(rope, &regex, primary.to(), true)
        })
    }

    /// Moves the selection to the first match while a search is typed.
    fn prompt_changed(&mut self, client: ClientId) {
        let Some(prompt) = self.clients.get(&client).and_then(|pane| pane.prompt.as_ref()) else { return };
        let PromptKind::Search { backward } = prompt.kind else { return };
        let (pattern, origin) = (prompt.input.clone(), prompt.origin.clone());
        let found = if pattern.is_empty() {
            None
        } else {
            self.search_from(client, &pattern, &origin, backward).ok().flatten()
        };
        let selection = match found {
            Some((from, to)) => Selection::single(from, to),
            None => origin,
        };
        self.set_selection(client, selection);
    }

    fn close_prompt(&mut self, client: ClientId, accept: bool) {
        let Some(prompt) = self.clients.get_mut(&client).and_then(|pane| pane.prompt.take()) else { return };
        let is_search = matches!(prompt.kind, PromptKind::Search { .. });
        if !accept || prompt.input.is_empty() {
            if is_search {
                self.set_selection(client, prompt.origin);
            }
            return;
        }
        let history = self.prompt_history.entry(prompt.kind.history_key()).or_default();
        if history.last() != Some(&prompt.input) {
            history.push(prompt.input.clone());
        }
        let input = prompt.input.as_str();
        let result = match prompt.kind {
            PromptKind::Command => self.run_line(client, input).map(|_| ()),
            PromptKind::Search { backward } => match self.search_from(client, input, &prompt.origin, backward) {
                Ok(Some((from, to))) => {
                    self.search = Some(input.to_string());
                    self.set_selection(client, Selection::single(from, to));
                    Ok(())
                }
                Ok(None) => {
                    self.search = Some(input.to_string());
                    self.set_selection(client, prompt.origin.clone());
                    Err(format!("no match for {input}"))
                }
                Err(error) => {
                    self.set_selection(client, prompt.origin.clone());
                    Err(error)
                }
            },
            PromptKind::SelectRegex => self.select_regex(client, &prompt.origin, input),
            PromptKind::Pipe => self.run(client, "pipe", &json!({ "command": input })).map(|_| ()),
            PromptKind::GlobalSearch => self.run(client, "global_search", &json!({ "pattern": input })).map(|_| ()),
        };
        if let Err(error) = result {
            self.error(client, error);
        }
    }

    /// Replaces each range of `within` with the matches of `pattern` in it.
    pub fn select_regex(&mut self, client: ClientId, within: &Selection, pattern: &str) -> Result<(), String> {
        let regex = search::compile(pattern)?;
        let rope = self.rope(client);
        let ranges: Vec<Range> = within
            .ranges()
            .iter()
            .flat_map(|range| search::matches_in(&rope, &regex, range.from(), range.to()))
            .map(|(from, to)| Range::new(from, to))
            .collect();
        if ranges.is_empty() {
            return Err(format!("no match for {pattern} in the selection"));
        }
        self.set_selection(client, Selection::new(ranges, 0));
        Ok(())
    }

    pub(crate) fn picker_key(&mut self, client: ClientId, key: &str) {
        let Some(picker) = self.clients.get_mut(&client).and_then(|pane| pane.picker.as_mut()) else { return };
        if picker.host.is_some() {
            // Rex's picker has the keyboard. Text that still arrives here was
            // typed before it opened, and becomes the query if Rex turns out
            // unable to show the picker.
            match key {
                "esc" | "ctrl+c" => self.close_picker(client, false, None),
                "backspace" => {
                    picker.query.pop();
                    picker.update();
                }
                _ => {
                    if let Some(ch) = key_char(key) {
                        picker.query.push(ch);
                        picker.update();
                    }
                }
            }
            return;
        }
        match key {
            "esc" | "ctrl+c" => self.close_picker(client, false, None),
            "enter" => self.close_picker(client, true, None),
            "ctrl+v" => self.close_picker(client, true, Some("right")),
            "ctrl+s" => self.close_picker(client, true, Some("below")),
            "up" | "ctrl+p" | "shift+tab" => picker.move_by(-1),
            "down" | "ctrl+n" | "tab" => picker.move_by(1),
            "pageup" => picker.move_by(-10),
            "pagedown" => picker.move_by(10),
            "backspace" => {
                picker.query.pop();
                picker.update();
            }
            "ctrl+u" => {
                picker.query.clear();
                picker.update();
            }
            _ => {
                if let Some(ch) = key_char(key) {
                    picker.query.push(ch);
                    picker.update();
                }
            }
        }
    }

    /// Closes a pane's picker. With `accept`, the selected item's action
    /// runs; `split` opens the chosen file in a new pane instead.
    pub fn close_picker(&mut self, client: ClientId, accept: bool, split: Option<&str>) {
        let Some(picker) = self.take_picker(client) else { return };
        let chosen = if accept { picker.current().cloned() } else { None };
        self.finish_picker(client, picker.action, chosen, split);
    }

    /// Does what a closed picker was for with the item chosen, if any.
    fn finish_picker(
        &mut self,
        client: ClientId,
        action: PickerAction,
        chosen: Option<PickerItem>,
        split: Option<&str>,
    ) {
        match action {
            PickerAction::Reply { conn, id } => {
                let result = Ok(chosen.map_or(Value::Null, |item| item.value));
                self.outbox.push(Outgoing::Respond { conn, id, result });
            }
            PickerAction::Run(command) => {
                let Some(item) = chosen else { return };
                let (name, mut args) = match command {
                    Some(name) => (name, item.value),
                    None => (
                        item.value["command"].as_str().unwrap_or_default().to_string(),
                        item.value.get("args").cloned().unwrap_or_else(|| json!({})),
                    ),
                };
                if let Some(direction) = split
                    && name == "open"
                {
                    args["split"] = json!(direction);
                }
                self.invoke(client, &name, args);
            }
        }
    }

    /// Closes pickers that were waiting to answer a connection that is gone.
    pub fn drop_replies_to(&mut self, conn: u64) {
        let waiting = |pane: &crate::editor::Client| matches!(&pane.picker, Some(Picker { action: PickerAction::Reply { conn: waiting, .. }, .. }) if *waiting == conn);
        let panes: Vec<ClientId> = self.clients.values().filter(|pane| waiting(pane)).map(|pane| pane.id).collect();
        for pane in panes {
            self.take_picker(pane);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_match_in_the_label_ranks_above_a_match_in_the_detail() {
        let item = |label: &str, detail: &str| PickerItem {
            label: label.to_string(),
            detail: detail.to_string(),
            value: json!(label),
        };
        let items = vec![
            item("write_quit", "Save the buffer and close the pane"),
            item("undo", "Undo the last change"),
            item("focus_pane", "Focus the pane to the left"),
        ];
        let mut picker = Picker::new("commands", items, PickerAction::Run(None));
        picker.query = "pane".to_string();
        picker.update();
        let labels: Vec<&str> = picker.matches.iter().map(|(index, _)| picker.items[*index].label.as_str()).collect();
        assert_eq!(labels, ["focus_pane", "write_quit"]);
        // The second match is in the detail, numbered after the label and a space.
        assert_eq!(picker.matches[1].1, [41, 42, 43, 44]);
    }

    #[test]
    fn rex_gets_the_first_items_that_fit_its_limits() {
        let item = |label: String, detail: &str| PickerItem { label, detail: detail.to_string(), value: json!(null) };
        let few = Picker::new("files", (0..3).map(|n| item(format!("f{n}"), "")).collect(), PickerAction::Run(None));
        let (title, items) = few.for_host();
        assert_eq!((title.as_str(), items.len()), ("files", 3));

        let many =
            Picker::new("files", (0..2_001).map(|n| item(format!("f{n}"), "")).collect(), PickerAction::Run(None));
        let (title, items) = many.for_host();
        assert_eq!(title, "files (first 2000 of 2001)");
        assert_eq!(items.last().map(|item| item.label.as_str()), Some("f1999"));

        // 1,500 items of 500 bytes are more text than one request to Rex holds.
        let long = "x".repeat(498);
        let large =
            Picker::new("search", (0..1_500).map(|_| item("ab".to_string(), &long)).collect(), PickerAction::Run(None));
        let (title, items) = large.for_host();
        assert_eq!(items.len(), 600 * 1024 / 500);
        assert_eq!(title, "search (first 1228 of 1500)");
    }
}
