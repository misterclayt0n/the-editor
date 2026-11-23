# AGENTS.md

## Local setup and validation

This repo is a Rust workspace versioned with **jj**.

Use **jj**, not git, for version-control operations. Examples:

```txt
jj status --no-pager
jj diff --no-pager
jj log --no-pager
jj commit -m "message" --no-pager
```

Validation commands:

```txt
cargo build
cargo test
cargo clippy --all-targets
cargo fmt -- --check
```

Workspace:

```txt
crates/core     the-editor-core: text, selections, changes, history, motions, search
crates/editor   the-editor: server, pane client, terminal renderer, commands, keymap, CLI
```

## North star

The Editor is a programmable terminal editor: one local server that owns editing, a thin pane per view that draws it, and a CLI that can run every command.

The goal is not a fixed editor with a plugin API. The goal is an editor as extensible as Emacs that also works out of the gate, where every behavior is a command that keys, config, scripts, and other programs can run.

The intended outcome:

- extensible to the core
- extremely fast local editing path
- simple direct ownership
- every command callable from the CLI and from config
- layout owned by the terminal multiplexer (Rex, with tmux as the fallback), never by the editor
- global/contextual/modal keymaps
- configuration-as-code
- an embedded scripting language eventually
- native Tree-sitter syntax and LSP eventually

## Coding guidance

- Prefer small public interfaces with deep behavior behind them.
- Keep `crates/core` synchronous and free of IO.
- Add behavior as a command in the registry (`crates/editor/src/commands`), so keys, the `:` line, the config file, pickers, and the CLI all reach it.
- Ask the multiplexer for splits and focus; the editor keeps no window layout.
- Draw through the renderer's cell grid, so no control char from a file or a message reaches the terminal.
- Tests should target module seams, not implementation details.
- Do not introduce a seam unless there are real reasons for variation.
- One kind of truth should have one owner.
- Avoid pass-through abstractions, compatibility shims, fake entities, and global mutable bags.

## Hot path rule

Typing, cursor movement, selection, scrolling, and paint should stay local and synchronous.

A keystroke should be roughly:

```txt
key -> keymap command -> synchronous transaction -> paint changed rows
```

Background systems may produce updates. They must not gate input.
