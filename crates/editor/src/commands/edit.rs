//! Commands that change text.

use std::collections::BTreeSet;

use serde_json::Value;
use the_editor_core::movement;
use the_editor_core::text::{
    first_non_blank, indent_of, last_line, line_end, line_end_with_break, line_start, next_grapheme, prev_grapheme,
};
use the_editor_core::{Assoc, Change, ChangeSet, Range, RopeSlice, Selection};

use super::{Args, CmdResult, done};
use crate::document::comment_token;
use crate::editor::{ClientId, Editor, Mode};

/// The register that `y`, `d`, and `c` fill and `p` reads.
const YANK: char = '"';

const READ_ONLY: &str = "this buffer is read-only";

/// Enters insert mode with each cursor at the position `at` gives.
fn enter_insert(ed: &mut Editor, client: ClientId, at: impl Fn(RopeSlice, Range) -> usize, restore: bool) -> CmdResult {
    if ed.doc(client).readonly {
        return Err(READ_ONLY.to_string());
    }
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let selection = ed.selection(client).transform(|range| Range::point(at(text, range)));
    ed.set_mode(client, Mode::Insert);
    if let Some(pane) = ed.clients.get_mut(&client) {
        pane.restore_cursor = restore;
    }
    ed.set_selection(client, selection);
    done()
}

pub fn insert_mode(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    enter_insert(ed, client, |_, range| range.from(), false)
}

pub fn append_mode(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    enter_insert(ed, client, |_, range| range.to(), true)
}

pub fn insert_at_line_start(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    enter_insert(ed, client, |text, range| first_non_blank(text, text.char_to_line(range.from())), false)
}

pub fn append_at_line_end(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    enter_insert(ed, client, |text, range| line_end(text, text.char_to_line(range.cursor(text))), true)
}

/// Opens an empty line below or above each selection, indented like the
/// line it is next to, and inserts there.
fn open_line(ed: &mut Editor, client: ClientId, below: bool) -> CmdResult {
    if ed.doc(client).readonly {
        return Err(READ_ONLY.to_string());
    }
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let lines: BTreeSet<usize> = ed
        .selection(client)
        .ranges()
        .iter()
        .map(|range| {
            let (first, last) = range.lines(text);
            if below { last } else { first }
        })
        .collect();
    let mut changes = Vec::new();
    let mut cursors = Vec::new();
    for line in lines {
        let indent = indent_of(text, line);
        if below {
            let at = line_end(text, line);
            changes.push(Change::insert(at, format!("\n{indent}")));
            cursors.push((at, Assoc::After, 0));
        } else {
            let at = line_start(text, line);
            cursors.push((at, Assoc::Before, indent.chars().count()));
            changes.push(Change::insert(at, format!("{indent}\n")));
        }
    }
    let changes = ChangeSet::new(changes);
    let ranges = cursors.iter().map(|(at, assoc, extra)| Range::point(changes.map_pos(*at, *assoc) + extra)).collect();
    ed.set_mode(client, Mode::Insert);
    ed.apply(client, changes, Some(Selection::new(ranges, 0)))?;
    done()
}

pub fn open_below(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    open_line(ed, client, true)
}

pub fn open_above(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    open_line(ed, client, false)
}

/// Copies the selections into the yank register and returns how many.
fn yank_selections(ed: &mut Editor, client: ClientId) -> usize {
    let rope = ed.rope(client);
    let texts: Vec<String> =
        ed.selection(client).ranges().iter().map(|range| rope.slice(range.from()..range.to()).to_string()).collect();
    let count = texts.len();
    ed.registers.insert(YANK, texts);
    count
}

fn delete_changes(ed: &Editor, client: ClientId) -> ChangeSet {
    ChangeSet::new(ed.selection(client).ranges().iter().map(|range| Change::delete(range.from(), range.to())).collect())
}

pub fn delete_selection(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    if ed.doc(client).readonly {
        return Err(READ_ONLY.to_string());
    }
    if args.bool("yank").unwrap_or(true) {
        yank_selections(ed, client);
    }
    let changes = delete_changes(ed, client);
    ed.apply(client, changes, None)?;
    ed.set_mode(client, Mode::Normal);
    done()
}

pub fn change_selection(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    if ed.doc(client).readonly {
        return Err(READ_ONLY.to_string());
    }
    if args.bool("yank").unwrap_or(true) {
        yank_selections(ed, client);
    }
    let changes = delete_changes(ed, client);
    // Insert mode first, so the deletion and the typing undo together.
    ed.set_mode(client, Mode::Insert);
    ed.apply(client, changes, None)?;
    done()
}

pub fn yank(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let count = yank_selections(ed, client);
    ed.set_mode(client, Mode::Normal);
    ed.message(client, format!("yanked {count} selection{}", if count == 1 { "" } else { "s" }));
    done()
}

fn yanked(ed: &Editor) -> Result<Vec<String>, String> {
    ed.registers
        .get(&YANK)
        .filter(|values| !values.is_empty())
        .cloned()
        .ok_or_else(|| "nothing has been yanked".to_string())
}

/// Pastes the yanked text next to each selection and selects it. Text that
/// ends with a line break goes on its own lines.
fn paste(ed: &mut Editor, client: ClientId, args: &Args, after: bool) -> CmdResult {
    let values = yanked(ed)?;
    let count = args.count();
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let len = text.len_chars();
    let selection = ed.selection(client);
    let mut changes = Vec::new();
    let mut pasted = Vec::new();
    for (index, range) in selection.ranges().iter().enumerate() {
        let value = values.get(index).or(values.last()).map(|value| value.repeat(count)).unwrap_or_default();
        let linewise = value.ends_with('\n');
        let (first, last) = range.lines(text);
        let at = match (linewise, after) {
            (true, true) => line_end_with_break(text, last),
            (true, false) => line_start(text, first),
            (false, true) => range.to(),
            (false, false) => range.from(),
        };
        // A last line without a line break needs one before a pasted line.
        let (value, skip) = if linewise && at == len && len > 0 && text.char(len - 1) != '\n' {
            (format!("\n{}", value.strip_suffix('\n').unwrap_or(&value)), 1)
        } else {
            (value, 0)
        };
        pasted.push((at, skip, value.chars().count()));
        changes.push(Change::insert(at, value));
    }
    let changes = ChangeSet::new(changes);
    let ranges = pasted
        .iter()
        .map(|(at, skip, chars)| {
            let start = changes.map_pos(*at, Assoc::Before);
            Range::new(start + skip, start + chars)
        })
        .collect();
    ed.apply(client, changes, Some(Selection::new(ranges, selection.primary_index())))?;
    done()
}

pub fn paste_after(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    paste(ed, client, args, true)
}

pub fn paste_before(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    paste(ed, client, args, false)
}

pub fn replace_with_yanked(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let values = yanked(ed)?;
    let selection = ed.selection(client);
    let mut changes = Vec::new();
    let mut replaced = Vec::new();
    for (index, range) in selection.ranges().iter().enumerate() {
        let value = values.get(index).or(values.last()).cloned().unwrap_or_default();
        replaced.push((range.from(), value.chars().count()));
        changes.push(Change::new(range.from(), range.to(), value));
    }
    let changes = ChangeSet::new(changes);
    let ranges = replaced
        .iter()
        .map(|(from, chars)| {
            let start = changes.map_pos(*from, Assoc::Before);
            Range::new(start, start + chars)
        })
        .collect();
    ed.apply(client, changes, Some(Selection::new(ranges, selection.primary_index())))?;
    ed.set_mode(client, Mode::Normal);
    done()
}

/// Replaces the text of every selection with what `f` makes of it.
fn map_selections(ed: &mut Editor, client: ClientId, f: impl Fn(&str) -> String) -> CmdResult {
    let rope = ed.rope(client);
    let changes = ed
        .selection(client)
        .ranges()
        .iter()
        .map(|range| Change::new(range.from(), range.to(), f(&rope.slice(range.from()..range.to()).to_string())))
        .collect();
    ed.apply(client, ChangeSet::new(changes), None)?;
    ed.set_mode(client, Mode::Normal);
    done()
}

pub fn replace(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let ch = args.char()?;
    map_selections(ed, client, |text| {
        text.chars().map(|old| if matches!(old, '\n' | '\r') { old } else { ch }).collect()
    })
}

pub fn switch_case(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    map_selections(ed, client, |text| {
        text.chars()
            .flat_map(|ch| {
                if ch.is_lowercase() {
                    ch.to_uppercase().collect::<Vec<_>>()
                } else {
                    ch.to_lowercase().collect::<Vec<_>>()
                }
            })
            .collect()
    })
}

pub fn to_lowercase(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    map_selections(ed, client, str::to_lowercase)
}

pub fn to_uppercase(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    map_selections(ed, client, str::to_uppercase)
}

fn time_travel(ed: &mut Editor, client: ClientId, args: &Args, redo: bool) -> CmdResult {
    for _ in 0..args.count() {
        if !ed.time_travel(client, redo) {
            ed.message(client, if redo { "already at the newest change" } else { "already at the oldest change" });
            break;
        }
    }
    done()
}

pub fn undo(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    time_travel(ed, client, args, false)
}

pub fn redo(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    time_travel(ed, client, args, true)
}

/// Every line a selection touches.
fn touched_lines(text: RopeSlice, selection: &Selection) -> BTreeSet<usize> {
    selection
        .ranges()
        .iter()
        .flat_map(|range| {
            let (first, last) = range.lines(text);
            first..=last
        })
        .collect()
}

pub fn indent(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let unit = ed.doc(client).indent.repeat(args.count());
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let selection = ed.selection(client);
    let changes: Vec<Change> = touched_lines(text, &selection)
        .into_iter()
        .filter(|line| line_start(text, *line) < line_end(text, *line))
        .map(|line| Change::insert(line_start(text, line), unit.clone()))
        .collect();
    let changes = ChangeSet::new(changes);
    // A selection that starts at a line start keeps covering the new indent.
    let kept = selection.transform(|range| {
        let from = changes.map_pos(range.from(), Assoc::Before);
        let to = changes.map_pos(range.to(), Assoc::Before);
        if range.is_forward() { Range::new(from, to) } else { Range::new(to, from) }
    });
    ed.apply(client, changes, Some(kept))?;
    done()
}

pub fn unindent(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let unit = ed.doc(client).indent.clone();
    let width = if unit == "\t" { ed.tab_width } else { unit.len().max(1) };
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let mut changes = Vec::new();
    for line in touched_lines(text, &ed.selection(client)) {
        let (start, end) = (line_start(text, line), line_end(text, line));
        let mut pos = start;
        for _ in 0..args.count() {
            if pos < end && text.char(pos) == '\t' {
                pos += 1;
                continue;
            }
            let level = pos;
            while pos < end && pos - level < width && text.char(pos) == ' ' {
                pos += 1;
            }
        }
        if pos > start {
            changes.push(Change::delete(start, pos));
        }
    }
    ed.apply(client, ChangeSet::new(changes), None)?;
    done()
}

pub fn join_selections(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let bottom = last_line(text);
    // The lines whose line break goes away.
    let mut breaks = BTreeSet::new();
    for range in ed.selection(client).ranges() {
        let (first, last) = range.lines(text);
        let last = if first == last { first + 1 } else { last };
        breaks.extend((first..last).filter(|line| *line < bottom));
    }
    let changes = breaks
        .into_iter()
        .map(|line| {
            let from = line_end(text, line);
            let to = first_non_blank(text, line + 1);
            let blank = to == line_end(text, line + 1) || from == line_start(text, line);
            Change::new(from, to, if blank { "" } else { " " })
        })
        .collect();
    ed.apply(client, ChangeSet::new(changes), None)?;
    done()
}

pub fn toggle_comments(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let token = comment_token(ed.doc(client).path.as_deref());
    let token_len = token.chars().count();
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let lines: Vec<usize> = touched_lines(text, &ed.selection(client))
        .into_iter()
        .filter(|line| first_non_blank(text, *line) < line_end(text, *line))
        .collect();
    let has_token = |line: usize| {
        let start = first_non_blank(text, line);
        let end = line_end(text, line);
        start + token_len <= end && text.slice(start..start + token_len).chars().eq(token.chars())
    };
    let changes: Vec<Change> = if lines.iter().all(|line| has_token(*line)) {
        lines
            .iter()
            .map(|line| {
                let start = first_non_blank(text, *line);
                let mut end = start + token_len;
                if end < line_end(text, *line) && text.char(end) == ' ' {
                    end += 1;
                }
                Change::delete(start, end)
            })
            .collect()
    } else {
        // Every token goes in the column of the least indented line.
        let column = lines.iter().map(|line| first_non_blank(text, *line) - line_start(text, *line)).min().unwrap_or(0);
        lines.iter().map(|line| Change::insert(line_start(text, *line) + column, format!("{token} "))).collect()
    };
    ed.apply(client, ChangeSet::new(changes), None)?;
    done()
}

/// Applies one change per cursor, built from the cursor's position.
fn at_cursors(ed: &mut Editor, client: ClientId, f: impl Fn(RopeSlice, usize) -> Option<Change>) -> CmdResult {
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let insert = ed.clients[&client].mode == Mode::Insert;
    let changes = ed
        .selection(client)
        .ranges()
        .iter()
        .filter_map(|range| f(text, if insert { range.head } else { range.from() }))
        .collect();
    ed.apply(client, ChangeSet::new(changes), None)?;
    done()
}

pub fn insert_text(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let typed = args.0.get("text").and_then(Value::as_str).ok_or("insert_text needs a text argument")?.to_string();
    at_cursors(ed, client, |_, pos| Some(Change::insert(pos, typed.clone())))
}

pub fn insert_newline(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    at_cursors(ed, client, |text, pos| {
        let line = text.char_to_line(pos);
        let start = line_start(text, line);
        // Only the indentation before the cursor carries over.
        let indent = text.slice(start..first_non_blank(text, line).min(pos)).to_string();
        Some(Change::insert(pos, format!("\n{indent}")))
    })
}

pub fn insert_tab(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let unit = ed.doc(client).indent.clone();
    at_cursors(ed, client, |_, pos| Some(Change::insert(pos, unit.clone())))
}

pub fn delete_char_backward(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let unit = ed.doc(client).indent.clone();
    at_cursors(ed, client, |text, pos| {
        if pos == 0 {
            return None;
        }
        let start = line_start(text, text.char_to_line(pos));
        // Inside space indentation, go back to the previous indent stop.
        let in_indent = pos > start && unit != "\t" && (start..pos).all(|index| text.char(index) == ' ');
        let from = if in_indent { pos - ((pos - start - 1) % unit.len().max(1) + 1) } else { prev_grapheme(text, pos) };
        Some(Change::delete(from, pos))
    })
}

pub fn delete_char_forward(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    at_cursors(ed, client, |text, pos| (pos < text.len_chars()).then(|| Change::delete(pos, next_grapheme(text, pos))))
}

pub fn delete_word_backward(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    at_cursors(ed, client, |text, pos| {
        let from = movement::prev_word_start(text, Range::point(pos), 1, false, false).head.min(pos);
        (from < pos).then(|| Change::delete(from, pos))
    })
}

pub fn kill_to_line_start(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    at_cursors(ed, client, |text, pos| {
        let start = line_start(text, text.char_to_line(pos));
        (start < pos).then(|| Change::delete(start, pos))
    })
}
