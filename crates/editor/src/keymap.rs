//! Key sequences mapped to commands, per mode.
//!
//! A key is an opaque token such as `h`, `G`, `ctrl+w`, `alt+;`, `space`, or
//! `esc`. A binding is a sequence of keys that runs one command with fixed
//! arguments. Select mode falls back to the normal-mode bindings.

use serde_json::Value;

use crate::editor::Mode;

#[derive(Clone, Debug)]
pub struct Binding {
    pub command: String,
    pub args: Value,
}

enum Node {
    Leaf(Binding),
    Branch(Vec<(String, Node)>),
}

pub enum Lookup<'a> {
    /// No binding starts with these keys.
    None,
    /// The keys are a prefix of at least one binding.
    Pending,
    Found(&'a Binding),
}

pub struct Keymap {
    normal: Node,
    insert: Node,
    select: Node,
}

/// The default bindings: mode, keys, command, and arguments as JSON.
const DEFAULTS: &[(&str, &str, &str, &str)] = &[
    // Movement.
    ("normal", "h", "move_char_left", ""),
    ("normal", "left", "move_char_left", ""),
    ("normal", "l", "move_char_right", ""),
    ("normal", "right", "move_char_right", ""),
    ("normal", "j", "move_line_down", ""),
    ("normal", "down", "move_line_down", ""),
    ("normal", "k", "move_line_up", ""),
    ("normal", "up", "move_line_up", ""),
    ("normal", "w", "move_next_word_start", ""),
    ("normal", "b", "move_prev_word_start", ""),
    ("normal", "e", "move_next_word_end", ""),
    ("normal", "W", "move_next_word_start", r#"{"long":true}"#),
    ("normal", "B", "move_prev_word_start", r#"{"long":true}"#),
    ("normal", "E", "move_next_word_end", r#"{"long":true}"#),
    ("normal", "f", "find_char", r#"{"direction":"forward","inclusive":true}"#),
    ("normal", "t", "find_char", r#"{"direction":"forward","inclusive":false}"#),
    ("normal", "F", "find_char", r#"{"direction":"backward","inclusive":true}"#),
    ("normal", "T", "find_char", r#"{"direction":"backward","inclusive":false}"#),
    ("normal", "home", "goto_line_start", ""),
    ("normal", "end", "goto_line_end", ""),
    ("normal", "G", "goto_line", ""),
    ("normal", "g g", "goto_file_start", ""),
    ("normal", "g e", "goto_file_end", ""),
    ("normal", "g h", "goto_line_start", ""),
    ("normal", "g l", "goto_line_end", ""),
    ("normal", "g s", "goto_first_nonblank", ""),
    ("normal", "g a", "goto_last_accessed_file", ""),
    ("normal", "g n", "buffer_next", ""),
    ("normal", "g p", "buffer_previous", ""),
    ("normal", "g f", "goto_file", ""),
    ("normal", "ctrl+d", "half_page_down", ""),
    ("normal", "ctrl+u", "half_page_up", ""),
    ("normal", "ctrl+f", "page_down", ""),
    ("normal", "pagedown", "page_down", ""),
    ("normal", "ctrl+b", "page_up", ""),
    ("normal", "pageup", "page_up", ""),
    ("normal", "ctrl+e", "scroll_down", ""),
    ("normal", "ctrl+y", "scroll_up", ""),
    ("normal", "z z", "align_view_center", ""),
    ("normal", "z t", "align_view_top", ""),
    ("normal", "z b", "align_view_bottom", ""),
    // Changes.
    ("normal", "i", "insert_mode", ""),
    ("normal", "a", "append_mode", ""),
    ("normal", "I", "insert_at_line_start", ""),
    ("normal", "A", "append_at_line_end", ""),
    ("normal", "o", "open_below", ""),
    ("normal", "O", "open_above", ""),
    ("normal", "d", "delete_selection", ""),
    ("normal", "alt+d", "delete_selection", r#"{"yank":false}"#),
    ("normal", "c", "change_selection", ""),
    ("normal", "alt+c", "change_selection", r#"{"yank":false}"#),
    ("normal", "y", "yank", ""),
    ("normal", "p", "paste_after", ""),
    ("normal", "P", "paste_before", ""),
    ("normal", "R", "replace_with_yanked", ""),
    ("normal", "r", "replace", ""),
    ("normal", "u", "undo", ""),
    ("normal", "U", "redo", ""),
    ("normal", ">", "indent", ""),
    ("normal", "<", "unindent", ""),
    ("normal", "J", "join_selections", ""),
    ("normal", "~", "switch_case", ""),
    ("normal", "`", "to_lowercase", ""),
    ("normal", "alt+`", "to_uppercase", ""),
    ("normal", "ctrl+c", "toggle_comments", ""),
    ("normal", "|", "pipe", ""),
    // Selections.
    ("normal", "x", "extend_line_below", ""),
    ("normal", "X", "extend_to_line_bounds", ""),
    ("normal", "%", "select_all", ""),
    ("normal", ";", "collapse_selection", ""),
    ("normal", "alt+;", "flip_selections", ""),
    ("normal", ",", "keep_primary_selection", ""),
    ("normal", "C", "copy_selection_on_next_line", ""),
    ("normal", "alt+C", "copy_selection_on_prev_line", ""),
    ("normal", ")", "rotate_selections_forward", ""),
    ("normal", "(", "rotate_selections_backward", ""),
    ("normal", "s", "select_regex", ""),
    ("normal", "alt+s", "split_selection_on_newline", ""),
    ("normal", "_", "trim_selections", ""),
    ("normal", "m m", "match_bracket", ""),
    ("normal", "m i", "select_textobject", r#"{"around":false}"#),
    ("normal", "m a", "select_textobject", r#"{"around":true}"#),
    ("normal", "v", "select_mode", ""),
    ("normal", "esc", "normal_mode", ""),
    // Search.
    ("normal", "/", "search", ""),
    ("normal", "?", "rsearch", ""),
    ("normal", "n", "search_next", ""),
    ("normal", "N", "search_prev", ""),
    ("normal", "*", "search_selection", ""),
    // Prompts and pickers.
    ("normal", ":", "command_mode", ""),
    ("normal", "space f", "file_picker", ""),
    ("normal", "space b", "buffer_picker", ""),
    ("normal", "space ?", "command_palette", ""),
    ("normal", "space /", "global_search", ""),
    ("normal", "space y", "yank_to_clipboard", ""),
    ("normal", "space d", "diff", ""),
    // Panes. The terminal multiplexer owns the layout.
    ("normal", "ctrl+w v", "vsplit", ""),
    ("normal", "ctrl+w s", "hsplit", ""),
    ("normal", "ctrl+w h", "focus_pane", r#"{"direction":"left"}"#),
    ("normal", "ctrl+w j", "focus_pane", r#"{"direction":"down"}"#),
    ("normal", "ctrl+w k", "focus_pane", r#"{"direction":"up"}"#),
    ("normal", "ctrl+w l", "focus_pane", r#"{"direction":"right"}"#),
    ("normal", "ctrl+w q", "quit", ""),
    ("normal", "space w v", "vsplit", ""),
    ("normal", "space w s", "hsplit", ""),
    ("normal", "space w q", "quit", ""),
    // Select mode keeps the normal bindings and extends with motions.
    ("select", "esc", "normal_mode", ""),
    ("select", "v", "normal_mode", ""),
    // Insert mode. Keys without a binding type themselves.
    ("insert", "esc", "normal_mode", ""),
    ("insert", "enter", "insert_newline", ""),
    ("insert", "tab", "insert_tab", ""),
    ("insert", "backspace", "delete_char_backward", ""),
    ("insert", "delete", "delete_char_forward", ""),
    ("insert", "ctrl+w", "delete_word_backward", ""),
    ("insert", "ctrl+u", "kill_to_line_start", ""),
    ("insert", "left", "move_char_left", ""),
    ("insert", "right", "move_char_right", ""),
    ("insert", "up", "move_line_up", ""),
    ("insert", "down", "move_line_down", ""),
    ("insert", "home", "goto_line_start", ""),
    ("insert", "end", "goto_line_end", ""),
    ("insert", "pageup", "page_up", ""),
    ("insert", "pagedown", "page_down", ""),
];

/// What a key prefix is for, shown in the key hint popup.
fn prefix_label(key: &str) -> &'static str {
    match key {
        "g" => "goto",
        "z" => "view",
        "m" => "match",
        "space" => "space",
        "ctrl+w" | "w" => "window",
        _ => "more",
    }
}

pub fn parse_mode(name: &str) -> Option<Mode> {
    match name {
        "normal" | "nor" | "n" => Some(Mode::Normal),
        "insert" | "ins" | "i" => Some(Mode::Insert),
        "select" | "sel" | "s" => Some(Mode::Select),
        _ => None,
    }
}

impl Default for Keymap {
    fn default() -> Self {
        let mut keymap = Self {
            normal: Node::Branch(Vec::new()),
            insert: Node::Branch(Vec::new()),
            select: Node::Branch(Vec::new()),
        };
        for (mode, keys, command, args) in DEFAULTS {
            let args = if args.is_empty() {
                Value::Object(Default::default())
            } else {
                serde_json::from_str(args).expect("default binding arguments are valid JSON")
            };
            let mode = parse_mode(mode).expect("default binding modes are valid");
            let keys: Vec<String> = keys.split(' ').map(str::to_string).collect();
            keymap.bind(mode, &keys, Binding { command: command.to_string(), args });
        }
        keymap
    }
}

impl Keymap {
    fn root(&self, mode: Mode) -> &Node {
        match mode {
            Mode::Normal => &self.normal,
            Mode::Insert => &self.insert,
            Mode::Select => &self.select,
        }
    }

    /// Binds a key sequence, replacing whatever it or its prefixes ran.
    pub fn bind(&mut self, mode: Mode, keys: &[String], binding: Binding) {
        let mut node = match mode {
            Mode::Normal => &mut self.normal,
            Mode::Insert => &mut self.insert,
            Mode::Select => &mut self.select,
        };
        for (index, key) in keys.iter().enumerate() {
            if matches!(node, Node::Leaf(_)) {
                *node = Node::Branch(Vec::new());
            }
            let Node::Branch(children) = node else { unreachable!("leaves were replaced above") };
            let position = match children.iter().position(|(name, _)| name == key) {
                Some(position) => position,
                None => {
                    children.push((key.clone(), Node::Branch(Vec::new())));
                    children.len() - 1
                }
            };
            node = &mut children[position].1;
            if index == keys.len() - 1 {
                *node = Node::Leaf(binding);
                return;
            }
        }
    }

    fn find<'a>(root: &'a Node, keys: &[String]) -> Option<&'a Node> {
        let mut node = root;
        for key in keys {
            let Node::Branch(children) = node else { return None };
            node = &children.iter().find(|(name, _)| name == key)?.1;
        }
        Some(node)
    }

    pub fn lookup(&self, mode: Mode, keys: &[String]) -> Lookup<'_> {
        let found = Self::find(self.root(mode), keys)
            .or_else(|| if mode == Mode::Select { Self::find(&self.normal, keys) } else { None });
        match found {
            Some(Node::Leaf(binding)) => Lookup::Found(binding),
            Some(Node::Branch(children)) if !children.is_empty() => Lookup::Pending,
            _ => Lookup::None,
        }
    }

    /// The keys that can follow `keys`, each with the command it runs or a
    /// label for a further prefix.
    pub fn children(&self, mode: Mode, keys: &[String]) -> Vec<(String, String)> {
        let root = if mode == Mode::Select { &self.normal } else { self.root(mode) };
        let Some(Node::Branch(children)) = Self::find(root, keys) else { return Vec::new() };
        children
            .iter()
            .map(|(key, node)| {
                let label = match node {
                    Node::Leaf(binding) => binding.command.clone(),
                    Node::Branch(_) => format!("+{}", prefix_label(key)),
                };
                (key.clone(), label)
            })
            .collect()
    }

    /// Every binding as mode, key sequence, and what it runs.
    pub fn bindings(&self) -> Vec<(Mode, String, &Binding)> {
        fn walk<'a>(mode: Mode, node: &'a Node, prefix: &mut Vec<String>, out: &mut Vec<(Mode, String, &'a Binding)>) {
            match node {
                Node::Leaf(binding) => out.push((mode, prefix.join(" "), binding)),
                Node::Branch(children) => {
                    for (key, child) in children {
                        prefix.push(key.clone());
                        walk(mode, child, prefix, out);
                        prefix.pop();
                    }
                }
            }
        }
        let mut out = Vec::new();
        for mode in [Mode::Normal, Mode::Select, Mode::Insert] {
            walk(mode, self.root(mode), &mut Vec::new(), &mut out);
        }
        out
    }
}
