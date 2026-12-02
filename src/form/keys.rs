//! Keys, paste and mouse for [`Form`]: what each does in each kind of field, and how focus moves.

use super::layout::{self, Button, Hit};
use super::{
    Body, ENTRY_MAX_CHARS, Entry, Focus, Form, FormEvent, MAX_ITEMS, char_count, sanitize,
};
use crate::editor::{Editor, EditorAction, Keymap, Mode};
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

/// Rows one turn of the wheel moves the form.
const WHEEL_ROWS: isize = 3;

/// A key as the form reads it: whether Ctrl or Alt are down (a shortcut, not typing) and whether Shift is.
struct Mods {
    ctrl: bool,
    alt: bool,
    shift: bool,
}

impl Mods {
    fn of(key: &KeyEvent) -> Self {
        let m = key.modifiers;
        Self {
            ctrl: m.contains(KeyModifiers::CONTROL),
            alt: m.contains(KeyModifiers::ALT),
            shift: m.contains(KeyModifiers::SHIFT),
        }
    }

    /// Neither Ctrl nor Alt: an ordinary key.
    fn plain(&self) -> bool {
        !self.ctrl && !self.alt
    }
}

impl Form {
    fn vim(&self) -> bool {
        self.keymap == Keymap::Vim
    }

    // -- focus ----------------------------------------------------------------

    fn stops(&self) -> usize {
        self.fields.len() + 2
    }

    pub(super) fn stop_index(&self) -> usize {
        match self.focus {
            Focus::Field(i) => i,
            Focus::Ok => self.fields.len(),
            Focus::Cancel => self.fields.len() + 1,
        }
    }

    fn stop(&self, index: usize) -> Focus {
        match index {
            i if i < self.fields.len() => Focus::Field(i),
            i if i == self.fields.len() => Focus::Ok,
            _ => Focus::Cancel,
        }
    }

    /// Move to the next (`1`) or previous (`-1`) stop, round the ring of fields and buttons.
    pub(super) fn step(&mut self, delta: isize) {
        let stops = self.stops();
        let to = (self.stop_index() + stops).wrapping_add_signed(delta) % stops;
        let to = self.stop(to);
        self.go(to);
    }

    /// Move to the next or previous field, or OK after the last, and stop at the ends.
    fn arrow(&mut self, delta: isize) {
        let to = match self.focus {
            Focus::Field(i) => i
                .checked_add_signed(delta)
                .map_or(0, |t| t.min(self.fields.len())),
            Focus::Ok | Focus::Cancel if delta < 0 && !self.fields.is_empty() => {
                self.fields.len() - 1
            }
            _ => return,
        };
        let to = self.stop(to);
        self.go(to);
    }

    pub(super) fn go(&mut self, to: Focus) {
        self.follow = true;
        if self.focus == to {
            return;
        }
        if let Focus::Field(i) = self.focus {
            self.leave(i);
        }
        self.focus = to;
    }

    /// What leaving a field does: a list entry in the middle of an edit is kept, a vim editor goes back to normal mode,
    /// the field counts as visited (so its error shows) and is checked again.
    fn leave(&mut self, i: usize) {
        self.commit_entry(i);
        let vim = self.vim();
        let field = &mut self.fields[i];
        if let Body::Text { ed, .. } = &mut field.body {
            ed.set_mode(if vim { Mode::Normal } else { Mode::Insert });
        }
        field.touched = true;
        field.revalidate();
    }

    fn cancel(&mut self) -> FormEvent {
        self.done = Some(FormEvent::Cancelled);
        FormEvent::Cancelled
    }

    /// Accept if every field is valid; otherwise show every error and go to the first field that has one.
    pub(super) fn try_accept(&mut self) -> FormEvent {
        for i in 0..self.fields.len() {
            self.commit_entry(i);
        }
        for field in &mut self.fields {
            field.revalidate();
        }
        if let Some(bad) = self.fields.iter().position(|f| f.error.is_some()) {
            self.attempted = true;
            self.go(Focus::Field(bad));
            return FormEvent::Pending;
        }
        self.done = Some(FormEvent::Accepted);
        FormEvent::Accepted
    }

    // -- keys -----------------------------------------------------------------

    /// Handle a key press. See the module documentation for the keys.
    pub fn handle_key(&mut self, key: KeyEvent) -> FormEvent {
        if let Some(done) = self.done {
            return done;
        }
        if key.kind == KeyEventKind::Release {
            return FormEvent::Pending;
        }
        self.follow = true;
        // A character the untrusted-text sanitizer would remove or change must not enter one key at a time.
        if let KeyCode::Char(c) = key.code {
            let text = c.to_string();
            if c.is_control() || sanitize(&text, true) != text {
                return FormEvent::Pending;
            }
        }
        let m = Mods::of(&key);
        // In vim Ctrl-C is Esc (it must never be the end of the form mid-sentence); in standard it copies.
        let key = if self.vim() && m.ctrl && key.code == KeyCode::Char('c') {
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
        } else {
            key
        };
        // Accepting and moving between fields work whatever a field is doing, insert mode included.
        match key.code {
            KeyCode::Char(c) if m.ctrl && !m.alt && c.eq_ignore_ascii_case(&'s') => {
                return self.try_accept();
            }
            KeyCode::Tab if m.plain() => {
                self.step(if m.shift { -1 } else { 1 });
                return FormEvent::Pending;
            }
            KeyCode::BackTab => {
                self.step(-1);
                return FormEvent::Pending;
            }
            _ => {}
        }
        match self.focus {
            Focus::Ok | Focus::Cancel => self.button_key(&key, &m),
            Focus::Field(i) => match self.fields[i].body {
                Body::Text { .. } => self.text_key(i, key, &m),
                Body::Choice { .. } => self.choice_key(i, &key, &m),
                Body::Check { .. } => self.check_key(i, &key, &m),
                Body::List { .. } => self.list_key(i, key, &m),
            },
        }
    }

    fn button_key(&mut self, key: &KeyEvent, m: &Mods) -> FormEvent {
        if !m.plain() {
            return FormEvent::Pending;
        }
        let vim = self.vim();
        match key.code {
            KeyCode::Esc => return self.cancel(),
            KeyCode::Enter | KeyCode::Char(' ') => {
                return if self.focus == Focus::Ok {
                    self.try_accept()
                } else {
                    self.cancel()
                };
            }
            KeyCode::Left => self.go(Focus::Ok),
            KeyCode::Char('h') if vim => self.go(Focus::Ok),
            KeyCode::Right => self.go(Focus::Cancel),
            KeyCode::Char('l') if vim => self.go(Focus::Cancel),
            KeyCode::Up => self.arrow(-1),
            KeyCode::Char('k') if vim => self.arrow(-1),
            _ => {}
        }
        FormEvent::Pending
    }

    // -- text -----------------------------------------------------------------

    fn text_key(&mut self, i: usize, key: KeyEvent, m: &Mods) -> FormEvent {
        let vim = self.vim();
        let (multi, mode, idle) = match &self.fields[i].body {
            Body::Text { ed, multi, .. } => (
                *multi,
                ed.mode(),
                ed.pending().is_empty() && ed.command_line().is_none(),
            ),
            _ => return FormEvent::Pending,
        };
        // The keys that leave the field are the form's only while the editor is not in the middle of something.
        let free = !vim || mode == Mode::Insert || (mode == Mode::Normal && idle);
        if free && m.plain() {
            match key.code {
                KeyCode::Enter if !multi => {
                    self.arrow(1);
                    return FormEvent::Pending;
                }
                KeyCode::Up | KeyCode::Down => {
                    let dir = if key.code == KeyCode::Up { -1 } else { 1 };
                    let extend = m.shift && !vim;
                    // A multi-line text keeps the key until the cursor is at that end of it.
                    let kept = multi
                        && (self.rows_step(i, dir, extend) || self.cursor_to_edge(i, dir, extend));
                    if !kept {
                        self.arrow(dir);
                    }
                    return FormEvent::Pending;
                }
                _ => {}
            }
        }
        if vim && mode == Mode::Normal && !m.ctrl && matches!(key.code, KeyCode::Char('p' | 'P')) {
            self.sync_register(i);
        }
        let action = match &mut self.fields[i].body {
            Body::Text { ed, .. } => ed.handle_key(key),
            _ => EditorAction::None,
        };
        self.after_text_edit(i);
        match action {
            EditorAction::None | EditorAction::Command(_) => FormEvent::Pending,
            // Enter in vim's normal mode, or a modified Enter in standard: this field is done.
            EditorAction::Send => {
                self.arrow(1);
                FormEvent::Pending
            }
            EditorAction::Escape => self.cancel(),
            EditorAction::Yanked(text) => {
                self.yank(text);
                FormEvent::Pending
            }
            EditorAction::Paste => {
                let text = self.clipboard.clone().unwrap_or_default();
                self.paste(&text);
                FormEvent::Pending
            }
        }
    }

    fn yank(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.last_yank = Some(text.clone());
        self.clipboard = Some(text.clone());
        self.yanked = Some(text);
    }

    /// Make vim's unnamed register what the clipboard holds, if something else was copied since our last copy.
    fn sync_register(&mut self, i: usize) {
        let Some(text) = self.clipboard.clone() else {
            return;
        };
        if text.is_empty() || self.last_yank.as_deref() == Some(text.as_str()) {
            return;
        }
        if let Body::Text { ed, .. } = &mut self.fields[i].body {
            let linewise = text.ends_with('\n');
            ed.set_register(sanitize(text.trim_end_matches('\n'), true), linewise);
        }
    }

    /// After the editor handled a key: a single-line text cannot have grown a second line, no text is over its limit,
    /// and the field's error is worked out again.
    fn after_text_edit(&mut self, i: usize) {
        if let Body::Text { ed, multi, max, .. } = &mut self.fields[i].body {
            if !*multi && ed.lines().len() > 1 {
                let joined = ed.lines().join(" ");
                ed.set_text(&joined);
            }
            if char_count(ed.lines()) > *max {
                let cut: String = ed.text().chars().take(*max).collect();
                ed.set_text(&cut);
            }
        }
        self.fields[i].revalidate();
    }

    /// Move the cursor of a multi-line text `dir` screen rows, keeping to the column the run of moves began at. False
    /// when there is no such row.
    fn rows_step(&mut self, i: usize, dir: isize, extend: bool) -> bool {
        let width = self.width;
        let Body::Text { ed, goal, .. } = &mut self.fields[i].body else {
            return false;
        };
        let rows = layout::wrap_lines(ed.lines(), width);
        let (row, x) = layout::cursor_at(&rows, ed.lines(), ed.cursor());
        let Some(target) = row.checked_add_signed(dir).filter(|t| *t < rows.len()) else {
            return false;
        };
        let here = ed.cursor();
        let want = match *goal {
            Some((gx, at)) if at == here => gx,
            _ => x,
        };
        let place = layout::char_at(&rows, ed.lines(), target, want);
        ed.move_to(place, extend);
        *goal = Some((want, ed.cursor()));
        true
    }

    /// Up on the first row goes to the start of the text and Down on the last to its end, before either leaves the
    /// field. True if that moved the cursor (or, selecting, if there is nothing more to select).
    fn cursor_to_edge(&mut self, i: usize, dir: isize, extend: bool) -> bool {
        let Body::Text { ed, .. } = &mut self.fields[i].body else {
            return false;
        };
        let last = ed.lines().len().saturating_sub(1);
        let end = (last, ed.lines().get(last).map_or(0, |l| l.chars().count()));
        let edge = if dir < 0 { (0, 0) } else { end };
        if ed.cursor() == edge {
            return extend;
        }
        ed.move_to(edge, extend);
        true
    }

    // -- choice and checkbox --------------------------------------------------

    fn cycle(&mut self, i: usize, delta: isize) {
        if let Body::Choice { options, selected } = &mut self.fields[i].body
            && !options.is_empty()
        {
            let len = options.len();
            let now = selected.unwrap_or(0);
            *selected = Some((now + len).wrapping_add_signed(delta) % len);
        }
        self.fields[i].revalidate();
    }

    fn choose(&mut self, i: usize, at: usize) {
        if let Body::Choice { options, selected } = &mut self.fields[i].body
            && !options.is_empty()
        {
            *selected = Some(at.min(options.len() - 1));
        }
        self.fields[i].revalidate();
    }

    /// Choose the next option that starts with `c` (in any case), after the one chosen.
    fn jump_to(&mut self, i: usize, c: char) {
        let Body::Choice { options, selected } = &self.fields[i].body else {
            return;
        };
        let len = options.len();
        let now = selected.unwrap_or(0);
        let found = (1..=len).map(|d| (now + d) % len.max(1)).find(|&k| {
            options[k]
                .chars()
                .next()
                .is_some_and(|first| first.to_lowercase().eq(c.to_lowercase()))
        });
        if let Some(k) = found {
            self.choose(i, k);
        }
    }

    fn choice_key(&mut self, i: usize, key: &KeyEvent, m: &Mods) -> FormEvent {
        if !m.plain() {
            return FormEvent::Pending;
        }
        let vim = self.vim();
        match key.code {
            KeyCode::Esc => return self.cancel(),
            KeyCode::Left => self.cycle(i, -1),
            KeyCode::Char('h') if vim => self.cycle(i, -1),
            KeyCode::Right | KeyCode::Char(' ') => self.cycle(i, 1),
            KeyCode::Char('l') if vim => self.cycle(i, 1),
            KeyCode::Home => self.choose(i, 0),
            KeyCode::End => self.choose(i, usize::MAX),
            KeyCode::Enter | KeyCode::Down => self.arrow(1),
            KeyCode::Char('j') if vim => self.arrow(1),
            KeyCode::Up => self.arrow(-1),
            KeyCode::Char('k') if vim => self.arrow(-1),
            KeyCode::Char(c) => self.jump_to(i, c),
            _ => {}
        }
        FormEvent::Pending
    }

    fn toggle(&mut self, i: usize) {
        if let Body::Check { on } = &mut self.fields[i].body {
            *on = !*on;
        }
        self.fields[i].revalidate();
    }

    fn check_key(&mut self, i: usize, key: &KeyEvent, m: &Mods) -> FormEvent {
        if !m.plain() {
            return FormEvent::Pending;
        }
        let vim = self.vim();
        match key.code {
            KeyCode::Esc => return self.cancel(),
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle(i),
            KeyCode::Char('x') if vim => self.toggle(i),
            KeyCode::Down => self.arrow(1),
            KeyCode::Char('j') if vim => self.arrow(1),
            KeyCode::Up => self.arrow(-1),
            KeyCode::Char('k') if vim => self.arrow(-1),
            _ => {}
        }
        FormEvent::Pending
    }

    // -- lists ----------------------------------------------------------------

    fn list_len(&self, i: usize) -> usize {
        match &self.fields[i].body {
            Body::List { items, .. } => items.len(),
            _ => 0,
        }
    }

    fn set_sel(&mut self, i: usize, to: usize) {
        if let Body::List { items, sel, .. } = &mut self.fields[i].body {
            *sel = to.min(items.len());
        }
    }

    /// Start editing entry `index` (`fresh` when it was just added, so that leaving it empty removes it).
    fn begin_entry(&mut self, i: usize, index: usize, fresh: bool) {
        let keymap = self.keymap;
        let Body::List {
            items, sel, edit, ..
        } = &mut self.fields[i].body
        else {
            return;
        };
        let Some(text) = items.get(index) else {
            return;
        };
        let mut ed = Editor::with_keymap(keymap);
        // Editing an entry starts typing: vim's insert mode, set before the text so the cursor lands after it.
        if keymap == Keymap::Vim {
            ed.set_mode(Mode::Insert);
        }
        ed.set_text(text);
        *sel = index;
        *edit = Some(Entry { ed, index, fresh });
    }

    fn add_entry(&mut self, i: usize, at: usize) {
        let Body::List { items, .. } = &mut self.fields[i].body else {
            return;
        };
        if items.len() >= MAX_ITEMS {
            return;
        }
        let at = at.min(items.len());
        items.insert(at, String::new());
        self.begin_entry(i, at, true);
    }

    fn remove_entry(&mut self, i: usize) {
        if let Body::List { items, sel, .. } = &mut self.fields[i].body
            && *sel < items.len()
        {
            items.remove(*sel);
            *sel = (*sel).min(items.len());
        }
        self.fields[i].revalidate();
    }

    fn move_entry(&mut self, i: usize, delta: isize) {
        if let Body::List { items, sel, .. } = &mut self.fields[i].body
            && *sel < items.len()
            && let Some(to) = sel.checked_add_signed(delta).filter(|t| *t < items.len())
        {
            items.swap(*sel, to);
            *sel = to;
        }
        self.fields[i].revalidate();
    }

    /// Keep the entry being edited (an empty one goes).
    pub(super) fn commit_entry(&mut self, i: usize) {
        let Body::List {
            items, sel, edit, ..
        } = &mut self.fields[i].body
        else {
            return;
        };
        let Some(entry) = edit.take() else {
            return;
        };
        let text = sanitize(&entry.ed.text(), false).trim().to_string();
        if text.is_empty() {
            if entry.index < items.len() {
                items.remove(entry.index);
            }
            *sel = entry.index.min(items.len());
        } else if let Some(slot) = items.get_mut(entry.index) {
            *slot = text;
            *sel = entry.index;
        }
        self.fields[i].revalidate();
    }

    /// Drop the edit of the entry being edited: a new entry goes, an old one keeps what it had.
    fn cancel_entry(&mut self, i: usize) {
        let Body::List {
            items, sel, edit, ..
        } = &mut self.fields[i].body
        else {
            return;
        };
        let Some(entry) = edit.take() else {
            return;
        };
        if entry.fresh && entry.index < items.len() {
            items.remove(entry.index);
        }
        *sel = entry.index.min(items.len());
        self.fields[i].revalidate();
    }

    fn list_key(&mut self, i: usize, key: KeyEvent, m: &Mods) -> FormEvent {
        if matches!(&self.fields[i].body, Body::List { edit: Some(_), .. }) {
            return self.entry_key(i, key, m);
        }
        let vim = self.vim();
        let len = self.list_len(i);
        let sel = match &self.fields[i].body {
            Body::List { sel, .. } => *sel,
            _ => 0,
        };
        match key.code {
            KeyCode::Up if m.alt && !m.ctrl => self.move_entry(i, -1),
            KeyCode::Down if m.alt && !m.ctrl => self.move_entry(i, 1),
            KeyCode::Char('n') if m.ctrl && !m.alt => {
                self.add_entry(i, sel + usize::from(sel < len))
            }
            _ if !m.plain() => {}
            KeyCode::Esc => return self.cancel(),
            KeyCode::Up => self.list_up(i, sel),
            KeyCode::Char('k') if vim => self.list_up(i, sel),
            KeyCode::Down => self.list_down(i, sel, len),
            KeyCode::Char('j') if vim => self.list_down(i, sel, len),
            KeyCode::Home => self.set_sel(i, 0),
            KeyCode::End => self.set_sel(i, len),
            KeyCode::Enter | KeyCode::F(2) => self.edit_selected(i, sel, len),
            KeyCode::Char('i' | 'e') if vim => self.edit_selected(i, sel, len),
            KeyCode::Insert => self.add_entry(i, sel + usize::from(sel < len)),
            KeyCode::Char('a' | 'o') if vim => self.add_entry(i, sel + usize::from(sel < len)),
            KeyCode::Delete => self.remove_entry(i),
            KeyCode::Char('x' | 'd') if vim => self.remove_entry(i),
            KeyCode::Char('K') if vim => self.move_entry(i, -1),
            KeyCode::Char('J') if vim => self.move_entry(i, 1),
            _ => {}
        }
        FormEvent::Pending
    }

    fn list_up(&mut self, i: usize, sel: usize) {
        if sel > 0 {
            self.set_sel(i, sel - 1);
        } else {
            self.arrow(-1);
        }
    }

    fn list_down(&mut self, i: usize, sel: usize, len: usize) {
        if sel < len {
            self.set_sel(i, sel + 1);
        } else {
            self.arrow(1);
        }
    }

    fn edit_selected(&mut self, i: usize, sel: usize, len: usize) {
        if sel < len {
            self.begin_entry(i, sel, false);
        } else {
            self.add_entry(i, len);
        }
    }

    /// A key while a list entry is being edited. Esc is the editor's first (vim: out of insert mode), and an Esc it
    /// has no use for drops this edit and nothing more.
    fn entry_key(&mut self, i: usize, key: KeyEvent, m: &Mods) -> FormEvent {
        let vim = self.vim();
        let free = match &self.fields[i].body {
            Body::List {
                edit: Some(entry), ..
            } => {
                !vim || entry.ed.mode() == Mode::Insert
                    || (entry.ed.mode() == Mode::Normal
                        && entry.ed.pending().is_empty()
                        && entry.ed.command_line().is_none())
            }
            _ => return FormEvent::Pending,
        };
        if free && m.plain() {
            match key.code {
                KeyCode::Enter => {
                    self.commit_entry(i);
                    return FormEvent::Pending;
                }
                KeyCode::Up | KeyCode::Down => {
                    let up = key.code == KeyCode::Up;
                    self.commit_entry(i);
                    let (sel, len) = match &self.fields[i].body {
                        Body::List { sel, items, .. } => (*sel, items.len()),
                        _ => (0, 0),
                    };
                    if up {
                        self.list_up(i, sel);
                    } else {
                        self.list_down(i, sel, len);
                    }
                    return FormEvent::Pending;
                }
                _ => {}
            }
        }
        let action = match &mut self.fields[i].body {
            Body::List {
                edit: Some(entry), ..
            } => {
                let action = entry.ed.handle_key(key);
                if entry.ed.lines().len() > 1 {
                    let joined = entry.ed.lines().join(" ");
                    entry.ed.set_text(&joined);
                }
                if char_count(entry.ed.lines()) > ENTRY_MAX_CHARS {
                    let cut: String = entry.ed.text().chars().take(ENTRY_MAX_CHARS).collect();
                    entry.ed.set_text(&cut);
                }
                action
            }
            _ => EditorAction::None,
        };
        match action {
            EditorAction::None | EditorAction::Command(_) => {}
            EditorAction::Send => self.commit_entry(i),
            EditorAction::Escape => self.cancel_entry(i),
            EditorAction::Yanked(text) => self.yank(text),
            EditorAction::Paste => {
                let text = self.clipboard.clone().unwrap_or_default();
                self.paste(&text);
            }
        }
        FormEvent::Pending
    }

    // -- paste ----------------------------------------------------------------

    /// Text pasted by the terminal (or the host's answer to Ctrl-V): into the text field or list entry being edited,
    /// cleaned and cut to what the field takes; ignored anywhere else.
    pub fn paste(&mut self, text: &str) {
        if self.done.is_some() {
            return;
        }
        let Focus::Field(i) = self.focus else {
            return;
        };
        match &mut self.fields[i].body {
            Body::Text { ed, multi, max, .. } => {
                let room = max.saturating_sub(char_count(ed.lines()));
                let text: String = sanitize(text, *multi).chars().take(room).collect();
                if !text.is_empty() {
                    ed.paste(&text);
                }
            }
            Body::List {
                edit: Some(entry), ..
            } => {
                let room = ENTRY_MAX_CHARS.saturating_sub(char_count(entry.ed.lines()));
                let text: String = sanitize(text, false).chars().take(room).collect();
                if !text.is_empty() {
                    entry.ed.paste(&text);
                }
            }
            _ => return,
        }
        self.fields[i].revalidate();
    }

    // -- mouse ----------------------------------------------------------------

    /// Handle a mouse event with the form drawn in `area`: a click on a field focuses it (and acts on it: a checkbox
    /// toggles, a choice's arrows step, a list's rows select, edit, add and remove, a text puts its cursor there), a click
    /// on a button does what the button says, a drag in a standard-keymap text selects, and the wheel scrolls.
    pub fn handle_mouse(&mut self, area: Rect, event: MouseEvent) -> FormEvent {
        if let Some(done) = self.done {
            return done;
        }
        self.fit(area);
        let plan = self.plan(area);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.follow = true;
                match plan.hit(event.column, event.row) {
                    Some(Hit::Button(Button::Ok)) => {
                        self.go(Focus::Ok);
                        self.try_accept()
                    }
                    Some(Hit::Button(Button::Cancel)) => self.cancel(),
                    Some(Hit::Field(f)) => {
                        self.go(Focus::Field(f));
                        FormEvent::Pending
                    }
                    Some(Hit::Input { field, row, col }) => {
                        self.click_input(&plan, field, row, col);
                        FormEvent::Pending
                    }
                    None => FormEvent::Pending,
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if !self.vim() => {
                if let (Some(Hit::Input { field, row, col }), Focus::Field(f)) =
                    (plan.hit(event.column, event.row), self.focus)
                    && field == f
                {
                    self.place_cursor(&plan, f, row, col, true, true);
                }
                FormEvent::Pending
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if plan.contains(event.column, event.row) =>
            {
                let by = if event.kind == MouseEventKind::ScrollUp {
                    -WHEEL_ROWS
                } else {
                    WHEEL_ROWS
                };
                let max = plan
                    .total_rows
                    .saturating_sub(usize::from(plan.body.height));
                self.scroll = plan.scroll.saturating_add_signed(by).min(max);
                self.follow = false;
                FormEvent::Pending
            }
            _ => FormEvent::Pending,
        }
    }

    fn click_input(&mut self, plan: &layout::Plan, field: usize, row: usize, col: u16) {
        let was_focused = self.focus == Focus::Field(field);
        let cw = plan.content_width;
        self.go(Focus::Field(field));
        match &self.fields[field].body {
            Body::Text { .. } => self.place_cursor(plan, field, row, col, was_focused, false),
            Body::Choice { .. } => {
                if col == 0 {
                    self.cycle(field, -1);
                } else if col + 1 == cw {
                    self.cycle(field, 1);
                }
            }
            Body::Check { .. } => self.toggle(field),
            Body::List { edit, .. } => {
                let mut index = plan.tops[field] + row;
                let editing = edit.as_ref().map(|e| e.index);
                if editing == Some(index) {
                    return;
                }
                // A click elsewhere keeps what was being typed; an entry left empty goes, and the rows below it move up.
                let before = self.list_len(field);
                self.commit_entry(field);
                if self.list_len(field) < before && editing.is_some_and(|e| e < index) {
                    index -= 1;
                }
                let len = self.list_len(field);
                let sel = match &self.fields[field].body {
                    Body::List { sel, .. } => *sel,
                    _ => 0,
                };
                if index >= len {
                    self.add_entry(field, len);
                } else if col + 1 == cw {
                    self.set_sel(field, index);
                    self.remove_entry(field);
                } else if sel == index && was_focused && editing.is_none() {
                    self.begin_entry(field, index, false);
                } else {
                    self.set_sel(field, index);
                }
            }
        }
    }

    /// Put the cursor of the text field where input row `row`, column `col` is, as the field was drawn: a field that did
    /// not have the focus is drawn from its start, one that did follows its cursor.
    fn place_cursor(
        &mut self,
        plan: &layout::Plan,
        field: usize,
        row: usize,
        col: u16,
        was_focused: bool,
        extend: bool,
    ) {
        let cwu = usize::from(plan.content_width);
        let Body::Text { ed, multi, .. } = &mut self.fields[field].body else {
            return;
        };
        let place = if *multi {
            let Some(rows) = plan.wrapped[field].as_ref() else {
                return;
            };
            layout::char_at(rows, ed.lines(), plan.tops[field] + row, usize::from(col))
        } else {
            let line = ed.lines().first().map_or("", String::as_str);
            let skip = if was_focused {
                layout::window_skip(line, ed.cursor().1, cwu)
            } else {
                0
            };
            (0, layout::char_in_window(line, skip, usize::from(col)))
        };
        ed.move_to(place, extend);
    }
}
