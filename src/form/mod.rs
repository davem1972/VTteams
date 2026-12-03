//! A reusable form dialog: a titled popup of labelled fields with an OK and a Cancel button.
//!
//! The model is pure: [`Form`] holds the fields, the focus and the validation state, takes crossterm key and mouse
//! events and reports a [`FormEvent`]; nothing in it draws or touches the terminal, the clipboard or the machine.
//! [`Form::plan`] is the one layout of the popup for a given screen area: [`draw()`] paints it and
//! [`Form::handle_mouse`] hit-tests against it, so what can be clicked is what was drawn (as `sign_in_modal::plan`
//! does for the sign-in popup).
//!
//! # Fields
//!
//! A [`Field`] has an id, a label, an optional help line and validators, and is one of:
//!
//! * single-line text ([`Field::text`]) and multi-line text ([`Field::multiline`]), edited by the pure `editor::Editor`
//!   in the form's keymap (standard, or vim with its modes);
//! * a choice of one entry in a fixed list ([`Field::choice`]);
//! * a checkbox ([`Field::checkbox`]);
//! * an ordered list of strings, such as paths, in which an entry can be added, edited, removed and moved
//!   ([`Field::list`]).
//!
//! # Keys
//!
//! `Tab` and `Shift-Tab` move through the fields and then the two buttons (round the ring); `Up` and `Down` move the
//! same way without wrapping, except inside a multi-line text (they move by screen rows and leave it only from its
//! first or last row, after going to the start or end of the text) and inside a list (they move between entries).
//! `Ctrl-S` accepts from anywhere. `Enter` on OK accepts and on Cancel cancels; `Enter` in a single-line text, a choice
//! or a vim normal mode moves on to the next field.
//!
//! **Esc and the vim keymap.** Esc always means the innermost thing first, so editing and cancelling never collide:
//!
//! 1. in a text field it goes to the editor, which uses it to leave insert, visual, a pending command or a `:` line
//!    (vim), or to drop a selection (standard);
//! 2. while a list entry is being edited, an Esc the editor does not use discards that entry's edit and nothing else;
//! 3. only an Esc the editor has nothing to do with (vim normal mode with nothing pending; standard with no selection),
//!    or an Esc on a choice, a checkbox, a list that is not being edited or a button, cancels the form.
//!
//! So in vim, leaving a text field takes `Esc` to get to normal mode and a second `Esc` to cancel. The footer hint says
//! which one the next Esc is, and the Cancel button is always clickable. Moving to another field puts a vim editor back
//! in normal mode.
//!
//! # Untrusted text
//!
//! Everything that goes in (labels, help, options, initial values, pasted text, validator messages) is cleaned:
//! control characters, bidirectional overrides and the private-use characters of `inline_style` are removed, tabs become
//! spaces, and a single-line value cannot hold a line break. Drawing also drops control characters, so nothing a form
//! holds can reach the terminal as an escape sequence.

// Not wired into the application yet, so nothing outside the tests uses it or its re-exports.
#![allow(dead_code)]

use crate::editor::{Editor, Keymap, Mode};
use ratatui::layout::Rect;
use std::fmt;

mod draw;
mod keys;
mod layout;
#[cfg(test)]
mod tests;

pub use draw::draw;
pub use layout::Plan;

/// What a key or click did to the form as a whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FormEvent {
    /// Still open (a key may have changed the form, which draws it again).
    Pending,
    /// OK was chosen and every field is valid: read the values.
    Accepted,
    /// The form was cancelled: drop it.
    Cancelled,
}

/// A field's value.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Value {
    /// A single- or multi-line text (lines joined with `\n`).
    Text(String),
    /// The chosen option, or `None` when the list of options is empty.
    Choice(Option<String>),
    /// A checkbox.
    Bool(bool),
    /// The entries of a list, in order.
    List(Vec<String>),
}

/// A validator: the error text for a value that is not acceptable.
type Check = Box<dyn Fn(&Value) -> Option<String>>;

/// The longest single-line text, unless the field says otherwise.
const SINGLE_MAX_CHARS: usize = 2_000;
/// The longest multi-line text, unless the field says otherwise.
const MULTI_MAX_CHARS: usize = 50_000;
/// The longest list entry.
const ENTRY_MAX_CHARS: usize = 2_000;
/// The most entries in a list.
const MAX_ITEMS: usize = 200;

/// The list entry being edited: it has its own single-line editor. The entry's slot is already in the list (empty when
/// `fresh`), so its index is valid throughout.
struct Entry {
    ed: Editor,
    index: usize,
    fresh: bool,
}

enum Body {
    Text {
        ed: Editor,
        multi: bool,
        /// The first row shown of a multi-line text.
        top: usize,
        max: usize,
        /// The column a run of Up and Down keeps, and the cursor it was set for.
        goal: Option<(usize, (usize, usize))>,
    },
    Choice {
        options: Vec<String>,
        selected: Option<usize>,
    },
    Check {
        on: bool,
    },
    List {
        items: Vec<String>,
        /// The selected entry; `items.len()` is the "add" row.
        sel: usize,
        top: usize,
        edit: Option<Entry>,
    },
}

/// One field of a [`Form`], built with the constructors and builder methods below.
pub struct Field {
    id: String,
    label: String,
    help: Option<String>,
    /// What a single-line text field shows, dimmed, while it is empty: usually the value it has when left empty.
    placeholder: Option<String>,
    body: Body,
    checks: Vec<Check>,
    /// What the validators say about the value now.
    error: Option<String>,
    /// Set once the person has been in the field and left it, so a fresh form does not open covered in errors.
    touched: bool,
}

impl fmt::Debug for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Field")
            .field("id", &self.id)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// Text from outside, made safe to hold and draw: line breaks unified, tabs turned to spaces, control and bidirectional
/// override characters and `inline_style`'s private-use markers removed, and, unless `multi`, no line breaks at all.
pub fn sanitize(text: &str, multi: bool) -> String {
    let unified = text
        .replace("\r\n", "\n")
        .replace(['\r', '\u{2028}', '\u{2029}'], "\n");
    let cleaned = teams_client::clean(&unified).replace('\t', "  ");
    let stripped = crate::inline_style::strip(&cleaned);
    if multi {
        stripped
    } else {
        stripped.replace('\n', " ")
    }
}

fn plain(text: &str) -> String {
    sanitize(text, false)
}

fn char_count(lines: &[String]) -> usize {
    lines.iter().map(|l| l.chars().count()).sum::<usize>() + lines.len().saturating_sub(1)
}

impl Field {
    fn new(id: &str, label: &str, body: Body) -> Self {
        Self {
            id: id.to_string(),
            label: plain(label),
            help: None,
            placeholder: None,
            body,
            checks: Vec::new(),
            error: None,
            touched: false,
        }
    }

    fn editor() -> Editor {
        let mut ed = Editor::new();
        // A plain Enter adds a line in a multi-line text; a single-line text takes Enter itself.
        ed.set_enter_sends(false);
        ed
    }

    /// A single-line text.
    pub fn text(id: &str, label: &str) -> Self {
        Self::new(
            id,
            label,
            Body::Text {
                ed: Self::editor(),
                multi: false,
                top: 0,
                max: SINGLE_MAX_CHARS,
                goal: None,
            },
        )
    }

    /// A multi-line text, which scrolls: for instructions and the like.
    pub fn multiline(id: &str, label: &str) -> Self {
        Self::new(
            id,
            label,
            Body::Text {
                ed: Self::editor(),
                multi: true,
                top: 0,
                max: MULTI_MAX_CHARS,
                goal: None,
            },
        )
    }

    /// One of a fixed list of options (the first is chosen until [`Field::selected`] says otherwise).
    pub fn choice<S: AsRef<str>>(
        id: &str,
        label: &str,
        options: impl IntoIterator<Item = S>,
    ) -> Self {
        let options: Vec<String> = options.into_iter().map(|o| plain(o.as_ref())).collect();
        let selected = (!options.is_empty()).then_some(0);
        Self::new(id, label, Body::Choice { options, selected })
    }

    /// A checkbox.
    pub fn checkbox(id: &str, label: &str, checked: bool) -> Self {
        Self::new(id, label, Body::Check { on: checked })
    }

    /// An ordered list of strings (paths, say), empty until [`Field::items`] fills it.
    pub fn list(id: &str, label: &str) -> Self {
        Self::new(
            id,
            label,
            Body::List {
                items: Vec::new(),
                sel: 0,
                top: 0,
                edit: None,
            },
        )
    }

    /// The initial text of a text field.
    #[must_use]
    pub fn value(mut self, text: &str) -> Self {
        if let Body::Text { ed, multi, max, .. } = &mut self.body {
            let text: String = sanitize(text, *multi).chars().take(*max).collect();
            ed.set_text(&text);
        }
        self
    }

    /// The option of a choice that starts chosen. A value that is not one of the options changes nothing.
    #[must_use]
    pub fn selected(mut self, value: &str) -> Self {
        if let Body::Choice { options, selected } = &mut self.body
            && let Some(at) = options.iter().position(|o| o == value)
        {
            *selected = Some(at);
        }
        self
    }

    /// The initial entries of a list (empty ones are left out).
    #[must_use]
    pub fn items<S: AsRef<str>>(mut self, entries: impl IntoIterator<Item = S>) -> Self {
        if let Body::List { items, sel, .. } = &mut self.body {
            *items = entries
                .into_iter()
                .map(|e| sanitize(e.as_ref(), false).trim().to_string())
                .filter(|e| !e.is_empty())
                .take(MAX_ITEMS)
                .collect();
            *sel = 0;
        }
        self
    }

    /// The most characters a text field takes (typing and pasting stop there).
    #[must_use]
    pub fn max_chars(mut self, most: usize) -> Self {
        if let Body::Text { max, .. } = &mut self.body {
            *max = most;
        }
        self
    }

    /// What a single-line text field shows, dimmed, while it is empty (the value it has then, say).
    #[must_use]
    pub fn placeholder(mut self, text: &str) -> Self {
        let text = plain(text);
        self.placeholder = (!text.is_empty()).then_some(text);
        self
    }

    /// A line of help shown under the field.
    #[must_use]
    pub fn help(mut self, text: &str) -> Self {
        let text = plain(text);
        self.help = (!text.is_empty()).then_some(text);
        self
    }

    /// A validator on the field's [`Value`]: the text of the error when it is not acceptable. Several can be added; the
    /// first to object is shown.
    #[must_use]
    pub fn validate(mut self, check: impl Fn(&Value) -> Option<String> + 'static) -> Self {
        self.checks.push(Box::new(check));
        self
    }

    /// A validator on text: the whole value of a text field, or each entry of a list (the error then says which).
    #[must_use]
    pub fn validate_text(self, check: impl Fn(&str) -> Option<String> + 'static) -> Self {
        self.validate(move |value| match value {
            Value::Text(text) => check(text),
            Value::List(items) => items
                .iter()
                .enumerate()
                .find_map(|(i, item)| check(item).map(|m| format!("entry {}: {m}", i + 1))),
            _ => None,
        })
    }

    /// The field must have something: a text that is not blank, a chosen option, at least one entry.
    #[must_use]
    pub fn required(self) -> Self {
        self.validate(|value| match value {
            Value::Text(text) if text.trim().is_empty() => Some("This is required.".into()),
            Value::Choice(None) => Some("Choose one.".into()),
            Value::List(items) if items.is_empty() => Some("Add at least one entry.".into()),
            _ => None,
        })
    }

    /// The field's id.
    pub fn id(&self) -> &str {
        &self.id
    }

    fn set_keymap(&mut self, keymap: Keymap) {
        if let Body::Text { ed, .. } = &mut self.body {
            ed.set_keymap(keymap);
            ed.set_enter_sends(false);
            // The text was put in under the editor's default keymap, which left the cursor on its last character.
            let last = ed.lines().len().saturating_sub(1);
            let end = ed.lines().get(last).map_or(0, |l| l.chars().count());
            ed.move_to((last, end), false);
        }
    }

    fn current(&self) -> Value {
        match &self.body {
            Body::Text { ed, .. } => Value::Text(ed.text()),
            Body::Choice { options, selected } => {
                Value::Choice(selected.and_then(|i| options.get(i).cloned()))
            }
            Body::Check { on } => Value::Bool(*on),
            Body::List { items, edit, .. } => Value::List(
                items
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !edit.as_ref().is_some_and(|e| e.fresh && e.index == *i))
                    .map(|(_, s)| s.clone())
                    .collect(),
            ),
        }
    }

    fn revalidate(&mut self) {
        let value = self.current();
        self.error = self
            .checks
            .iter()
            .find_map(|check| check(&value))
            .map(|m| plain(&m))
            .filter(|m| !m.is_empty());
    }

    fn is_checkbox(&self) -> bool {
        matches!(self.body, Body::Check { .. })
    }
}

/// What has the keyboard: a field, or one of the two buttons.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Focus {
    Field(usize),
    Ok,
    Cancel,
}

/// The form: fields, focus, scroll and validation state. See the module documentation.
pub struct Form {
    title: String,
    keymap: Keymap,
    fields: Vec<Field>,
    focus: Focus,
    /// The first row of the fields' column shown, and whether the view follows the focus (the wheel lets go of it).
    scroll: usize,
    follow: bool,
    /// OK has been tried: every field's error shows from now on.
    attempted: bool,
    /// The width of a field's content when last laid out, for moving by screen rows between frames.
    width: usize,
    done: Option<FormEvent>,
    ok_label: String,
    cancel_label: String,
    /// What the host last said is on the system clipboard (or the form's own last copy).
    clipboard: Option<String>,
    yanked: Option<String>,
    last_yank: Option<String>,
}

impl fmt::Debug for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Form")
            .field("title", &self.title)
            .field("fields", &self.fields)
            .field("focus", &self.focus)
            .finish_non_exhaustive()
    }
}

impl Form {
    /// A form of `fields` in the order given, edited with `keymap`. The first field has the focus.
    pub fn new(title: &str, keymap: Keymap, mut fields: Vec<Field>) -> Self {
        for field in &mut fields {
            field.set_keymap(keymap);
            field.revalidate();
        }
        let focus = if fields.is_empty() {
            Focus::Ok
        } else {
            Focus::Field(0)
        };
        Self {
            title: plain(title),
            keymap,
            fields,
            focus,
            scroll: 0,
            follow: true,
            attempted: false,
            width: 60,
            done: None,
            ok_label: "OK".into(),
            cancel_label: "Cancel".into(),
            clipboard: None,
            yanked: None,
            last_yank: None,
        }
    }

    /// Other texts for the two buttons.
    #[must_use]
    pub fn with_buttons(mut self, ok: &str, cancel: &str) -> Self {
        self.ok_label = plain(ok);
        self.cancel_label = plain(cancel);
        self
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn keymap(&self) -> Keymap {
        self.keymap
    }

    /// The index of the field with the focus, if a field has it (the buttons may).
    pub fn focused_field(&self) -> Option<usize> {
        match self.focus {
            Focus::Field(i) => Some(i),
            _ => None,
        }
    }

    // -- values ---------------------------------------------------------------

    fn field(&self, id: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.id == id)
    }

    /// The value of the first field called `id`.
    pub fn value(&self, id: &str) -> Option<Value> {
        self.field(id).map(Field::current)
    }

    /// Every field's id and value, in order.
    pub fn values(&self) -> Vec<(&str, Value)> {
        self.fields
            .iter()
            .map(|f| (f.id.as_str(), f.current()))
            .collect()
    }

    /// The text of a text field.
    pub fn text(&self, id: &str) -> Option<String> {
        match self.value(id)? {
            Value::Text(t) => Some(t),
            _ => None,
        }
    }

    /// The chosen option of a choice.
    pub fn choice(&self, id: &str) -> Option<&str> {
        match &self.field(id)?.body {
            Body::Choice { options, selected } => {
                selected.and_then(|i| options.get(i)).map(String::as_str)
            }
            _ => None,
        }
    }

    /// The position of the chosen option of a choice.
    pub fn choice_index(&self, id: &str) -> Option<usize> {
        match &self.field(id)?.body {
            Body::Choice { selected, .. } => *selected,
            _ => None,
        }
    }

    /// Whether a checkbox is ticked.
    pub fn checked(&self, id: &str) -> Option<bool> {
        match &self.field(id)?.body {
            Body::Check { on } => Some(*on),
            _ => None,
        }
    }

    /// The entries of a list.
    pub fn items(&self, id: &str) -> Option<Vec<String>> {
        match self.value(id)? {
            Value::List(items) => Some(items),
            _ => None,
        }
    }

    // -- validation -----------------------------------------------------------

    /// What the validators say about the field `id` now, shown or not.
    pub fn error(&self, id: &str) -> Option<&str> {
        self.field(id)?.error.as_deref()
    }

    /// Every field that is not acceptable: its id and the error.
    pub fn errors(&self) -> Vec<(&str, &str)> {
        self.fields
            .iter()
            .filter_map(|f| f.error.as_deref().map(|e| (f.id.as_str(), e)))
            .collect()
    }

    /// True when every field is acceptable (the form can be accepted).
    pub fn is_valid(&self) -> bool {
        self.fields.iter().all(|f| f.error.is_none())
    }

    fn error_shown(&self, field: &Field) -> bool {
        field.error.is_some() && (field.touched || self.attempted)
    }

    // -- clipboard ------------------------------------------------------------

    /// Tell the form what the system clipboard holds, for Ctrl-V (and vim's `p`). The form copies into its own
    /// clipboard otherwise, so it works without a host that has one.
    pub fn set_clipboard(&mut self, text: Option<String>) {
        self.clipboard = text;
    }

    /// The text copied or cut since the last call, for the host to put on the system clipboard.
    pub fn take_yanked(&mut self) -> Option<String> {
        self.yanked.take()
    }

    // -- hints ----------------------------------------------------------------

    /// One line saying what the keys do where the focus is, for the row above the buttons. It says which thing the
    /// next Esc does.
    pub fn hint(&self) -> String {
        let vim = self.keymap == Keymap::Vim;
        match self.focus {
            Focus::Ok | Focus::Cancel => {
                "Enter choose the button · Tab next · Ctrl-S accept · Esc cancel".into()
            }
            Focus::Field(i) => match &self.fields[i].body {
                Body::Text { ed, multi, .. } => {
                    let next = if *multi { "" } else { "Enter next field · " };
                    if !vim {
                        format!("{next}Tab next field · Ctrl-S accept · Esc cancel")
                    } else if ed.mode() == Mode::Normal && ed.pending().is_empty() {
                        format!(
                            "i insert · {next}Tab next field · Ctrl-S accept · Esc cancel the form"
                        )
                    } else {
                        "Esc leaves this mode (another Esc cancels the form) · Tab next · Ctrl-S accept"
                            .into()
                    }
                }
                Body::Choice { .. } => {
                    "←/→ or Space change · Tab next field · Ctrl-S accept · Esc cancel".into()
                }
                Body::Check { .. } => {
                    "Space toggles · Tab next field · Ctrl-S accept · Esc cancel".into()
                }
                Body::List { edit: Some(_), .. } => {
                    "Enter keeps the entry · Esc drops the edit · Tab next field".into()
                }
                Body::List { .. } if vim => {
                    "Enter/i edit · a add · x remove · K/J move · Tab next · Esc cancel".into()
                }
                Body::List { .. } => {
                    "Enter edit · Ins add · Del remove · Alt+↑/↓ move · Tab next · Esc cancel"
                        .into()
                }
            },
        }
    }

    /// Where a layout for `area` puts everything. Pure: the same plan drives [`draw()`] and [`Form::handle_mouse`].
    pub fn plan(&self, area: Rect) -> Plan {
        layout::plan(self, area)
    }

    /// Bring the scroll positions the form keeps (its own, a multi-line text's, a list's) and the width keys move by
    /// up to date with a layout for `area`. Call it each frame before [`draw()`]; the mouse handler does it itself.
    pub fn fit(&mut self, area: Rect) {
        let plan = self.plan(area);
        self.scroll = plan.scroll;
        self.width = usize::from(plan.content_width).max(1);
        for (field, &shown) in self.fields.iter_mut().zip(&plan.tops) {
            match &mut field.body {
                Body::Text { top, .. } | Body::List { top, .. } => *top = shown,
                _ => {}
            }
        }
    }
}
