//! The command registry. Keys, the `:` line, pickers, the config file, and
//! the CLI all run the same commands by name with JSON arguments.

mod app;
mod edit;
mod motion;

use serde_json::{Map, Value, json};
use the_editor_core::{Range, RopeSlice};

use crate::editor::{ClientId, Editor};

pub type CmdResult = Result<Value, String>;
pub type Handler = fn(&mut Editor, ClientId, &Args) -> CmdResult;

pub struct Spec {
    pub name: &'static str,
    /// Short names for the `:` line, such as `w` for `write`.
    pub aliases: &'static [&'static str],
    pub doc: &'static str,
    /// Argument names in the order the `:` line gives them. The last one
    /// takes the rest of the line.
    pub params: &'static [&'static str],
    /// A cursor motion: in select mode it extends the selection.
    pub motion: bool,
    /// Takes its `char` argument from the next key when bound to a key.
    pub needs_char: bool,
    /// Works without a pane, so the config file and scripts can run it.
    pub global: bool,
    pub run: Handler,
}

const fn cmd(name: &'static str, doc: &'static str, run: Handler) -> Spec {
    Spec { name, aliases: &[], doc, params: &[], motion: false, needs_char: false, global: false, run }
}

impl Spec {
    const fn alias(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    const fn params(mut self, params: &'static [&'static str]) -> Self {
        self.params = params;
        self
    }

    const fn motion(mut self) -> Self {
        self.motion = true;
        self
    }

    const fn char(mut self) -> Self {
        self.needs_char = true;
        self
    }

    const fn global(mut self) -> Self {
        self.global = true;
        self
    }
}

pub static COMMANDS: &[Spec] = &[
    // Movement.
    cmd("move_char_left", "Move left", motion::move_char_left).motion(),
    cmd("move_char_right", "Move right", motion::move_char_right).motion(),
    cmd("move_line_up", "Move up", motion::move_line_up).motion(),
    cmd("move_line_down", "Move down", motion::move_line_down).motion(),
    cmd("move_next_word_start", "Select to the start of the next word", motion::move_next_word_start).motion(),
    cmd("move_prev_word_start", "Select to the start of the previous word", motion::move_prev_word_start).motion(),
    cmd("move_next_word_end", "Select to the end of the next word", motion::move_next_word_end).motion(),
    cmd("find_char", "Select to the next occurrence of a char", motion::find_char).motion().char(),
    cmd("goto_line_start", "Go to the start of the line", motion::goto_line_start).motion(),
    cmd("goto_line_end", "Go to the end of the line", motion::goto_line_end).motion(),
    cmd("goto_first_nonblank", "Go to the first non-blank char of the line", motion::goto_first_nonblank).motion(),
    cmd("goto_file_start", "Go to the first line, or to line COUNT", motion::goto_file_start).motion(),
    cmd("goto_file_end", "Go to the last line", motion::goto_file_end).motion(),
    cmd("goto_line", "Go to a line, or to the last line", motion::goto_line)
        .alias(&["goto", "g"])
        .params(&["line", "col"])
        .motion(),
    cmd("half_page_down", "Move half a page down", motion::half_page_down).motion(),
    cmd("half_page_up", "Move half a page up", motion::half_page_up).motion(),
    cmd("page_down", "Move a page down", motion::page_down).motion(),
    cmd("page_up", "Move a page up", motion::page_up).motion(),
    cmd("scroll_down", "Scroll the view down a line", motion::scroll_down),
    cmd("scroll_up", "Scroll the view up a line", motion::scroll_up),
    cmd("align_view_center", "Center the cursor line in the view", motion::align_view_center),
    cmd("align_view_top", "Put the cursor line at the top of the view", motion::align_view_top),
    cmd("align_view_bottom", "Put the cursor line at the bottom of the view", motion::align_view_bottom),
    cmd("match_bracket", "Go to the matching bracket", motion::match_bracket).motion(),
    // Selections.
    cmd("collapse_selection", "Collapse each selection to its cursor", motion::collapse_selection),
    cmd("flip_selections", "Swap each selection's cursor and anchor", motion::flip_selections),
    cmd("keep_primary_selection", "Drop every selection but the primary", motion::keep_primary_selection),
    cmd("select_all", "Select the whole buffer", motion::select_all),
    cmd("extend_line_below", "Select the line, then the next lines", motion::extend_line_below),
    cmd("extend_to_line_bounds", "Grow each selection to whole lines", motion::extend_to_line_bounds),
    cmd("copy_selection_on_next_line", "Add a selection on the line below", motion::copy_selection_on_next_line),
    cmd("copy_selection_on_prev_line", "Add a selection on the line above", motion::copy_selection_on_prev_line),
    cmd("rotate_selections_forward", "Make the next selection primary", motion::rotate_selections_forward),
    cmd("rotate_selections_backward", "Make the previous selection primary", motion::rotate_selections_backward),
    cmd("split_selection_on_newline", "Split selections into one per line", motion::split_selection_on_newline),
    cmd("trim_selections", "Trim blanks from the ends of selections", motion::trim_selections),
    cmd("select_textobject", "Select a word (w, W) or a pair such as ( or \"", motion::select_textobject)
        .params(&["char", "around"])
        .char(),
    cmd("select_mode", "Enter select mode: motions extend selections", motion::select_mode),
    cmd("normal_mode", "Return to normal mode", motion::normal_mode),
    // Changes.
    cmd("insert_mode", "Insert before the selection", edit::insert_mode),
    cmd("append_mode", "Insert after the selection", edit::append_mode),
    cmd("insert_at_line_start", "Insert at the start of the line", edit::insert_at_line_start),
    cmd("append_at_line_end", "Insert at the end of the line", edit::append_at_line_end),
    cmd("open_below", "Open a line below and insert", edit::open_below),
    cmd("open_above", "Open a line above and insert", edit::open_above),
    cmd("delete_selection", "Delete the selections", edit::delete_selection),
    cmd("change_selection", "Delete the selections and insert", edit::change_selection),
    cmd("yank", "Copy the selections", edit::yank),
    cmd("paste_after", "Paste after the selections", edit::paste_after),
    cmd("paste_before", "Paste before the selections", edit::paste_before),
    cmd("replace_with_yanked", "Replace the selections with the copied text", edit::replace_with_yanked),
    cmd("replace", "Replace every selected char with a char", edit::replace).params(&["char"]).char(),
    cmd("undo", "Undo the last change", edit::undo).alias(&["u"]),
    cmd("redo", "Redo the last undone change", edit::redo),
    cmd("indent", "Indent the selected lines", edit::indent),
    cmd("unindent", "Unindent the selected lines", edit::unindent),
    cmd("join_selections", "Join the selected lines", edit::join_selections),
    cmd("switch_case", "Switch the case of the selections", edit::switch_case),
    cmd("to_lowercase", "Make the selections lowercase", edit::to_lowercase),
    cmd("to_uppercase", "Make the selections uppercase", edit::to_uppercase),
    cmd("toggle_comments", "Comment or uncomment the selected lines", edit::toggle_comments),
    cmd("insert_text", "Insert text at each cursor", edit::insert_text).params(&["text"]),
    cmd("insert_newline", "Insert a line break, keeping the indentation", edit::insert_newline),
    cmd("insert_tab", "Insert one level of indentation", edit::insert_tab),
    cmd("delete_char_backward", "Delete the char before the cursor", edit::delete_char_backward),
    cmd("delete_char_forward", "Delete the char at the cursor", edit::delete_char_forward),
    cmd("delete_word_backward", "Delete the word before the cursor", edit::delete_word_backward),
    cmd("kill_to_line_start", "Delete from the cursor to the start of the line", edit::kill_to_line_start),
    // Files and buffers.
    cmd("open", "Open a file", app::open).alias(&["o", "e", "edit"]).params(&["path"]),
    cmd("write", "Save the buffer, optionally to another path", app::write).alias(&["w"]).params(&["path"]),
    cmd("write_quit", "Save the buffer and close the pane", app::write_quit).alias(&["wq", "x"]).params(&["path"]),
    cmd("quit", "Close the pane", app::quit).alias(&["q"]),
    cmd("quit_all", "Close every pane and stop the server", app::quit_all).alias(&["qa"]).global(),
    cmd("new", "Open an empty buffer", app::new).alias(&["n"]),
    cmd("reload", "Read the buffer's file again", app::reload),
    cmd("buffer", "Show a buffer by its number", app::buffer).alias(&["b"]).params(&["id"]),
    cmd("buffer_next", "Show the next buffer", app::buffer_next).alias(&["bn"]),
    cmd("buffer_previous", "Show the previous buffer", app::buffer_previous).alias(&["bp"]),
    cmd("buffer_close", "Close the buffer", app::buffer_close).alias(&["bc", "bd"]),
    cmd("goto_last_accessed_file", "Show the buffer shown before this one", app::goto_last_accessed_file),
    cmd("goto_file", "Open the path under the cursor, or a diff line's source", app::goto_file),
    cmd("diff", "Show `git diff` in a buffer; arguments go to git", app::diff).params(&["args"]),
    // Prompts, search, and pickers.
    cmd("command_mode", "Type a command", app::command_mode),
    cmd("search", "Search forward for a regex", app::search).params(&["pattern"]),
    cmd("rsearch", "Search backward for a regex", app::rsearch).params(&["pattern"]),
    cmd("search_next", "Select the next search match", app::search_next).motion(),
    cmd("search_prev", "Select the previous search match", app::search_prev).motion(),
    cmd("search_selection", "Search for the primary selection's text", app::search_selection),
    cmd("select_regex", "Select the regex matches inside the selections", app::select_regex).params(&["pattern"]),
    cmd("file_picker", "Pick a file to open", app::file_picker),
    cmd("buffer_picker", "Pick a buffer to show", app::buffer_picker),
    cmd("command_palette", "Pick a command to run", app::command_palette),
    cmd("global_search", "Search every file for a regex", app::global_search).params(&["pattern"]),
    // Panes.
    cmd("vsplit", "Show this buffer in a new pane to the right", app::vsplit).alias(&["vs"]),
    cmd("hsplit", "Show this buffer in a new pane below", app::hsplit).alias(&["sp", "hs"]),
    cmd("focus_pane", "Focus the pane to the left, right, up, or down", app::focus_pane).params(&["direction"]),
    // Scripting.
    cmd("pipe", "Replace each selection with a shell command's output for it", app::pipe).params(&["command"]),
    cmd("shell", "Run a shell command and show what it prints", app::shell).alias(&["sh"]).params(&["command"]),
    cmd("spawn", "Run a shell command in the background; it may call the-editor", app::spawn)
        .alias(&["bg"])
        .params(&["command"]),
    cmd("echo", "Show a message", app::echo).params(&["text"]),
    cmd("bind", "Bind keys to a command: bind MODE \"KEYS\" COMMAND [ARGS]", app::bind)
        .params(&["mode", "keys", "command", "args"])
        .global(),
    cmd("yank_to_clipboard", "Copy the selections to the system clipboard", app::yank_to_clipboard),
    cmd("theme", "Use colors for a dark or a light terminal", app::theme).params(&["name"]).global(),
    cmd("picker_host", "Show pickers in Rex when the pane is in Rex (auto), or always in the editor", app::picker_host)
        .params(&["host"])
        .global(),
];

/// Finds a command by its name or one of its aliases.
pub fn find(name: &str) -> Option<&'static Spec> {
    COMMANDS.iter().find(|spec| spec.name == name || spec.aliases.contains(&name))
}

/// A command's arguments: a JSON object read leniently, so that `"3"` from
/// a command line and `3` from a key binding both count as a number.
pub struct Args<'a>(pub &'a Value);

impl Args<'_> {
    pub fn str(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.as_str().filter(|text| !text.is_empty())
    }

    pub fn usize(&self, key: &str) -> Option<usize> {
        match self.0.get(key)? {
            Value::Number(number) => number.as_u64().map(|number| number as usize),
            Value::String(text) => text.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn bool(&self, key: &str) -> Option<bool> {
        match self.0.get(key)? {
            Value::Bool(flag) => Some(*flag),
            Value::String(text) => match text.as_str() {
                "true" | "yes" | "1" => Some(true),
                "false" | "no" | "0" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn flag(&self, key: &str) -> bool {
        self.bool(key).unwrap_or(false)
    }

    pub fn count(&self) -> usize {
        self.usize("count").unwrap_or(1).max(1)
    }

    pub fn extend(&self) -> bool {
        self.flag("extend")
    }

    pub fn char(&self) -> Result<char, String> {
        self.0
            .get("char")
            .and_then(Value::as_str)
            .and_then(|text| text.chars().next())
            .ok_or_else(|| "this command needs a char argument".to_string())
    }
}

/// Takes one word off the front of `input`. A word in quotes can hold
/// spaces. Returns the word and what follows it.
fn next_token(input: &str) -> (String, &str) {
    let input = input.trim_start();
    for quote in ['"', '\''] {
        if let Some(rest) = input.strip_prefix(quote)
            && let Some(end) = rest.find(quote)
        {
            return (rest[..end].to_string(), &rest[end + 1..]);
        }
    }
    let end = input.find(char::is_whitespace).unwrap_or(input.len());
    (input[..end].to_string(), &input[end..])
}

/// Turns the text after a command's name into its arguments: a JSON object
/// as written, or words assigned to the command's parameters in order.
pub fn parse_line_args(spec: &Spec, rest: &str) -> Result<Value, String> {
    let rest = rest.trim();
    if rest.starts_with('{') {
        return match serde_json::from_str::<Value>(rest) {
            Ok(value) if value.is_object() => Ok(value),
            Ok(_) => Err("arguments must be a JSON object".to_string()),
            Err(error) => Err(format!("invalid JSON arguments: {error}")),
        };
    }
    let mut args = Map::new();
    if rest.is_empty() {
        return Ok(Value::Object(args));
    }
    if spec.params.is_empty() {
        return Err(format!("{} takes no arguments", spec.name));
    }
    let mut remaining = rest;
    for (index, param) in spec.params.iter().enumerate() {
        remaining = remaining.trim_start();
        if remaining.is_empty() {
            break;
        }
        let value = if index == spec.params.len() - 1 {
            let (token, after) = next_token(remaining);
            // One quoted word is unquoted; anything longer is taken whole.
            let whole = if after.trim().is_empty() { token } else { remaining.to_string() };
            remaining = "";
            whole
        } else {
            let (token, after) = next_token(remaining);
            remaining = after;
            token
        };
        args.insert(param.to_string(), json!(value));
    }
    Ok(Value::Object(args))
}

fn done() -> CmdResult {
    Ok(Value::Null)
}

/// Moves every range of a pane's selection with `f`.
fn motion(ed: &mut Editor, client: ClientId, mut f: impl FnMut(RopeSlice, Range) -> Range) -> CmdResult {
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let selection = ed.selection(client).transform(|range| f(text, range));
    ed.set_selection(client, selection);
    done()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_and_aliases_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for spec in COMMANDS {
            assert!(seen.insert(spec.name), "duplicate command name {}", spec.name);
            for alias in spec.aliases {
                assert!(seen.insert(*alias), "duplicate alias {alias}");
            }
        }
    }

    #[test]
    fn default_bindings_name_real_commands() {
        for (_, keys, binding) in crate::keymap::Keymap::default().bindings() {
            assert!(find(&binding.command).is_some(), "{keys} runs unknown command {}", binding.command);
        }
    }

    #[test]
    fn line_arguments_fill_parameters_in_order() {
        let bind = find("bind").unwrap();
        let args = parse_line_args(bind, r#"normal "space g" shell git status --short"#).unwrap();
        assert_eq!(
            args,
            json!({ "mode": "normal", "keys": "space g", "command": "shell", "args": "git status --short" })
        );

        let write = find("w").unwrap();
        assert_eq!(parse_line_args(write, "").unwrap(), json!({}));
        assert_eq!(parse_line_args(write, "'my file.txt'").unwrap(), json!({ "path": "my file.txt" }));
        assert_eq!(parse_line_args(write, r#"{"path":"a b"}"#).unwrap(), json!({ "path": "a b" }));
        assert!(parse_line_args(find("undo").unwrap(), "now").is_err());
    }
}
