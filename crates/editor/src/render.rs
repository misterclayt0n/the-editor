//! Draws a pane as terminal escape sequences: the buffer with its
//! selections, the statusline, the prompt or message line, the picker, and
//! the key hints.
//!
//! Everything goes through a grid of cells first, so popups can cover text
//! and no control char from a file or a message reaches the terminal.

use std::fmt::Write;

use the_editor_core::RopeSlice;
use the_editor_core::text::{grapheme_width, last_line, line_count, line_end, line_start};
use unicode_segmentation::UnicodeSegmentation;

use crate::document::{DocKind, Document};
use crate::editor::{Client, ClientId, Editor, Mode, ViewState, gutter_width};
use crate::ui::Picker;

/// Colors are indices into the terminal's 256-color palette.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    fg: Option<u8>,
    bg: Option<u8>,
    bold: bool,
}

const PLAIN: Style = Style { fg: None, bg: None, bold: false };

impl Style {
    const fn fg(color: u8) -> Self {
        Self { fg: Some(color), bg: None, bold: false }
    }

    const fn on(mut self, color: u8) -> Self {
        self.bg = Some(color);
        self
    }

    const fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    fn write(self, out: &mut String) {
        out.push_str("\x1b[0");
        if self.bold {
            out.push_str(";1");
        }
        // Writing to a String cannot fail.
        if let Some(color) = self.fg {
            let _ = write!(out, ";38;5;{color}");
        }
        if let Some(color) = self.bg {
            let _ = write!(out, ";48;5;{color}");
        }
        out.push('m');
    }
}

struct Theme {
    gutter: Style,
    gutter_current: Style,
    /// Lines past the end of the buffer.
    beyond: Style,
    selection: u8,
    primary_selection: u8,
    cursor: Style,
    secondary_cursor: Style,
    status: Style,
    status_unfocused: Style,
    normal: Style,
    insert: Style,
    select: Style,
    error: Style,
    added: Style,
    removed: Style,
    hunk: Style,
    diff_header: Style,
    popup: Style,
    popup_border: Style,
    popup_selected: Style,
    /// Foreground of the chars a picker query matched, and of hinted keys.
    matched: u8,
    /// Foreground of the quieter text after a picker item's label.
    detail: u8,
}

const DARK: Theme = Theme {
    gutter: Style::fg(240),
    gutter_current: Style::fg(250),
    beyond: Style::fg(238),
    selection: 238,
    primary_selection: 60,
    cursor: Style::fg(16).on(252),
    secondary_cursor: Style::fg(16).on(245),
    status: Style::fg(252).on(236),
    status_unfocused: Style::fg(244).on(235),
    normal: Style::fg(16).on(111).bold(),
    insert: Style::fg(16).on(114).bold(),
    select: Style::fg(16).on(176).bold(),
    error: Style::fg(203),
    added: Style::fg(114),
    removed: Style::fg(203),
    hunk: Style::fg(80),
    diff_header: Style::fg(252).bold(),
    popup: Style::fg(252).on(235),
    popup_border: Style::fg(244).on(235),
    popup_selected: Style::fg(255).on(60),
    matched: 215,
    detail: 245,
};

const LIGHT: Theme = Theme {
    gutter: Style::fg(250),
    gutter_current: Style::fg(240),
    beyond: Style::fg(252),
    selection: 253,
    primary_selection: 153,
    cursor: Style::fg(231).on(240),
    secondary_cursor: Style::fg(231).on(247),
    status: Style::fg(238).on(254),
    status_unfocused: Style::fg(246).on(255),
    normal: Style::fg(16).on(111).bold(),
    insert: Style::fg(16).on(114).bold(),
    select: Style::fg(16).on(176).bold(),
    error: Style::fg(160),
    added: Style::fg(28),
    removed: Style::fg(160),
    hunk: Style::fg(30),
    diff_header: Style::fg(238).bold(),
    popup: Style::fg(236).on(254),
    popup_border: Style::fg(246).on(254),
    popup_selected: Style::fg(16).on(153),
    matched: 166,
    detail: 244,
};

#[derive(Clone)]
struct Cell {
    ch: char,
    /// The chars after the first of a grapheme with several.
    rest: Option<Box<str>>,
    style: Style,
    /// The right half of a wide grapheme; it is not written out.
    continuation: bool,
}

impl Cell {
    fn blank(style: Style) -> Self {
        Self { ch: ' ', rest: None, style, continuation: false }
    }
}

/// A char that stands in for a control char, which would otherwise move the
/// terminal's cursor or start an escape sequence.
fn picture(ch: char) -> char {
    match ch as u32 {
        code @ 0..0x20 => char::from_u32(0x2400 + code).unwrap_or('\u{fffd}'),
        0x7f => '\u{2421}',
        _ => '\u{fffd}',
    }
}

fn is_control(grapheme: &str) -> bool {
    grapheme.chars().next().is_some_and(char::is_control)
}

/// Cells a grapheme takes in text the editor writes itself.
fn cell_width(grapheme: &str) -> usize {
    if is_control(grapheme) { 1 } else { grapheme_width(grapheme, 0, 1) }
}

fn text_width(text: &str) -> usize {
    text.graphemes(true).map(cell_width).sum()
}

struct Grid {
    cols: usize,
    rows: usize,
    cells: Vec<Cell>,
}

impl Grid {
    fn new(cols: usize, rows: usize) -> Self {
        Self { cols, rows, cells: vec![Cell::blank(PLAIN); cols * rows] }
    }

    /// Puts a grapheme `width` cells wide at a cell. One that does not fit
    /// before column `limit` leaves blanks instead.
    fn put(&mut self, x: usize, y: usize, limit: usize, grapheme: &str, width: usize, style: Style) {
        let limit = limit.min(self.cols);
        if y >= self.rows || x >= limit {
            return;
        }
        let row = y * self.cols;
        let end = (x + width).min(limit);
        // Covering one half of a wide grapheme blanks its other half.
        if x > 0 && self.cells[row + x].continuation {
            self.cells[row + x - 1] = Cell::blank(self.cells[row + x - 1].style);
        }
        if end < self.cols && self.cells[row + end].continuation {
            self.cells[row + end] = Cell::blank(self.cells[row + end].style);
        }
        if x + width > limit {
            self.cells[row + x..row + limit].fill(Cell::blank(style));
            return;
        }
        let mut chars = grapheme.chars();
        let first = chars.next().unwrap_or(' ');
        let (ch, rest) = if first.is_control() {
            (picture(first), None)
        } else {
            (first, (!chars.as_str().is_empty()).then(|| chars.as_str().into()))
        };
        self.cells[row + x] = Cell { ch, rest, style, continuation: false };
        self.cells[row + x + 1..row + end].fill(Cell { ch: ' ', rest: None, style, continuation: true });
    }

    /// Writes text from column `x` up to `limit` and returns the column
    /// after it. Text that does not fit is cut.
    fn text(&mut self, x: usize, y: usize, limit: usize, text: &str, style: Style) -> usize {
        let limit = limit.min(self.cols);
        let mut x = x;
        for grapheme in text.graphemes(true) {
            let width = cell_width(grapheme);
            if x + width > limit {
                break;
            }
            self.put(x, y, limit, grapheme, width, style);
            x += width;
        }
        x
    }

    fn fill(&mut self, from: usize, to: usize, y: usize, style: Style) {
        for x in from..to.min(self.cols) {
            self.put(x, y, to, " ", 1, style);
        }
    }

    /// The escape sequences that draw row `y`.
    fn row(&self, y: usize) -> String {
        let cells = &self.cells[y * self.cols..(y + 1) * self.cols];
        // Trailing plain blanks are erased instead of written.
        let used = cells
            .iter()
            .rposition(|cell| cell.ch != ' ' || cell.rest.is_some() || cell.style != PLAIN)
            .map_or(0, |at| at + 1);
        let mut out = format!("\x1b[{};1H\x1b[0m", y + 1);
        let mut current = PLAIN;
        for cell in cells[..used].iter().filter(|cell| !cell.continuation) {
            if cell.style != current {
                cell.style.write(&mut out);
                current = cell.style;
            }
            out.push(cell.ch);
            if let Some(rest) = &cell.rest {
                out.push_str(rest);
            }
        }
        if current != PLAIN {
            out.push_str("\x1b[0m");
        }
        if used < self.cols {
            out.push_str("\x1b[K");
        }
        out
    }
}

/// What a pane's terminal should show.
pub struct Frame {
    rows: Vec<String>,
    /// Places and shows the terminal's cursor; empty when it stays hidden.
    cursor: String,
}

impl Frame {
    /// The escape sequences that turn a terminal showing `previous` into
    /// this frame, or `None` when both are the same.
    pub fn delta(&self, previous: Option<&Frame>) -> Option<String> {
        let previous = previous.filter(|previous| previous.rows.len() == self.rows.len());
        // Synchronized output keeps a half-drawn frame off the screen.
        let mut out = String::from("\x1b[?2026h\x1b[?25l");
        let mut changed = false;
        for (y, row) in self.rows.iter().enumerate() {
            if previous.is_none_or(|previous| previous.rows[y] != *row) {
                out.push_str(row);
                changed = true;
            }
        }
        if !changed && previous.is_some_and(|previous| previous.cursor == self.cursor) {
            return None;
        }
        out.push_str(&self.cursor);
        out.push_str("\x1b[?2026l");
        Some(out)
    }
}

/// Draws a pane. Call `Editor::sync_view` first so the cursor is on screen.
pub fn draw(ed: &Editor, client: ClientId) -> Option<Frame> {
    let pane = ed.clients.get(&client)?;
    let doc = ed.docs.get(&pane.doc)?;
    let view = pane.views.get(&pane.doc)?;
    let (cols, rows) = (pane.cols as usize, pane.rows as usize);
    if cols == 0 || rows == 0 {
        return None;
    }
    let theme = if ed.light { &LIGHT } else { &DARK };
    let mut grid = Grid::new(cols, rows);
    // The statusline and the message line take the last two rows.
    let text_rows = rows.saturating_sub(2).max(1);

    let mut cursor = draw_text(&mut grid, ed, pane, doc, view, theme, text_rows);
    if rows >= 2 {
        draw_status(&mut grid, ed, pane, doc, view, theme, text_rows);
    }
    if rows >= 3 {
        cursor = draw_bottom(&mut grid, pane, theme, rows - 1).or(cursor);
    }
    if let Some(picker) = &pane.picker {
        // A picker that Rex shows leaves the pane as it is.
        if picker.host.is_none() {
            cursor = draw_picker(&mut grid, picker, theme, text_rows);
        }
    } else if pane.prompt.is_none() && !pane.pending.is_empty() {
        draw_hints(&mut grid, ed, pane, theme, text_rows);
    }

    let cursor = match cursor {
        Some((x, y)) if x < cols && y < rows => format!("\x1b[{};{}H\x1b[6 q\x1b[?25h", y + 1, x + 1),
        _ => String::new(),
    };
    Some(Frame { rows: (0..rows).map(|y| grid.row(y)).collect(), cursor })
}

/// The color of a line of a unified diff.
fn diff_style(text: RopeSlice, line: usize, theme: &Theme) -> Style {
    let start = |line: usize| -> String { text.line(line).chars().take(12).collect() };
    let head = start(line);
    // `---` and `+++` name the files only when they come as a pair.
    let file_pair = (head.starts_with("--- ") && line + 1 < text.len_lines() && start(line + 1).starts_with("+++ "))
        || (head.starts_with("+++ ") && line > 0 && start(line - 1).starts_with("--- "));
    let header = ["diff ", "index ", "new file", "deleted file", "similarity ", "rename ", "old mode", "new mode"];
    if head.starts_with("@@") {
        theme.hunk
    } else if file_pair || header.iter().any(|prefix| head.starts_with(prefix)) {
        theme.diff_header
    } else if head.starts_with('+') {
        theme.added
    } else if head.starts_with('-') {
        theme.removed
    } else {
        PLAIN
    }
}

/// Draws the buffer's visible lines. Returns the cell for the terminal's
/// cursor, which insert mode uses for the primary cursor.
fn draw_text(
    grid: &mut Grid,
    ed: &Editor,
    pane: &Client,
    doc: &Document,
    view: &ViewState,
    theme: &Theme,
    text_rows: usize,
) -> Option<(usize, usize)> {
    let text = doc.text.slice(..);
    let len = text.len_chars();
    let cols = grid.cols;
    // A pane too narrow for line numbers shows only text.
    let gutter = Some(gutter_width(line_count(text))).filter(|gutter| gutter + 1 < cols).unwrap_or(0);
    let width = cols - gutter;
    let left = view.left;
    let insert = pane.mode == Mode::Insert;
    // The pane's own cursor steps back while a prompt or picker has the keys.
    let overlay = pane.prompt.is_some() || pane.picker.is_some();
    let ranges = view.selection.ranges();
    let primary = view.selection.primary_index();
    let cursor_of = |index: usize| if insert { ranges[index].head } else { ranges[index].cursor(text) };
    let cursor_line = text.char_to_line(cursor_of(primary).min(len));
    let bottom = last_line(text);
    let mut terminal_cursor = None;

    for row in 0..text_rows {
        let line = view.top + row;
        if line > bottom {
            grid.text(0, row, cols, "~", theme.beyond);
            continue;
        }
        if gutter > 0 {
            let number = format!("{:>1$} ", line + 1, gutter - 1);
            grid.text(0, row, gutter, &number, if line == cursor_line { theme.gutter_current } else { theme.gutter });
        }
        let base = if doc.kind == DocKind::Diff { diff_style(text, line, theme) } else { PLAIN };
        let (start, end) = (line_start(text, line), line_end(text, line));

        // The range that can cover the char being drawn, and its cursor.
        let mut index = ranges.partition_point(|range| range.to() < start);
        let mut cursor = (index < ranges.len()).then(|| cursor_of(index));
        let mut style_at = |pos: usize, x: usize| -> Style {
            while index < ranges.len()
                && ranges[index].to() <= pos
                && !(ranges[index].is_empty() && ranges[index].head == pos)
            {
                index += 1;
                cursor = (index < ranges.len()).then(|| cursor_of(index));
            }
            let Some(range) = ranges.get(index) else { return base };
            let is_primary = index == primary;
            if cursor == Some(pos) {
                if is_primary && insert && !overlay {
                    terminal_cursor = Some((x, row));
                    return base;
                }
                return if is_primary && pane.focused && !overlay { theme.cursor } else { theme.secondary_cursor };
            }
            if range.contains(pos) {
                return Style { bg: Some(if is_primary { theme.primary_selection } else { theme.selection }), ..base };
            }
            base
        };

        // Chars past the right edge are not read, so a very long line costs
        // no more than a short one.
        let shown = (start + (left + width) * 2 + 64).min(end);
        let content = text.slice(start..shown).to_string();
        let (mut pos, mut col) = (start, 0);
        for grapheme in content.graphemes(true) {
            if col >= left + width {
                break;
            }
            let cells = grapheme_width(grapheme, col, ed.tab_width);
            if col + cells > left {
                let x = gutter + col.saturating_sub(left);
                let style = style_at(pos, x);
                if grapheme == "\t" || col < left {
                    // A tab, or the visible half of a cut wide grapheme.
                    grid.fill(x, gutter + (col + cells - left).min(width), row, style);
                } else {
                    grid.put(x, row, cols, grapheme, cells, style);
                }
            }
            col += cells;
            pos += grapheme.chars().count();
        }
        // The line break, or the end of the text, can be selected too.
        if pos == end && col >= left && col < left + width {
            let x = gutter + col - left;
            let style = style_at(end, x);
            if style != base {
                grid.put(x, row, cols, " ", 1, style);
            }
        }
    }
    terminal_cursor
}

fn draw_status(grid: &mut Grid, ed: &Editor, pane: &Client, doc: &Document, view: &ViewState, theme: &Theme, y: usize) {
    let cols = grid.cols;
    let style = if pane.focused { theme.status } else { theme.status_unfocused };
    grid.fill(0, cols, y, style);
    let (label, badge) = match pane.mode {
        Mode::Normal => (" NOR ", theme.normal),
        Mode::Insert => (" INS ", theme.insert),
        Mode::Select => (" SEL ", theme.select),
    };
    let x = grid.text(0, y, cols, label, if pane.focused { badge } else { style });

    let mut name = format!(" {}", doc.name(&ed.cwd));
    if doc.is_modified() {
        name.push_str(" [+]");
    }
    if doc.readonly {
        name.push_str(" [read-only]");
    }

    let text = doc.text.slice(..);
    let range = view.selection.primary();
    let cursor = if pane.mode == Mode::Insert { range.head } else { range.cursor(text) }.min(text.len_chars());
    let line = text.char_to_line(cursor);
    let mut right = String::new();
    // Keys typed so far of a count, a multi-key binding, or a char argument.
    if let Some(count) = pane.count {
        right.push_str(&count.to_string());
    }
    right.push_str(&pane.pending.join(" "));
    if let Some((command, _)) = &pane.awaiting {
        right.push_str(command);
        right.push('…');
    }
    if !right.is_empty() {
        right.push_str("  ");
    }
    if view.selection.len() > 1 {
        let _ = write!(right, "{} sels  ", view.selection.len());
    }
    let _ = write!(right, "{}:{} ", line + 1, cursor - text.line_to_char(line) + 1);

    let right_width = text_width(&right);
    let room = cols.saturating_sub(right_width + 1);
    grid.text(x, y, room, &name, style);
    if x + right_width < cols {
        grid.text(cols - right_width, y, cols, &right, style);
    }
}

/// Draws the last row: the prompt, or else the message. Returns the cell of
/// the prompt's cursor.
fn draw_bottom(grid: &mut Grid, pane: &Client, theme: &Theme, y: usize) -> Option<(usize, usize)> {
    let cols = grid.cols;
    if let Some(prompt) = &pane.prompt {
        let label = prompt.kind.label();
        let mut x = grid.text(0, y, cols, label, PLAIN);
        if label.len() > 1 {
            x += 1;
        }
        // A long input scrolls so that its cursor stays in view.
        let room = cols.saturating_sub(x + 1).max(1);
        let chars: Vec<char> = prompt.input.chars().collect();
        let at = prompt.cursor.min(chars.len());
        let skip = at.saturating_sub(room - 1);
        let before: String = chars[skip..at].iter().collect();
        let after: String = chars[at..].iter().collect();
        let cursor = grid.text(x, y, cols, &before, PLAIN);
        grid.text(cursor, y, cols, &after, PLAIN);
        return Some((cursor.min(cols - 1), y));
    }
    if let Some(picker) = pane.picker.as_ref().filter(|picker| picker.host.is_some()) {
        grid.text(0, y, cols, &format!("Rex is showing the {} picker (esc closes it)", picker.title), PLAIN);
        return None;
    }
    if let Some(message) = &pane.message {
        let line = message.text.lines().next().unwrap_or("");
        grid.text(0, y, cols, line, if message.error { theme.error } else { PLAIN });
    }
    None
}

/// Draws a bordered box with a title in its top border.
fn draw_box(grid: &mut Grid, x0: usize, y0: usize, width: usize, height: usize, title: &str, theme: &Theme) {
    let (x1, y1) = (x0 + width - 1, y0 + height - 1);
    for y in y0..=y1 {
        grid.fill(x0, x1 + 1, y, theme.popup);
        grid.put(x0, y, x1 + 1, "│", 1, theme.popup_border);
        grid.put(x1, y, x1 + 1, "│", 1, theme.popup_border);
    }
    for (y, left, right) in [(y0, "┌", "┐"), (y1, "└", "┘")] {
        for x in x0 + 1..x1 {
            grid.put(x, y, x1, "─", 1, theme.popup_border);
        }
        grid.put(x0, y, x1 + 1, left, 1, theme.popup_border);
        grid.put(x1, y, x1 + 1, right, 1, theme.popup_border);
    }
    if !title.is_empty() && width > 6 {
        let end = grid.text(x0 + 2, y0, x1 - 2, &format!(" {title}"), Style { bold: true, ..theme.popup });
        grid.put(end, y0, x1, " ", 1, theme.popup);
    }
}

/// Writes text whose chars are numbered from `first`, with the chars whose
/// numbers are in `hits` in the matched color. Returns the column after it.
#[allow(clippy::too_many_arguments)]
fn draw_matched(
    grid: &mut Grid,
    x: usize,
    y: usize,
    limit: usize,
    text: &str,
    first: usize,
    hits: &[usize],
    style: Style,
    matched: u8,
) -> usize {
    let (mut x, mut at) = (x, first);
    for grapheme in text.graphemes(true) {
        let width = cell_width(grapheme);
        if x + width > limit {
            break;
        }
        let chars = grapheme.chars().count();
        let hit = (at..at + chars).any(|index| hits.contains(&index));
        grid.put(
            x,
            y,
            limit,
            grapheme,
            width,
            if hit { Style { fg: Some(matched), bold: true, ..style } } else { style },
        );
        x += width;
        at += chars;
    }
    x
}

/// Draws the picker over the text. Returns the cell of its query's cursor.
fn draw_picker(grid: &mut Grid, picker: &Picker, theme: &Theme, text_rows: usize) -> Option<(usize, usize)> {
    let cols = grid.cols;
    // A small pane gives the picker all its room; a large one keeps the
    // text around it in view.
    let width = if cols >= 100 { (cols - 8).min(120) } else { cols };
    let height = if text_rows >= 30 { (text_rows - 4).min(32) } else { text_rows };
    if width < 8 || height < 4 {
        return None;
    }
    let (x0, y0) = ((cols - width) / 2, (text_rows - height) / 2);
    let (x1, y1) = (x0 + width - 1, y0 + height - 1);
    draw_box(grid, x0, y0, width, height, &picker.title, theme);

    let count = format!(" {}/{} ", picker.matches.len(), picker.items.len());
    let count_width = text_width(&count);
    if count_width + 12 < width {
        grid.text(x1 - 1 - count_width, y0, x1, &count, theme.popup);
    }
    let prompt = grid.text(x0 + 2, y0 + 1, x1 - 1, "> ", theme.popup_border);
    let cursor = grid.text(prompt, y0 + 1, x1 - 1, &picker.query, theme.popup);

    let list_top = y0 + 2;
    let list_rows = y1 - list_top;
    if picker.matches.is_empty() {
        grid.text(x0 + 2, list_top, x1 - 1, "no matches", Style { fg: Some(theme.detail), ..theme.popup });
    }
    // The list pages, so the selected row moves and the items stay put.
    let offset = picker.selected / list_rows * list_rows;
    for (at, (item, hits)) in picker.matches.iter().enumerate().skip(offset).take(list_rows) {
        let item = &picker.items[*item];
        let y = list_top + at - offset;
        let style = if at == picker.selected { theme.popup_selected } else { theme.popup };
        if at == picker.selected {
            grid.fill(x0 + 1, x1, y, style);
        }
        let x = draw_matched(grid, x0 + 2, y, x1 - 1, &item.label, 0, hits, style, theme.matched);
        if !item.detail.is_empty() {
            // The query matched against "label detail", one space apart.
            let first = item.label.chars().count() + 1;
            let quiet = if at == picker.selected { style } else { Style { fg: Some(theme.detail), ..style } };
            draw_matched(grid, x + 2, y, x1 - 1, &item.detail, first, hits, quiet, theme.matched);
        }
    }
    Some((cursor, y0 + 1))
}

/// Draws the keys that can follow the keys typed so far.
fn draw_hints(grid: &mut Grid, ed: &Editor, pane: &Client, theme: &Theme, text_rows: usize) {
    let entries = ed.keymap.children(pane.mode, &pane.pending);
    if entries.is_empty() {
        return;
    }
    let key_width = entries.iter().map(|(key, _)| text_width(key)).max().unwrap_or(0);
    let label_width = entries.iter().map(|(_, label)| text_width(label)).max().unwrap_or(0);
    let width = (key_width + label_width + 6).min(grid.cols);
    let height = (entries.len() + 2).min(text_rows);
    if width < 10 || height < 3 {
        return;
    }
    let (x0, y0) = (grid.cols - width, text_rows - height);
    let x1 = x0 + width - 1;
    draw_box(grid, x0, y0, width, height, &pane.pending.join(" "), theme);
    for (row, (key, label)) in entries.iter().take(height - 2).enumerate() {
        let y = y0 + 1 + row;
        grid.text(x0 + 2, y, x1 - 1, key, Style { fg: Some(theme.matched), ..theme.popup });
        grid.text(x0 + 3 + key_width, y, x1 - 1, label, theme.popup);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn control_chars_in_a_buffer_never_reach_the_terminal() {
        // A file that tries to set the terminal's title and ring its bell.
        let hostile = "first\na\x1b]0;owned\x07b\x1b[2Jc\r\x7f\u{9b}31m\n";
        let mut ed = Editor::new(PathBuf::from("/"), PathBuf::from("/nonexistent.sock"));
        let doc = ed.add_doc("evil\x1b[31m", hostile, DocKind::Scratch, false);
        ed.attach(1, 60, 6, "none".to_string(), Some(doc));
        ed.error(1, "boom\x1b]52;c;AAAA\x07");
        let frame = draw(&ed, 1).unwrap();
        let drawn = frame.rows.concat();

        // Every escape sequence left is one the renderer writes itself:
        // a cursor move, a color, or an erase.
        let mut rest = drawn.as_str();
        while let Some(at) = rest.find('\x1b') {
            let sequence = &rest[at + 1..];
            let end = sequence.find(['H', 'm', 'K']).expect("an escape sequence the renderer does not write");
            assert!(sequence.starts_with('['), "unexpected escape sequence: {:?}", &sequence[..end + 1]);
            assert!(sequence[1..end].chars().all(|ch| ch.is_ascii_digit() || ch == ';'));
            rest = &sequence[end + 1..];
        }
        assert!(!drawn.contains(['\x07', '\r', '\x7f', '\u{9b}']));
        // The chars are shown as pictures instead.
        assert!(drawn.contains("a\u{241b}]0;owned\u{2407}b\u{241b}[2Jc\u{240d}\u{2421}\u{fffd}31m"));
        assert!(drawn.contains("evil\u{241b}[31m"));
        assert!(drawn.contains("boom\u{241b}]52;c;AAAA\u{2407}"));
    }

    #[test]
    fn only_changed_rows_are_sent_again() {
        let mut ed = Editor::new(PathBuf::from("/"), PathBuf::from("/nonexistent.sock"));
        let doc = ed.add_doc("[test]", "one\ntwo\nthree\n", DocKind::Scratch, false);
        ed.attach(1, 40, 8, "none".to_string(), Some(doc));
        let before = draw(&ed, 1).unwrap();
        assert!(before.delta(Some(&before)).is_none());

        ed.handle_key(1, "j");
        let after = draw(&ed, 1).unwrap();
        let delta = after.delta(Some(&before)).unwrap();
        // The cursor left row 1 for row 2, and the statusline shows 2:1.
        let rows: Vec<&str> = ["\x1b[1;1H", "\x1b[2;1H", "\x1b[3;1H", "\x1b[7;1H"]
            .into_iter()
            .filter(|row| delta.contains(row))
            .collect();
        assert_eq!(rows, ["\x1b[1;1H", "\x1b[2;1H", "\x1b[7;1H"]);
    }
}
