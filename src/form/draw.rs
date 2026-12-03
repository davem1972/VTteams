//! Drawing a [`Form`]: a read-only walk over [`Form::plan`]. Nothing here is outside the popup's border, and every string
//! is written with the control characters taken out, so the form can never put an escape sequence in a cell.

use super::layout::{self, Button, Plan, PlanRow, RowKind, button_text};
use super::{Body, Field, Focus, Form};
use crate::editor::{Keymap, Mode, Selection};
use crate::theme::{
    BG, CHIP_BG, CODE_BG, DIM, ERR, LINK, OK, PANEL_BG, POPUP_SEL_BG, SUBTLE, TEXT, WARN, gradient,
};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Draw `form` as a popup centred in `area`, and put the cursor in the text field being edited.
pub fn draw(frame: &mut Frame<'_>, form: &Form, area: Rect) {
    let plan = form.plan(area);
    let outer = plan.outer.intersection(area);
    if outer.width < 2 || outer.height < 2 {
        return;
    }
    frame.render_widget(Clear, outer);
    let title = fit(&form.title, usize::from(outer.width.saturating_sub(4)));
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(gradient(0.6)))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(title, Style::new().fg(gradient(0.3)).bold()),
            Span::raw(" "),
        ]))
        .style(Style::new().bg(PANEL_BG));
    frame.render_widget(block, outer);

    let bounds = plan.inner.intersection(outer);
    let buf = frame.buffer_mut();
    for row in &plan.rows {
        draw_row(buf, bounds, form, &plan, row);
    }
    let edge = plan.inner.right().saturating_sub(1);
    if plan.more_above {
        put(buf, bounds, edge, plan.body.y, "▲", Style::new().fg(SUBTLE));
    }
    if plan.more_below {
        put(
            buf,
            bounds,
            edge,
            plan.body.bottom().saturating_sub(1),
            "▼",
            Style::new().fg(SUBTLE),
        );
    }
    if let Some(hint) = plan.hint {
        put(
            buf,
            bounds,
            hint.x,
            hint.y,
            &fit(&form.hint(), usize::from(hint.width)),
            Style::new().fg(DIM),
        );
    }
    draw_buttons(buf, bounds, form, &plan);
    if let Some(at) = cursor_position(form, &plan)
        && plan.body.contains(at)
    {
        frame.set_cursor_position(at);
    }
}

/// Write `text` at (`x`, `y`) if that is inside `bounds` (and the buffer), clipped to `bounds`, control characters
/// removed.
fn put(buf: &mut Buffer, bounds: Rect, x: u16, y: u16, text: &str, style: Style) {
    let bounds = bounds.intersection(buf.area);
    if x < bounds.x || x >= bounds.right() || y < bounds.y || y >= bounds.bottom() {
        return;
    }
    let safe: String = text.chars().filter(|c| !c.is_control()).collect();
    buf.set_stringn(x, y, safe, usize::from(bounds.right() - x), style);
}

/// Give every cell of `rect` (inside `bounds`) `style`.
fn paint(buf: &mut Buffer, bounds: Rect, rect: Rect, style: Style) {
    let r = rect.intersection(bounds).intersection(buf.area);
    if r.width > 0 && r.height > 0 {
        buf.set_style(r, style);
    }
}

/// `text` cut to `width` columns, with "…" where it was cut.
fn fit(text: &str, width: usize) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    if text.width() <= width {
        return text;
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    if width > 0 {
        out.push('…');
    }
    out
}

fn selected(sel: Option<Selection>, line: usize, at: usize) -> bool {
    let Some((start, end, linewise)) = sel else {
        return false;
    };
    if linewise {
        return (start.0..=end.0).contains(&line);
    }
    (line, at) >= start && (line, at) <= end
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Normal => "NORMAL",
        Mode::Insert => "INSERT",
        Mode::Visual => "VISUAL",
        Mode::VisualLine => "V-LINE",
    }
}

fn draw_row(buf: &mut Buffer, bounds: Rect, form: &Form, plan: &Plan, row: &PlanRow) {
    let field = &form.fields[row.field];
    let focused = form.focus == Focus::Field(row.field);
    let failing = form.error_shown(field);
    let cw = usize::from(row.content.width);
    match row.kind {
        RowKind::Gap => {}
        RowKind::Label => {
            mark(buf, bounds, row, focused, failing);
            let style = if focused {
                Style::new().fg(gradient(0.3)).bold()
            } else {
                Style::new().fg(TEXT).bold()
            };
            put(
                buf,
                bounds,
                row.content.x,
                row.y,
                &fit(&field.label, cw),
                style,
            );
            if focused {
                draw_status(buf, bounds, form, plan, row, field);
            }
        }
        RowKind::Help(k) => {
            let text = plan.help[row.field].get(k).map_or("", String::as_str);
            put(
                buf,
                bounds,
                row.content.x,
                row.y,
                text,
                Style::new().fg(SUBTLE),
            );
        }
        RowKind::Error(k) => {
            let text = plan.errors[row.field].get(k).map_or("", String::as_str);
            put(
                buf,
                bounds,
                row.content.x,
                row.y,
                text,
                Style::new().fg(ERR),
            );
        }
        RowKind::Input(k) => {
            mark(buf, bounds, row, focused, failing);
            let bg = if focused { CHIP_BG } else { CODE_BG };
            match &field.body {
                Body::Text { ed, multi, .. } => {
                    paint(buf, bounds, row.content, Style::new().bg(bg));
                    let sel = if focused { ed.selection() } else { None };
                    if *multi {
                        let top = plan.tops[row.field];
                        let Some(wr) = plan.wrapped[row.field]
                            .as_ref()
                            .and_then(|r| r.get(top + k))
                        else {
                            return;
                        };
                        let line = ed.lines().get(wr.line).map_or("", String::as_str);
                        let (cells, _) = layout::place(line, wr.from, wr.to, 0, cw);
                        draw_cells(buf, bounds, row, &cells, wr.line, sel, bg);
                    } else {
                        let line = ed.lines().first().map_or("", String::as_str);
                        draw_line(
                            buf,
                            bounds,
                            row,
                            line,
                            if focused { Some(ed.cursor().1) } else { None },
                            sel,
                            bg,
                        );
                        // While nothing is typed, what the field is when left empty is shown, dimmed.
                        if line.is_empty()
                            && let Some(hint) = &field.placeholder
                        {
                            put(
                                buf,
                                bounds,
                                row.content.x,
                                row.y,
                                &fit(hint, cw),
                                Style::new().fg(DIM).bg(bg),
                            );
                        }
                    }
                }
                Body::Choice { options, selected } => {
                    paint(buf, bounds, row.content, Style::new().bg(bg));
                    draw_choice(buf, bounds, row, options, *selected, focused, bg);
                }
                Body::Check { on } => {
                    let style = if focused {
                        Style::new().fg(TEXT).bg(CHIP_BG).bold()
                    } else {
                        Style::new().fg(TEXT)
                    };
                    paint(buf, bounds, row.content, style);
                    let boxed = format!("[{}] {}", if *on { "x" } else { " " }, field.label);
                    put(buf, bounds, row.content.x, row.y, &fit(&boxed, cw), style);
                }
                Body::List {
                    items, sel, edit, ..
                } => {
                    let index = plan.tops[row.field] + k;
                    draw_list_row(buf, bounds, row, items, index, *sel, edit.as_ref(), focused);
                }
            }
        }
    }
}

/// The focus mark in the gutter: the field's colour, or red when it has an error to show.
fn mark(buf: &mut Buffer, bounds: Rect, row: &PlanRow, focused: bool, failing: bool) {
    let colour = if failing {
        ERR
    } else if focused {
        gradient(0.5)
    } else {
        return;
    };
    put(buf, bounds, row.rect.x, row.y, "▌", Style::new().fg(colour));
}

/// On a focused text field's label row, right-aligned: vim's mode with what is pending, or the row of a long text.
fn draw_status(
    buf: &mut Buffer,
    bounds: Rect,
    form: &Form,
    plan: &Plan,
    row: &PlanRow,
    field: &Field,
) {
    let Body::Text { ed, multi, .. } = &field.body else {
        return;
    };
    let mut text = String::new();
    if form.keymap == Keymap::Vim {
        text.push_str(&format!(" {} ", mode_name(ed.mode())));
        let pending = ed.pending();
        if !pending.is_empty() {
            text.push_str(&format!("{pending} "));
        }
        if let Some(cmd) = ed.command_line() {
            text.push_str(&format!(":{cmd} "));
        }
    } else if *multi && let Some(rows) = plan.wrapped[row.field].as_ref() {
        let (r, _) = layout::cursor_at(rows, ed.lines(), ed.cursor());
        text = format!(" {}/{} ", r + 1, rows.len());
    }
    let w = text.width();
    let label = field.label.width();
    let cw = usize::from(row.content.width);
    if text.is_empty() || label + 1 + w > cw {
        return;
    }
    let x = row
        .content
        .right()
        .saturating_sub(u16::try_from(w).unwrap_or(0));
    let style = if form.keymap == Keymap::Vim {
        Style::new()
            .fg(BG)
            .bg(match ed.mode() {
                Mode::Insert => OK,
                Mode::Normal => LINK,
                _ => WARN,
            })
            .bold()
    } else {
        Style::new().fg(DIM)
    };
    put(buf, bounds, x, row.y, &text, style);
}

/// A single-line text: from its start, or (`cursor` given) scrolled so that the cursor shows.
fn draw_line(
    buf: &mut Buffer,
    bounds: Rect,
    row: &PlanRow,
    line: &str,
    cursor: Option<usize>,
    sel: Option<Selection>,
    bg: ratatui::style::Color,
) {
    let cw = usize::from(row.content.width);
    let skip = cursor.map_or(0, |c| layout::window_skip(line, c, cw));
    let end = line.chars().count();
    let (mut cells, cut) = layout::place(line, 0, end, skip, cw);
    let ellipsis = cut && cursor.is_none();
    if ellipsis {
        cells = layout::place(line, 0, end, 0, cw.saturating_sub(1)).0;
    }
    draw_cells(buf, bounds, row, &cells, 0, sel, bg);
    if ellipsis {
        put(
            buf,
            bounds,
            row.content.right().saturating_sub(1),
            row.y,
            "…",
            Style::new().fg(SUBTLE).bg(bg),
        );
    }
}

fn draw_cells(
    buf: &mut Buffer,
    bounds: Rect,
    row: &PlanRow,
    cells: &[layout::Placed],
    line: usize,
    sel: Option<Selection>,
    bg: ratatui::style::Color,
) {
    for c in cells {
        let style = if selected(sel, line, c.at) {
            Style::new().fg(TEXT).bg(POPUP_SEL_BG)
        } else {
            Style::new().fg(TEXT).bg(bg)
        };
        put(
            buf,
            bounds,
            row.content.x + u16::try_from(c.x).unwrap_or(0),
            row.y,
            &c.text,
            style,
        );
    }
}

fn draw_choice(
    buf: &mut Buffer,
    bounds: Rect,
    row: &PlanRow,
    options: &[String],
    chosen: Option<usize>,
    focused: bool,
    bg: ratatui::style::Color,
) {
    let cw = usize::from(row.content.width);
    let arrows = if focused {
        Style::new().fg(gradient(0.5)).bg(bg).bold()
    } else {
        Style::new().fg(SUBTLE).bg(bg)
    };
    put(buf, bounds, row.content.x, row.y, "‹", arrows);
    put(
        buf,
        bounds,
        row.content.right().saturating_sub(1),
        row.y,
        "›",
        arrows,
    );
    let Some(value) = chosen.and_then(|i| options.get(i)) else {
        put(
            buf,
            bounds,
            row.content.x + 2,
            row.y,
            &fit("(no choices)", cw.saturating_sub(4)),
            Style::new().fg(DIM).bg(bg),
        );
        return;
    };
    let count = format!("{}/{}", chosen.map_or(0, |c| c + 1), options.len());
    let room = cw.saturating_sub(4);
    let show_count = value.width() + 1 + count.width() <= room;
    put(
        buf,
        bounds,
        row.content.x + 2,
        row.y,
        &fit(value, room),
        Style::new().fg(TEXT).bg(bg).add_modifier(if focused {
            Modifier::BOLD
        } else {
            Modifier::empty()
        }),
    );
    if show_count {
        let x = row
            .content
            .right()
            .saturating_sub(2 + u16::try_from(count.width()).unwrap_or(0));
        put(buf, bounds, x, row.y, &count, Style::new().fg(DIM).bg(bg));
    }
}

/// The columns the number of an entry takes in a list of `len` entries ("12. ").
fn number_width(len: usize) -> usize {
    len.max(1).to_string().len() + 2
}

#[allow(clippy::too_many_arguments)]
fn draw_list_row(
    buf: &mut Buffer,
    bounds: Rect,
    row: &PlanRow,
    items: &[String],
    index: usize,
    sel: usize,
    edit: Option<&super::Entry>,
    focused: bool,
) {
    let cw = usize::from(row.content.width);
    let here = focused && sel == index;
    let bg = if here { POPUP_SEL_BG } else { CODE_BG };
    paint(buf, bounds, row.content, Style::new().bg(bg));
    if index > items.len() {
        return;
    }
    if index == items.len() {
        let style = Style::new().fg(if here { TEXT } else { OK }).bg(bg);
        put(
            buf,
            bounds,
            row.content.x,
            row.y,
            &fit("+ Add an entry", cw),
            style,
        );
        return;
    }
    let pw = number_width(items.len());
    if cw < pw + 4 {
        put(
            buf,
            bounds,
            row.content.x,
            row.y,
            &fit(&items[index], cw),
            Style::new().fg(TEXT).bg(bg),
        );
        return;
    }
    let number = format!("{:>w$}. ", index + 1, w = pw - 2);
    put(
        buf,
        bounds,
        row.content.x,
        row.y,
        &number,
        Style::new().fg(DIM).bg(bg),
    );
    // The room for the entry: after its number, and before the remove mark when it has one.
    let text_x = row.content.x + u16::try_from(pw).unwrap_or(0);
    let editing = edit.filter(|e| e.index == index);
    let room = cw - pw - if editing.is_some() { 0 } else { 2 };
    let sub = PlanRow {
        content: Rect {
            x: text_x,
            width: u16::try_from(room).unwrap_or(0),
            ..row.content
        },
        ..row.clone()
    };
    if let Some(entry) = editing {
        paint(buf, bounds, sub.content, Style::new().bg(CHIP_BG));
        let line = entry.ed.lines().first().map_or("", String::as_str);
        draw_line(
            buf,
            bounds,
            &sub,
            line,
            Some(entry.ed.cursor().1),
            entry.ed.selection(),
            CHIP_BG,
        );
        return;
    }
    draw_line(buf, bounds, &sub, &items[index], None, None, bg);
    put(
        buf,
        bounds,
        row.content.right().saturating_sub(1),
        row.y,
        "✕",
        Style::new().fg(SUBTLE).bg(bg),
    );
}

fn draw_buttons(buf: &mut Buffer, bounds: Rect, form: &Form, plan: &Plan) {
    for (button, rect) in &plan.buttons {
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        let (label, base) = match button {
            Button::Ok if form.is_valid() => (
                form.ok_label.as_str(),
                Style::new().fg(BG).bg(gradient(0.5)).bold(),
            ),
            Button::Ok => (form.ok_label.as_str(), Style::new().fg(DIM).bg(CHIP_BG)),
            Button::Cancel => (
                form.cancel_label.as_str(),
                Style::new().fg(TEXT).bg(CHIP_BG),
            ),
        };
        let has_focus = matches!(
            (button, form.focus),
            (Button::Ok, Focus::Ok) | (Button::Cancel, Focus::Cancel)
        );
        let style = if has_focus {
            base.add_modifier(Modifier::REVERSED)
        } else {
            base
        };
        paint(buf, bounds, *rect, style);
        put(
            buf,
            bounds,
            rect.x,
            rect.y,
            &button_text(label, *button),
            style,
        );
    }
}

/// Where the terminal's cursor goes: in the text field (or list entry) being edited, if the cursor is on screen.
pub fn cursor_position(form: &Form, plan: &Plan) -> Option<Position> {
    let Focus::Field(f) = form.focus else {
        return None;
    };
    let cw = usize::from(plan.content_width);
    let place = |row: &PlanRow, x: usize| -> Option<Position> {
        if x >= usize::from(row.content.width) {
            return None;
        }
        Some(Position {
            x: row.content.x + u16::try_from(x).ok()?,
            y: row.y,
        })
    };
    match &form.fields.get(f)?.body {
        Body::Text { ed, multi, .. } => {
            if *multi {
                let rows = plan.wrapped[f].as_ref()?;
                let (r, x) = layout::cursor_at(rows, ed.lines(), ed.cursor());
                let k = r.checked_sub(plan.tops[f])?;
                let row = plan
                    .rows
                    .iter()
                    .find(|p| p.field == f && p.kind == RowKind::Input(k))?;
                place(row, x)
            } else {
                let row = plan
                    .rows
                    .iter()
                    .find(|p| p.field == f && p.kind == RowKind::Input(0))?;
                let line = ed.lines().first().map_or("", String::as_str);
                let col = ed.cursor().1;
                let skip = layout::window_skip(line, col, cw);
                let x = line_width(line, col).checked_sub(skip)?;
                place(row, x)
            }
        }
        Body::List {
            items,
            top: _,
            edit: Some(entry),
            ..
        } => {
            let k = entry.index.checked_sub(plan.tops[f])?;
            let row = plan
                .rows
                .iter()
                .find(|p| p.field == f && p.kind == RowKind::Input(k))?;
            let pw = number_width(items.len());
            let room = cw.checked_sub(pw)?;
            let line = entry.ed.lines().first().map_or("", String::as_str);
            let col = entry.ed.cursor().1;
            let skip = layout::window_skip(line, col, room);
            let x = line_width(line, col).checked_sub(skip)? + pw;
            place(row, x).filter(|_| x < pw + room)
        }
        _ => None,
    }
}

fn line_width(line: &str, col: usize) -> usize {
    line.chars().take(col).collect::<String>().width()
}
