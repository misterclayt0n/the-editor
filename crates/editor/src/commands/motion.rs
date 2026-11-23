//! Commands that move cursors and reshape selections.

use the_editor_core::movement::{self, Direction};
use the_editor_core::text::{
    col_at, first_non_blank, is_blank, last_line, line_end, line_end_with_break, line_start, next_grapheme, pos_at_col,
    prev_grapheme,
};
use the_editor_core::{Range, RopeSlice, Selection, object};

use super::{Args, CmdResult, done, motion};
use crate::editor::{ClientId, Editor, Mode, scrolloff};

fn text_height(ed: &Editor, client: ClientId) -> usize {
    (ed.clients[&client].rows as usize).saturating_sub(2).max(1)
}

fn horizontal(ed: &mut Editor, client: ClientId, args: &Args, direction: Direction) -> CmdResult {
    let (count, extend) = (args.count(), args.extend());
    if ed.clients[&client].mode == Mode::Insert {
        // An insert cursor sits between chars, so it can go past the last one.
        return motion(ed, client, |text, range| {
            let mut pos = range.head;
            for _ in 0..count {
                pos = match direction {
                    Direction::Forward => next_grapheme(text, pos),
                    Direction::Backward => prev_grapheme(text, pos),
                };
            }
            Range::point(pos)
        });
    }
    motion(ed, client, |text, range| movement::move_horizontally(text, range, direction, count, extend))
}

fn vertical(ed: &mut Editor, client: ClientId, args: &Args, direction: Direction) -> CmdResult {
    let (count, extend, tab) = (args.count(), args.extend(), ed.tab_width);
    motion(ed, client, |text, range| movement::move_vertically(text, range, direction, count, extend, tab))
}

fn word(
    ed: &mut Editor,
    client: ClientId,
    args: &Args,
    f: fn(RopeSlice, Range, usize, bool, bool) -> Range,
) -> CmdResult {
    let (count, long, extend) = (args.count(), args.flag("long"), args.extend());
    motion(ed, client, |text, range| f(text, range, count, long, extend))
}

pub fn move_char_left(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    horizontal(ed, client, args, Direction::Backward)
}

pub fn move_char_right(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    horizontal(ed, client, args, Direction::Forward)
}

pub fn move_line_up(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    vertical(ed, client, args, Direction::Backward)
}

pub fn move_line_down(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    vertical(ed, client, args, Direction::Forward)
}

pub fn move_next_word_start(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    word(ed, client, args, movement::next_word_start)
}

pub fn move_prev_word_start(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    word(ed, client, args, movement::prev_word_start)
}

pub fn move_next_word_end(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    word(ed, client, args, movement::next_word_end)
}

pub fn find_char(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let ch = args.char()?;
    let direction = if args.str("direction") == Some("backward") { Direction::Backward } else { Direction::Forward };
    let inclusive = args.bool("inclusive").unwrap_or(true);
    let (count, extend) = (args.count(), args.extend());
    motion(ed, client, |text, range| {
        movement::find_char(text, range, ch, direction, inclusive, count, extend).unwrap_or(range)
    })
}

pub fn goto_line_start(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let extend = args.extend();
    motion(ed, client, |text, range| {
        let line = text.char_to_line(range.cursor(text));
        range.put_cursor(text, line_start(text, line), extend)
    })
}

pub fn goto_line_end(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let extend = args.extend();
    let insert = ed.clients[&client].mode == Mode::Insert;
    motion(ed, client, |text, range| {
        let line = text.char_to_line(range.cursor(text));
        let (start, end) = (line_start(text, line), line_end(text, line));
        // A block cursor rests on the last char; an insert cursor goes after it.
        let pos = if insert || end == start { end } else { prev_grapheme(text, end) };
        range.put_cursor(text, pos, extend)
    })
}

pub fn goto_first_nonblank(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let extend = args.extend();
    motion(ed, client, |text, range| {
        let line = text.char_to_line(range.cursor(text));
        range.put_cursor(text, first_non_blank(text, line), extend)
    })
}

fn goto(ed: &mut Editor, client: ClientId, args: &Args, default_last: bool) -> CmdResult {
    let extend = args.extend();
    let target = args.usize("line").or(args.usize("count"));
    let col = args.usize("col");
    motion(ed, client, |text, range| {
        let bottom = last_line(text);
        let line = match target {
            Some(number) => number.saturating_sub(1).min(bottom),
            None if default_last => bottom,
            None => 0,
        };
        let start = line_start(text, line);
        let pos = match col {
            Some(col) => (start + col.saturating_sub(1)).min(line_end(text, line)),
            None => start,
        };
        range.put_cursor(text, pos, extend)
    })
}

pub fn goto_file_start(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    goto(ed, client, args, false)
}

pub fn goto_file_end(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let extend = args.extend();
    motion(ed, client, |text, range| range.put_cursor(text, line_start(text, last_line(text)), extend))
}

pub fn goto_line(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    goto(ed, client, args, true)
}

/// Moves the cursor and the view together by a number of half pages.
fn page(ed: &mut Editor, client: ClientId, args: &Args, direction: Direction, halves: usize) -> CmdResult {
    let lines = (text_height(ed, client) * halves / 2).max(1) * args.count();
    let (extend, tab) = (args.extend(), ed.tab_width);
    let bottom = last_line(ed.rope(client).slice(..));
    if let Some(view) = ed.view_mut(client) {
        view.top = match direction {
            Direction::Forward => (view.top + lines).min(bottom),
            Direction::Backward => view.top.saturating_sub(lines),
        };
    }
    motion(ed, client, |text, range| movement::move_vertically(text, range, direction, lines, extend, tab))
}

pub fn half_page_down(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    page(ed, client, args, Direction::Forward, 1)
}

pub fn half_page_up(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    page(ed, client, args, Direction::Backward, 1)
}

pub fn page_down(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    page(ed, client, args, Direction::Forward, 2)
}

pub fn page_up(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    page(ed, client, args, Direction::Backward, 2)
}

/// Scrolls the view by lines. The primary cursor moves only as far as it
/// must to stay on screen.
fn scroll(ed: &mut Editor, client: ClientId, args: &Args, direction: Direction) -> CmdResult {
    let height = text_height(ed, client);
    let margin = scrolloff(height);
    let (count, tab) = (args.count(), ed.tab_width);
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let bottom = last_line(text);
    let Some(view) = ed.view_mut(client) else { return done() };
    view.top = match direction {
        Direction::Forward => (view.top + count).min(bottom),
        Direction::Backward => view.top.saturating_sub(count),
    };
    let top = view.top;
    let first = if top == 0 { 0 } else { (top + margin).min(bottom) };
    let last = (top + height - 1).saturating_sub(margin).max(first);

    let selection = ed.selection(client);
    let index = selection.primary_index();
    let mut ranges = selection.ranges().to_vec();
    let line = text.char_to_line(ranges[index].cursor(text).min(text.len_chars()));
    if line < first {
        ranges[index] = movement::move_vertically(text, ranges[index], Direction::Forward, first - line, false, tab);
    } else if line > last {
        ranges[index] = movement::move_vertically(text, ranges[index], Direction::Backward, line - last, false, tab);
    }
    ed.set_selection(client, Selection::new(ranges, index));
    done()
}

pub fn scroll_down(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    scroll(ed, client, args, Direction::Forward)
}

pub fn scroll_up(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    scroll(ed, client, args, Direction::Backward)
}

/// Sets the view's first line from the cursor's line and the view's height.
fn align(ed: &mut Editor, client: ClientId, place: fn(usize, usize) -> usize) -> CmdResult {
    let height = text_height(ed, client);
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let line = text.char_to_line(ed.selection(client).primary().cursor(text).min(text.len_chars()));
    if let Some(view) = ed.view_mut(client) {
        view.top = place(line, height);
    }
    done()
}

pub fn align_view_center(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    align(ed, client, |line, height| line.saturating_sub(height / 2))
}

pub fn align_view_top(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    align(ed, client, |line, _| line)
}

pub fn align_view_bottom(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    align(ed, client, |line, height| (line + 1).saturating_sub(height))
}

pub fn match_bracket(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let extend = args.extend();
    motion(ed, client, |text, range| match object::matching_bracket(text, range.cursor(text)) {
        Some(pos) => range.put_cursor(text, pos, extend),
        None => range,
    })
}

pub fn collapse_selection(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    motion(ed, client, |text, range| Range::point(range.cursor(text)))
}

pub fn flip_selections(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    motion(ed, client, |_, range| range.flip())
}

pub fn keep_primary_selection(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let primary = ed.selection(client).primary();
    ed.set_selection(client, Selection::new(vec![primary], 0));
    done()
}

pub fn select_all(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let len = ed.rope(client).len_chars();
    ed.set_selection(client, Selection::single(0, len));
    done()
}

pub fn extend_line_below(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let count = args.count();
    motion(ed, client, |text, range| {
        let (first, last) = range.lines(text);
        let start = line_start(text, first);
        // Whole lines are selected already: take more. Otherwise take this one.
        let whole = range.from() == start && range.to() == line_end_with_break(text, last);
        let extra = if whole { count } else { count - 1 };
        let last = (last + extra).min(last_line(text));
        Range::new(start, line_end_with_break(text, last))
    })
}

pub fn extend_to_line_bounds(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    motion(ed, client, |text, range| {
        let (first, last) = range.lines(text);
        let (from, to) = (line_start(text, first), line_end_with_break(text, last));
        if range.is_forward() { Range::new(from, to) } else { Range::new(to, from) }
    })
}

/// Adds a copy of each one-line selection on the next line that reaches the
/// selection's first column.
fn copy_selection(ed: &mut Editor, client: ClientId, args: &Args, direction: Direction) -> CmdResult {
    let (count, tab) = (args.count(), ed.tab_width);
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let selection = ed.selection(client);
    let bottom = last_line(text);
    let mut ranges = selection.ranges().to_vec();
    let mut primary = selection.primary_index();
    for (index, range) in selection.ranges().iter().enumerate() {
        let (first, last) = range.lines(text);
        if first != last || range.is_empty() {
            continue;
        }
        let from_col = col_at(text, range.from(), tab);
        let to_col = col_at(text, prev_grapheme(text, range.to()), tab);
        let mut line = first;
        let mut added = 0;
        while added < count {
            line = match direction {
                Direction::Forward if line < bottom => line + 1,
                Direction::Backward if line > 0 => line - 1,
                _ => break,
            };
            if col_at(text, line_end(text, line), tab) < from_col {
                continue;
            }
            let from = pos_at_col(text, line, from_col, tab);
            let to = next_grapheme(text, pos_at_col(text, line, to_col, tab)).max(from);
            ranges.push(if range.is_forward() { Range::new(from, to) } else { Range::new(to, from) });
            if index == selection.primary_index() {
                primary = ranges.len() - 1;
            }
            added += 1;
        }
    }
    ed.set_selection(client, Selection::new(ranges, primary));
    done()
}

pub fn copy_selection_on_next_line(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    copy_selection(ed, client, args, Direction::Forward)
}

pub fn copy_selection_on_prev_line(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    copy_selection(ed, client, args, Direction::Backward)
}

fn rotate(ed: &mut Editor, client: ClientId, forward: bool) -> CmdResult {
    let selection = ed.selection(client);
    let (len, index) = (selection.len(), selection.primary_index());
    let next = if forward { (index + 1) % len } else { (index + len - 1) % len };
    ed.set_selection(client, selection.with_primary(next));
    done()
}

pub fn rotate_selections_forward(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    rotate(ed, client, true)
}

pub fn rotate_selections_backward(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    rotate(ed, client, false)
}

pub fn split_selection_on_newline(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let mut ranges = Vec::new();
    for range in ed.selection(client).ranges() {
        let (first, last) = range.lines(text);
        for line in first..=last {
            let from = range.from().max(line_start(text, line));
            let to = range.to().min(line_end(text, line));
            if from < to {
                ranges.push(Range::new(from, to));
            }
        }
    }
    if ranges.is_empty() {
        return Err("the selections hold no text besides line breaks".to_string());
    }
    ed.set_selection(client, Selection::new(ranges, 0));
    done()
}

pub fn trim_selections(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    let rope = ed.rope(client);
    let text = rope.slice(..);
    let selection = ed.selection(client);
    let mut ranges = Vec::new();
    let mut primary = 0;
    for (index, range) in selection.ranges().iter().enumerate() {
        let (mut from, mut to) = (range.from(), range.to());
        while from < to && is_blank(text.char(from)) {
            from += 1;
        }
        while to > from && is_blank(text.char(to - 1)) {
            to -= 1;
        }
        if from == to {
            continue;
        }
        if index == selection.primary_index() {
            primary = ranges.len();
        }
        ranges.push(if range.is_forward() { Range::new(from, to) } else { Range::new(to, from) });
    }
    if ranges.is_empty() {
        return Err("the selections hold only blanks".to_string());
    }
    ed.set_selection(client, Selection::new(ranges, primary));
    done()
}

pub fn select_textobject(ed: &mut Editor, client: ClientId, args: &Args) -> CmdResult {
    let ch = args.char()?;
    let around = args.flag("around");
    motion(ed, client, |text, range| {
        let pos = range.cursor(text);
        if matches!(ch, 'w' | 'W') {
            let (from, mut to) = object::word_at(text, pos, ch == 'W');
            while around && to < text.len_chars() && matches!(text.char(to), ' ' | '\t') {
                to += 1;
            }
            return if from < to { Range::new(from, to) } else { range };
        }
        let (open, close) = object::pair_for(ch);
        match object::surrounding_pair(text, pos, open, close) {
            Some((start, end)) if around => Range::new(start, end + 1),
            Some((start, end)) if start + 1 < end => Range::new(start + 1, end),
            _ => range,
        }
    })
}

pub fn select_mode(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    ed.set_mode(client, Mode::Select);
    done()
}

pub fn normal_mode(ed: &mut Editor, client: ClientId, _args: &Args) -> CmdResult {
    if let Some(pane) = ed.clients.get_mut(&client) {
        pane.pending.clear();
        pane.count = None;
        pane.awaiting = None;
    }
    ed.set_mode(client, Mode::Normal);
    done()
}
