# the-editor

A modal terminal editor built as one local server, a thin terminal pane per
view, and a CLI that can run every command. The editor keeps no window layout:
it asks the terminal multiplexer it runs in (Rex or tmux) to split and focus
panes.

```txt
cargo build --release
cargo test
target/release/the-editor src/main.rs
```

## Parts

- `crates/core` (`the-editor-core`): text, selections, changes, undo history,
  motions, search, and fuzzy matching. Synchronous and free of IO.
- `crates/editor` (binary `the-editor`): the server, the pane client, the terminal
  renderer, the command registry, the keymap, and the CLI.

The first `the-editor` in a directory starts a server for that directory and
attaches a pane to it. Later panes and CLI calls from that directory, or from
directories below it, find the same server. The server exits when its last
pane closes, unless a buffer has unsaved changes.

## Commands

Keys, the `:` line, pickers, the config file, and the CLI all run the same
commands by name with JSON arguments. `the-editor commands` lists them, and
`space ?` opens them in a picker with their keys.

```txt
the-editor open src/lib.rs:6:5 --split below   # open a file, here in a new pane
the-editor diff --split right                  # show `git diff` in a new pane
git show HEAD | the-editor diff --title review -
the-editor run goto_line line=40               # a command with arguments
the-editor exec 'write'                        # a line as typed after `:`
the-editor keys x d                            # type keys into a pane
the-editor get selection                       # state as JSON; also buffers, clients, text, bindings
ls | the-editor pick --title 'which file?'     # ask the person in the editor
```

CLI calls act on the pane used last, or on `--client ID`. With no pane open,
`open` and `diff` create one beside the terminal they run in.

## Keys

The defaults follow Helix: motions select, and `d`, `c`, and `y` act on the
selections. `space` and `ctrl+w` show the keys that can follow them.

| Keys | Do |
| --- | --- |
| `h j k l`, `w b e`, `f t`, `g g`, `G` | move |
| `x`, `%`, `s`, `C`, `,`, `;`, `v` | select lines, everything, regex matches; add, keep, collapse, extend |
| `i a o O`, `d c y p`, `u U`, `> <` | insert, delete, change, yank, paste, undo, redo, indent |
| `/ ? n N *` | search |
| `space f`, `space b`, `space /`, `space ?`, `space d` | files, buffers, search in files, commands, `git diff` |
| `ctrl+w v`, `ctrl+w s`, `ctrl+w h j k l`, `ctrl+w q` | split, focus, and close panes |
| `g f` | open the path under the cursor, or the source line of a diff line |
| `:` | command line, with tab completion |

## Pickers in Rex

A pane inside Rex shows its pickers (files, buffers, commands, search
results, and `the-editor pick`) in Rex's own picker. Rex only shows a picker
for an action in its configuration, so add that action once:

```txt
the-editor rex-setup
```

This writes `the-editor.lua` beside Rex's `init.lua`, adds
`require("the-editor")` to `init.lua`, and has Rex read it again.

Rex's picker lists at most 2,000 items, so a longer list is cut to its first
2,000 and its title says so. When Rex cannot show the picker, because no Rex
app is connected or the action is missing, the editor draws its own and says
why. Panes in tmux or a plain terminal always use the editor's picker, and
`picker_host editor` makes panes in Rex do the same. Only the editor's picker
has `ctrl+v` and `ctrl+s` to open the choice in a split.

## Configuration

`$THE_EDITOR_CONFIG`, or `~/.config/the-editor/init`, holds one command line
per line. `#` starts a comment.

```txt
bind normal "space g" shell git status --short
bind insert "ctrl+s" write
bind normal "space t" spawn make test
theme light
picker_host editor
```

`shell` and `pipe` wait for their command, so that command cannot call the
`the-editor` CLI. `spawn` runs a command in the background that can. Both get
`THE_EDITOR_SOCKET`, `THE_EDITOR_CLIENT`, and `THE_EDITOR_FILE`.

## Not here yet

Syntax highlighting, LSP, remote files, an embedded scripting language, mouse
support, soft wrap, and reloading a file that changed on disk without
`:reload`.
