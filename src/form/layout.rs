//! The form's layout, as a pure function of the form and the screen area: [`plan`] says where every row, button and
//! hint goes, which drawing paints and the mouse handler hits. Also the text layout both need: wrapping a multi-line
//! text into screen rows and mapping between a place in the text and a place on screen.

use super::{Body, Focus, Form};
use ratatui::layout::Rect;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The popup's widest extent, in columns.
pub const MAX_WIDTH: u16 = 100;
/// Rows a multi-line text shows (fewer on a short terminal).
pub const MULTI_ROWS: usize = 6;
/// Rows a list shows, its "add" row included.
pub const LIST_ROWS: usize = 6;
/// Lines of help under a field, and of its error.
const HELP_LINES: usize = 3;
const ERROR_LINES: usize = 2;
/// Columns left of a field's content: the focus mark and a space.
pub const GUTTER: u16 = 2;
/// Rows the popup keeps for itself: the two borders and the blank row, hint and buttons.
const CHROME: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Ok,
    Cancel,
}

/// What a row of the form is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowKind {
    /// A field's label.
    Label,
    /// A row of a field's input: the `n`th of those shown.
    Input(usize),
    /// The `n`th line of a field's help.
    Help(usize),
    /// The `n`th line of a field's error.
    Error(usize),
    Gap,
}

/// A row of the form that is on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRow {
    pub y: u16,
    /// The whole row, focus mark included.
    pub rect: Rect,
    /// Where the field's own content goes.
    pub content: Rect,
    pub field: usize,
    pub kind: RowKind,
}

/// What a click landed on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Button(Button),
    /// A field's label, help, error or gutter.
    Field(usize),
    /// The `row`th input row of a field, `col` columns into its content.
    Input {
        field: usize,
        row: usize,
        col: u16,
    },
}

/// Everything the popup shows or can be clicked on, in a terminal of a given size.
#[derive(Clone, Debug)]
pub struct Plan {
    /// The popup, border included.
    pub outer: Rect,
    /// Inside the border.
    pub inner: Rect,
    /// The rows of the fields: a viewport onto `total_rows` rows starting at `scroll`.
    pub body: Rect,
    pub content_width: u16,
    pub rows: Vec<PlanRow>,
    pub scroll: usize,
    pub total_rows: usize,
    /// The first row shown of each field's own scrolling input (a multi-line text, a list); 0 for the rest.
    pub tops: Vec<usize>,
    /// A multi-line text's wrapped rows, by field.
    pub wrapped: Vec<Option<Vec<WRow>>>,
    /// The help and error lines of each field, wrapped.
    pub help: Vec<Vec<String>>,
    pub errors: Vec<Vec<String>>,
    pub hint: Option<Rect>,
    pub buttons: [(Button, Rect); 2],
    pub more_above: bool,
    pub more_below: bool,
}

impl Plan {
    /// What is at (`column`, `row`), if anything on the form.
    pub fn hit(&self, column: u16, row: u16) -> Option<Hit> {
        let at = |r: Rect| crate::view::Geometry::contains(r, column, row);
        if let Some((button, _)) = self.buttons.iter().find(|(_, r)| at(*r)) {
            return Some(Hit::Button(*button));
        }
        let found = self.rows.iter().find(|r| at(r.rect))?;
        Some(match found.kind {
            RowKind::Input(k) if at(found.content) => Hit::Input {
                field: found.field,
                row: k,
                col: column - found.content.x,
            },
            _ => Hit::Field(found.field),
        })
    }

    /// Whether (`column`, `row`) is on the popup at all.
    pub fn contains(&self, column: u16, row: u16) -> bool {
        crate::view::Geometry::contains(self.outer, column, row)
    }
}

// -- text layout --------------------------------------------------------------

/// One grapheme cluster of a line: where it starts (in `char`s, as the editor counts), how many `char`s, and its width.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cluster {
    pub at: usize,
    pub len: usize,
    pub width: usize,
    pub text: String,
}

pub fn clusters(line: &str) -> Vec<Cluster> {
    let mut at = 0;
    line.graphemes(true)
        .map(|g| {
            let len = g.chars().count();
            let c = Cluster {
                at,
                len,
                width: g.width(),
                text: g.to_string(),
            };
            at += len;
            c
        })
        .collect()
}

/// A screen row of a wrapped text: the characters `from..to` of line `line`. `last` is true for the last row of its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WRow {
    pub line: usize,
    pub from: usize,
    pub to: usize,
    pub last: bool,
}

/// `lines` broken into rows at most `width` columns wide, at a space where there is one and inside a word that is
/// longer than a row. An empty line is one empty row.
pub fn wrap_lines(lines: &[String], width: usize) -> Vec<WRow> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for (line, text) in lines.iter().enumerate() {
        let cl = clusters(text);
        if cl.is_empty() {
            rows.push(WRow {
                line,
                from: 0,
                to: 0,
                last: true,
            });
            continue;
        }
        let mut start = 0;
        while start < cl.len() {
            let (mut used, mut end, mut space) = (0, start, None);
            while end < cl.len() {
                let w = cl[end].width;
                if used + w > width && end > start {
                    break;
                }
                used += w;
                end += 1;
                if cl[end - 1].text == " " {
                    space = Some(end);
                }
            }
            if end < cl.len()
                && let Some(after) = space.filter(|a| *a > start)
            {
                end = after;
            }
            rows.push(WRow {
                line,
                from: cl[start].at,
                to: cl[end - 1].at + cl[end - 1].len,
                last: end == cl.len(),
            });
            start = end;
        }
    }
    if rows.is_empty() {
        rows.push(WRow {
            line: 0,
            from: 0,
            to: 0,
            last: true,
        });
    }
    rows
}

/// The display width of characters `from..to` of `line`.
fn width_between(line: &str, from: usize, to: usize) -> usize {
    line.chars()
        .skip(from)
        .take(to.saturating_sub(from))
        .collect::<String>()
        .width()
}

/// The screen row and column (within the row) of the cursor `(line, col)`.
pub fn cursor_at(rows: &[WRow], lines: &[String], (line, col): (usize, usize)) -> (usize, usize) {
    let mut last_of_line = None;
    for (r, row) in rows.iter().enumerate() {
        if row.line != line {
            continue;
        }
        last_of_line = Some(r);
        if col >= row.from && (col < row.to || row.last) {
            return (r, width_between(&lines[line], row.from, col.min(row.to)));
        }
    }
    match last_of_line {
        Some(r) => (
            r,
            width_between(&lines[line], rows[r].from, col.min(rows[r].to)),
        ),
        None => (0, 0),
    }
}

/// The place `(line, col)` in the text at column `x` of screen row `r`.
pub fn char_at(rows: &[WRow], lines: &[String], r: usize, x: usize) -> (usize, usize) {
    let Some(row) = rows.get(r.min(rows.len().saturating_sub(1))) else {
        return (0, 0);
    };
    let mut used = 0;
    let mut last = row.from;
    if let Some(text) = lines.get(row.line) {
        for c in clusters(text)
            .into_iter()
            .filter(|c| c.at >= row.from && c.at < row.to)
        {
            if x < used + c.width {
                return (row.line, c.at);
            }
            used += c.width;
            last = c.at;
        }
    }
    // Beyond the end: the end of the line, or the last character of a row that goes on in the next.
    (row.line, if row.last { row.to } else { last })
}

/// A cluster set down on a row: its character index, text, width and column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    pub at: usize,
    pub text: String,
    pub width: usize,
    pub x: usize,
}

/// The clusters of characters `from..to` of `line` that fit in `room` columns after the first `skip` columns. The
/// second answer is whether any did not fit.
pub fn place(line: &str, from: usize, to: usize, skip: usize, room: usize) -> (Vec<Placed>, bool) {
    let mut out = Vec::new();
    let mut col = 0;
    let mut cut = false;
    for c in clusters(line)
        .into_iter()
        .filter(|c| c.at >= from && c.at < to)
    {
        let start = col;
        col += c.width;
        if start < skip {
            continue;
        }
        let x = start - skip;
        if x + c.width > room {
            cut = true;
            break;
        }
        if c.width > 0 {
            out.push(Placed {
                at: c.at,
                text: c.text,
                width: c.width,
                x,
            });
        }
    }
    (out, cut)
}

/// How many columns of a single-line text scroll off to the left so that the cursor at `col` stays in `room` columns.
pub fn window_skip(line: &str, col: usize, room: usize) -> usize {
    let x = width_between(line, 0, col);
    if room > 0 && x >= room {
        x + 1 - room
    } else {
        0
    }
}

/// The character of a single-line `line` at column `x` of a row that skips `skip` columns.
pub fn char_in_window(line: &str, skip: usize, x: usize) -> usize {
    let target = x + skip;
    let mut col = 0;
    let mut end = 0;
    for c in clusters(line) {
        if target < col + c.width {
            return c.at;
        }
        col += c.width;
        end = c.at + c.len;
    }
    end
}

/// Break `text` into at most `max` lines of at most `width` columns, the last ending in "…" when there was more.
fn wrap_capped(text: &str, width: usize, max: usize) -> Vec<String> {
    let mut lines = crate::sign_in_modal::wrap(text, width);
    if lines.len() > max {
        lines.truncate(max);
        if let Some(last) = lines.last_mut() {
            let keep = width.saturating_sub(1);
            let mut cut = String::new();
            for c in last.chars() {
                if cut.width() + c.to_string().width() > keep {
                    break;
                }
                cut.push(c);
            }
            cut.push('…');
            *last = cut;
        }
    }
    lines
}

/// Keep `caret` inside the `shown` rows that start at `top`, of `total`.
pub fn follow(top: usize, caret: usize, shown: usize, total: usize) -> usize {
    let shown = shown.max(1);
    let mut top = top.min(total.saturating_sub(shown));
    if caret < top {
        top = caret;
    } else if caret >= top + shown {
        top = caret + 1 - shown;
    }
    top.min(total.saturating_sub(shown))
}

// -- the plan -------------------------------------------------------------------

/// Where everything of `form` goes in `area`.
pub fn plan(form: &Form, area: Rect) -> Plan {
    // The same arithmetic as `ui::popup`'s callers: a four-column margin, then inside the border a one-column margin.
    let width = area.width.saturating_sub(4).clamp(1, MAX_WIDTH);
    let w = width.min(area.width.saturating_sub(2));
    let max_h = usize::from(area.height.saturating_sub(2));
    let text_w = w.saturating_sub(4);
    let cw = text_w.saturating_sub(GUTTER);
    let n = form.fields.len();

    let body_max = max_h.saturating_sub(CHROME).max(1);
    let box_rows = MULTI_ROWS.min(body_max.saturating_sub(1).max(1));

    let mut tops = vec![0; n];
    let mut wrapped: Vec<Option<Vec<WRow>>> = vec![None; n];
    let mut help = vec![Vec::new(); n];
    let mut errors = vec![Vec::new(); n];
    // Every row of every field, with the field it belongs to; where each field starts and the row its caret is on.
    let mut virt: Vec<(usize, RowKind)> = Vec::new();
    let mut spans: Vec<(usize, usize)> = vec![(0, 0); n];
    let mut caret_row = vec![0usize; n];

    if cw > 0 {
        let cwu = usize::from(cw);
        for (i, field) in form.fields.iter().enumerate() {
            if i > 0 {
                virt.push((i, RowKind::Gap));
            }
            let start = virt.len();
            let focused = form.focus == Focus::Field(i);
            if !field.is_checkbox() {
                virt.push((i, RowKind::Label));
            }
            let (shown, caret_in) = match &field.body {
                Body::Text {
                    ed,
                    multi: true,
                    top,
                    ..
                } => {
                    let rows = wrap_lines(ed.lines(), cwu);
                    let (cursor_row, _) = cursor_at(&rows, ed.lines(), ed.cursor());
                    tops[i] = if focused {
                        follow(*top, cursor_row, box_rows, rows.len())
                    } else {
                        (*top).min(rows.len().saturating_sub(box_rows))
                    };
                    let caret = cursor_row.saturating_sub(tops[i]).min(box_rows - 1);
                    wrapped[i] = Some(rows);
                    (box_rows, caret)
                }
                Body::List {
                    items, sel, top, ..
                } => {
                    let total = items.len() + 1;
                    let shown = total.min(LIST_ROWS);
                    tops[i] = if focused {
                        follow(*top, *sel, shown, total)
                    } else {
                        (*top).min(total.saturating_sub(shown))
                    };
                    (shown, sel.saturating_sub(tops[i]).min(shown - 1))
                }
                _ => (1, 0),
            };
            let input_start = virt.len();
            virt.extend((0..shown).map(|k| (i, RowKind::Input(k))));
            caret_row[i] = input_start + caret_in;
            if let Some(text) = &field.help {
                help[i] = wrap_capped(text, cwu, HELP_LINES);
                virt.extend((0..help[i].len()).map(|k| (i, RowKind::Help(k))));
            }
            if form.error_shown(field)
                && let Some(text) = &field.error
            {
                errors[i] = wrap_capped(text, cwu, ERROR_LINES);
                virt.extend((0..errors[i].len()).map(|k| (i, RowKind::Error(k))));
            }
            spans[i] = (start, virt.len());
        }
    }
    let total = virt.len();

    // A blank row between each border and what is shown, but only when the screen has the rows to spare: padding never
    // makes a form scroll that would have fitted.
    let pad_v = usize::from(max_h >= total + CHROME + 2);
    let h = (total + CHROME + 2 * pad_v).min(max_h);
    let h = u16::try_from(h).unwrap_or(u16::MAX);
    let outer = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h.min(area.height),
    };
    let raw_inner = Rect {
        x: outer.x + 1.min(outer.width),
        y: outer.y + 1.min(outer.height),
        width: outer.width.saturating_sub(2),
        height: outer.height.saturating_sub(2),
    };
    let pad_v = u16::try_from(pad_v).unwrap_or(0);
    let inner = Rect {
        y: raw_inner.y + pad_v,
        height: raw_inner.height.saturating_sub(2 * pad_v),
        ..raw_inner
    };
    let ih = usize::from(inner.height);
    let has_buttons = ih >= 1;
    let has_hint = ih >= 3;
    let has_gap = ih >= 4;
    let body_h = ih - usize::from(has_buttons) - usize::from(has_hint) - usize::from(has_gap);
    let text = Rect {
        x: inner.x + 1.min(inner.width),
        width: inner.width.saturating_sub(2),
        ..inner
    };
    let body = Rect {
        height: u16::try_from(body_h).unwrap_or(0),
        ..text
    };
    let vh = body_h;

    // The scroll: where it was, kept in range and, while it follows the focus, kept on the focused field (or, when the
    // field is taller than the view, on the caret).
    let max_scroll = total.saturating_sub(vh);
    let mut scroll = form.scroll.min(max_scroll);
    if form.follow
        && let Focus::Field(i) = form.focus
        && i < n
        && vh > 0
    {
        let (a, b) = spans[i];
        let (a, b) = if b - a <= vh {
            (a, b)
        } else {
            (caret_row[i], caret_row[i] + 1)
        };
        if a < scroll {
            scroll = a;
        } else if b > scroll + vh {
            scroll = b - vh;
        }
        scroll = scroll.min(max_scroll);
    }

    let mut rows = Vec::new();
    if cw > 0 {
        for (v, (field, kind)) in virt.iter().enumerate().skip(scroll).take(vh) {
            if *kind == RowKind::Gap {
                continue;
            }
            let y = body.y + u16::try_from(v - scroll).unwrap_or(0);
            let rect = Rect {
                y,
                height: 1,
                ..body
            };
            rows.push(PlanRow {
                y,
                rect,
                content: Rect {
                    x: body.x + GUTTER,
                    width: cw,
                    ..rect
                },
                field: *field,
                kind: *kind,
            });
        }
    }

    let row_y = inner.bottom().saturating_sub(1);
    let hint = has_hint.then(|| Rect {
        y: inner.bottom().saturating_sub(2),
        height: 1,
        ..text
    });
    let mut x = text.x;
    let buttons = [Button::Ok, Button::Cancel].map(|button| {
        let label = match button {
            Button::Ok => form.ok_label.as_str(),
            Button::Cancel => form.cancel_label.as_str(),
        };
        let width = if has_buttons {
            u16::try_from(button_text(label, button).width())
                .unwrap_or(u16::MAX)
                .min(text.right().saturating_sub(x))
        } else {
            0
        };
        let rect = Rect {
            x,
            y: row_y,
            width,
            height: u16::from(has_buttons && width > 0),
        };
        x = x.saturating_add(width + 2);
        (button, rect)
    });

    Plan {
        outer,
        inner,
        body,
        content_width: cw,
        rows,
        scroll,
        total_rows: total,
        tops,
        wrapped,
        help,
        errors,
        hint,
        buttons,
        more_above: scroll > 0,
        more_below: scroll + vh < total,
    }
}

/// The key named on a button.
pub fn hotkey(button: Button) -> &'static str {
    match button {
        Button::Ok => "Ctrl-S",
        Button::Cancel => "Esc",
    }
}

/// What a button says: its label and the key that does the same.
pub fn button_text(label: &str, button: Button) -> String {
    format!(" {label} ({}) ", hotkey(button))
}
