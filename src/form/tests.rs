use super::layout::{self, Button, Hit, RowKind};
use super::*;
use crate::editor::Keymap;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Color;

const SCREEN: Rect = Rect::new(0, 0, 100, 40);

// -- helpers --------------------------------------------------------------------

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn with(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, mods)
}

fn ctrl(c: char) -> KeyEvent {
    with(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn press(form: &mut Form, code: KeyCode) -> FormEvent {
    form.handle_key(key(code))
}

fn type_str(form: &mut Form, text: &str) {
    for c in text.chars() {
        assert_eq!(press(form, KeyCode::Char(c)), FormEvent::Pending);
    }
}

/// Tab until the focus is on stop `index`: a field, then OK, then Cancel.
fn tab_to(form: &mut Form, index: usize) {
    for _ in 0..form.fields.len() + 2 {
        if form.stop_index() == index {
            return;
        }
        form.handle_key(key(KeyCode::Tab));
    }
    panic!("no way to stop {index}");
}

fn sample(keymap: Keymap) -> Form {
    Form::new(
        "Agent settings",
        keymap,
        vec![
            Field::text("name", "Name")
                .value("agent")
                .help("A short name for this agent.")
                .required(),
            Field::multiline("notes", "Instructions").value("line one\nline two"),
            Field::choice("model", "Model", ["small", "medium", "large"]).selected("medium"),
            Field::checkbox("web", "Allow web access", false),
            Field::list("dirs", "Directories")
                .items(["/a", "/b"])
                .validate_text(|p| p.contains('?').then(|| "no question marks".into())),
        ],
    )
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn click(form: &mut Form, area: Rect, column: u16, row: u16) -> FormEvent {
    form.handle_mouse(
        area,
        mouse(MouseEventKind::Down(MouseButton::Left), column, row),
    )
}

fn input_row(plan: &layout::Plan, field: usize, k: usize) -> layout::PlanRow {
    plan.rows
        .iter()
        .find(|r| r.field == field && r.kind == RowKind::Input(k))
        .unwrap_or_else(|| panic!("no input row {k} of field {field} on screen"))
        .clone()
}

fn draw_to(form: &Form, w: u16, h: u16) -> (Buffer, layout::Plan) {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| draw(f, form, f.area())).unwrap();
    (
        terminal.backend().buffer().clone(),
        form.plan(Rect::new(0, 0, w, h)),
    )
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn screen_text(buf: &Buffer) -> String {
    (0..buf.area.height)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n")
}

fn no_controls(buf: &Buffer) {
    for cell in &buf.content {
        assert!(
            !cell.symbol().chars().any(char::is_control),
            "a control character reached a cell: {:?}",
            cell.symbol()
        );
    }
}

/// Every cell outside the popup is as it was left (blank): the form never draws outside its rectangle.
fn nothing_outside(buf: &Buffer, outer: Rect) {
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let inside = crate::view::Geometry::contains(outer, x, y);
            let cell = &buf[(x, y)];
            if !inside {
                assert!(
                    cell.symbol() == " " && cell.bg == Color::Reset && cell.fg == Color::Reset,
                    "({x},{y}) outside {outer:?} was drawn on: {cell:?}"
                );
            }
        }
    }
}

fn contained(r: Rect, area: Rect) -> bool {
    r.width == 0
        || r.height == 0
        || (r.x >= area.x
            && r.y >= area.y
            && r.right() <= area.right()
            && r.bottom() <= area.bottom())
}

fn plan_is_sane(plan: &layout::Plan, area: Rect) {
    assert!(
        contained(plan.outer, area),
        "outer {:?} in {area:?}",
        plan.outer
    );
    assert!(contained(plan.inner, plan.outer));
    assert!(contained(plan.body, plan.inner));
    for row in &plan.rows {
        assert!(contained(row.rect, plan.body), "{row:?} in {:?}", plan.body);
        assert!(contained(row.content, row.rect), "{row:?}");
    }
    for (_, rect) in &plan.buttons {
        assert!(
            contained(*rect, plan.inner),
            "button {rect:?} in {:?}",
            plan.inner
        );
    }
    if let Some(hint) = plan.hint {
        assert!(contained(hint, plan.inner));
    }
    for pair in plan.rows.windows(2) {
        assert!(pair[0].y < pair[1].y, "rows out of order");
    }
}

// -- model: navigation ------------------------------------------------------------

#[test]
fn a_new_form_holds_what_it_was_given() {
    let form = sample(Keymap::Standard);
    assert_eq!(form.text("name").as_deref(), Some("agent"));
    assert_eq!(form.text("notes").as_deref(), Some("line one\nline two"));
    assert_eq!(form.choice("model"), Some("medium"));
    assert_eq!(form.choice_index("model"), Some(1));
    assert_eq!(form.checked("web"), Some(false));
    assert_eq!(form.items("dirs"), Some(vec!["/a".into(), "/b".into()]));
    assert_eq!(form.focused_field(), Some(0));
    assert!(form.is_valid());
    assert_eq!(form.text("model"), None, "a value is read as its own kind");
    assert_eq!(form.text("missing"), None);
    assert_eq!(form.values().len(), 5);
}

#[test]
fn tab_and_shift_tab_go_round_the_fields_and_the_two_buttons() {
    let mut form = sample(Keymap::Standard);
    let mut seen = Vec::new();
    for _ in 0..7 {
        seen.push(form.focus);
        press(&mut form, KeyCode::Tab);
    }
    assert_eq!(
        seen,
        [
            Focus::Field(0),
            Focus::Field(1),
            Focus::Field(2),
            Focus::Field(3),
            Focus::Field(4),
            Focus::Ok,
            Focus::Cancel
        ]
    );
    assert_eq!(form.focus, Focus::Field(0), "round the ring");
    press(&mut form, KeyCode::BackTab);
    assert_eq!(form.focus, Focus::Cancel);
    form.handle_key(with(KeyCode::Tab, KeyModifiers::SHIFT));
    assert_eq!(form.focus, Focus::Ok);
}

#[test]
fn up_and_down_move_between_fields_and_stop_at_the_ends() {
    let mut form = sample(Keymap::Standard);
    press(&mut form, KeyCode::Up);
    assert_eq!(form.focus, Focus::Field(0), "no wrapping round");
    press(&mut form, KeyCode::Down);
    assert_eq!(form.focus, Focus::Field(1));
    // The multi-line text is at its end: Down leaves it.
    press(&mut form, KeyCode::Down);
    assert_eq!(form.focus, Focus::Field(2));
    press(&mut form, KeyCode::Down);
    assert_eq!(form.focus, Focus::Field(3));
    press(&mut form, KeyCode::Down);
    assert_eq!(form.focus, Focus::Field(4));
    // The list: Down walks its entries and its add row, then leaves it for OK.
    for _ in 0..2 {
        press(&mut form, KeyCode::Down);
        assert_eq!(form.focus, Focus::Field(4));
    }
    press(&mut form, KeyCode::Down);
    assert_eq!(form.focus, Focus::Ok);
    press(&mut form, KeyCode::Down);
    assert_eq!(form.focus, Focus::Ok);
    press(&mut form, KeyCode::Right);
    assert_eq!(form.focus, Focus::Cancel);
    press(&mut form, KeyCode::Left);
    assert_eq!(form.focus, Focus::Ok);
    press(&mut form, KeyCode::Up);
    assert_eq!(
        form.focus,
        Focus::Field(4),
        "Up from a button goes back to the last field"
    );
}

#[test]
fn up_in_a_multi_line_text_walks_its_rows_then_goes_to_its_start_then_leaves() {
    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 1);
    let cursor = |f: &Form| match &f.fields[1].body {
        Body::Text { ed, .. } => ed.cursor(),
        _ => unreachable!(),
    };
    assert_eq!(cursor(&form), (1, 8));
    press(&mut form, KeyCode::Up);
    assert_eq!(cursor(&form), (0, 8), "one row up, same column");
    press(&mut form, KeyCode::Left);
    press(&mut form, KeyCode::Up);
    assert_eq!(cursor(&form), (0, 0), "first row: to the start of the text");
    assert_eq!(form.focus, Focus::Field(1));
    press(&mut form, KeyCode::Up);
    assert_eq!(form.focus, Focus::Field(0));
}

#[test]
fn a_long_line_is_walked_by_screen_rows() {
    let mut form = Form::new(
        "t",
        Keymap::Standard,
        vec![Field::multiline("n", "Notes").value(&"word ".repeat(40))],
    );
    form.fit(SCREEN);
    let rows = layout::wrap_lines(&["word ".repeat(40)], form.width);
    assert!(rows.len() > 1, "{}", form.width);
    press(&mut form, KeyCode::Up);
    let Body::Text { ed, .. } = &form.fields[0].body else {
        unreachable!()
    };
    assert_eq!(ed.cursor().0, 0);
    assert!(
        ed.cursor().1 < 200,
        "moved up a row, not to the start: {:?}",
        ed.cursor()
    );
    assert!(ed.cursor().1 > 0);
}

#[test]
fn an_empty_form_still_has_its_buttons() {
    let mut form = Form::new("Nothing", Keymap::Standard, Vec::new());
    assert_eq!(form.focus, Focus::Ok);
    assert_eq!(press(&mut form, KeyCode::Enter), FormEvent::Accepted);
    let mut form = Form::new("Nothing", Keymap::Standard, Vec::new());
    press(&mut form, KeyCode::Tab);
    assert_eq!(press(&mut form, KeyCode::Enter), FormEvent::Cancelled);
}

// -- model: accepting, cancelling, validation ---------------------------------------

#[test]
fn ok_and_ctrl_s_accept_and_esc_and_the_cancel_button_cancel() {
    let mut form = sample(Keymap::Standard);
    assert_eq!(form.handle_key(ctrl('s')), FormEvent::Accepted);
    assert_eq!(
        press(&mut form, KeyCode::Char('x')),
        FormEvent::Accepted,
        "it stays accepted"
    );

    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 5);
    assert_eq!(form.focus, Focus::Ok);
    assert_eq!(press(&mut form, KeyCode::Enter), FormEvent::Accepted);

    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 5);
    press(&mut form, KeyCode::Tab);
    assert_eq!(form.focus, Focus::Cancel);
    assert_eq!(press(&mut form, KeyCode::Enter), FormEvent::Cancelled);

    let mut form = sample(Keymap::Standard);
    assert_eq!(press(&mut form, KeyCode::Esc), FormEvent::Cancelled);
    assert_eq!(
        form.handle_key(ctrl('s')),
        FormEvent::Cancelled,
        "and stays cancelled"
    );
}

#[test]
fn an_invalid_form_cannot_be_accepted_and_shows_the_error_by_the_field() {
    let mut form = sample(Keymap::Standard);
    form.handle_key(ctrl('a'));
    press(&mut form, KeyCode::Backspace);
    assert_eq!(form.text("name").as_deref(), Some(""));
    assert!(form.error("name").is_some());
    assert!(!form.is_valid());
    assert_eq!(form.errors().len(), 1);

    tab_to(&mut form, 3);
    assert_eq!(form.handle_key(ctrl('s')), FormEvent::Pending);
    assert_eq!(
        form.focus,
        Focus::Field(0),
        "the first field with an error gets the focus"
    );
    let (buf, plan) = draw_to(&form, 100, 40);
    let shown = screen_text(&buf);
    assert!(shown.contains("This is required."), "{shown}");
    assert!(
        plan.rows
            .iter()
            .any(|r| matches!(r.kind, RowKind::Error(_)))
    );

    // The button says it is not available, and Enter on it does nothing.
    tab_to(&mut form, 5);
    assert_eq!(press(&mut form, KeyCode::Enter), FormEvent::Pending);
    assert_eq!(form.focus, Focus::Field(0));

    type_str(&mut form, "ok");
    assert!(form.is_valid());
    assert!(form.errors().is_empty());
    assert_eq!(form.handle_key(ctrl('s')), FormEvent::Accepted);
    assert_eq!(form.text("name").as_deref(), Some("ok"));
}

#[test]
fn an_error_waits_until_the_field_has_been_visited() {
    let mut form = Form::new(
        "t",
        Keymap::Standard,
        vec![
            Field::text("a", "A").required(),
            Field::text("b", "B").value("x"),
        ],
    );
    assert!(!form.is_valid());
    let plan = form.plan(SCREEN);
    assert!(
        !plan
            .rows
            .iter()
            .any(|r| matches!(r.kind, RowKind::Error(_)))
    );
    press(&mut form, KeyCode::Down);
    let plan = form.plan(SCREEN);
    assert!(
        plan.rows
            .iter()
            .any(|r| r.field == 0 && matches!(r.kind, RowKind::Error(_))),
        "left the field: now it says"
    );
}

#[test]
fn every_kind_of_field_can_be_checked_and_the_first_complaint_is_the_one_shown() {
    let mut form = Form::new(
        "t",
        Keymap::Standard,
        vec![
            Field::text("t", "T")
                .validate_text(|s| (s.len() < 3).then(|| "too short".into()))
                .validate_text(|s| (s != "abc").then(|| "not abc".into())),
            Field::choice("c", "C", ["x", "y"]).validate(|v| match v {
                Value::Choice(Some(c)) if c == "y" => None,
                _ => Some("must be y".into()),
            }),
            Field::checkbox("k", "K", false)
                .validate(|v| (*v != Value::Bool(true)).then(|| "must be on".into())),
            Field::list("l", "L").required(),
            Field::list("m", "M")
                .items(["ok", "bad"])
                .validate_text(|s| (s == "bad").then(|| "bad one".into())),
        ],
    );
    assert_eq!(form.error("t"), Some("too short"));
    assert_eq!(form.error("c"), Some("must be y"));
    assert_eq!(form.error("k"), Some("must be on"));
    assert_eq!(form.error("l"), Some("Add at least one entry."));
    assert_eq!(form.error("m"), Some("entry 2: bad one"));
    assert_eq!(form.errors().len(), 5);
    form.handle_key(ctrl('s'));
    assert_eq!(form.focus, Focus::Field(0));
    type_str(&mut form, "abc");
    assert_eq!(form.error("t"), None);
    let empty: Form = Form::new(
        "t",
        Keymap::Standard,
        vec![Field::choice("c", "C", Vec::<String>::new()).required()],
    );
    assert_eq!(empty.error("c"), Some("Choose one."));
    assert_eq!(empty.choice("c"), None);
}

#[test]
fn a_validators_message_is_cleaned_like_everything_else() {
    let form = Form::new(
        "t",
        Keymap::Standard,
        vec![Field::text("a", "A").validate(|_| Some("bad\u{1b}[31m thing\n".into()))],
    );
    let error = form.error("a").unwrap();
    assert!(!error.chars().any(char::is_control), "{error:?}");
}

// -- model: each kind of field ------------------------------------------------------------

#[test]
fn text_editing_works_in_the_standard_keymap() {
    let mut form = sample(Keymap::Standard);
    type_str(&mut form, "!");
    assert_eq!(form.text("name").as_deref(), Some("agent!"));
    form.handle_key(with(KeyCode::Left, KeyModifiers::SHIFT));
    form.handle_key(with(KeyCode::Left, KeyModifiers::SHIFT));
    type_str(&mut form, "X");
    assert_eq!(form.text("name").as_deref(), Some("agenX"));
    form.handle_key(ctrl('z'));
    assert_eq!(form.text("name").as_deref(), Some("agent!"));
    // Enter moves on: a single line has no second line.
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.focus, Focus::Field(1));
    assert_eq!(form.text("name").as_deref(), Some("agent!"));
    // In the multi-line text Enter adds a line, and Tab does not add an indent.
    press(&mut form, KeyCode::Enter);
    type_str(&mut form, "three");
    assert_eq!(form.focus, Focus::Field(1));
    assert_eq!(
        form.text("notes").as_deref(),
        Some("line one\nline two\nthree")
    );
    press(&mut form, KeyCode::Tab);
    assert_eq!(form.focus, Focus::Field(2));
    assert_eq!(
        form.text("notes").as_deref(),
        Some("line one\nline two\nthree")
    );
}

#[test]
fn copy_and_paste_go_through_the_clipboard_the_host_gives_the_form() {
    let mut form = sample(Keymap::Standard);
    form.handle_key(ctrl('a'));
    form.handle_key(ctrl('c'));
    assert_eq!(form.take_yanked().as_deref(), Some("agent"));
    assert_eq!(form.take_yanked(), None);
    press(&mut form, KeyCode::End);
    form.handle_key(ctrl('v'));
    assert_eq!(
        form.text("name").as_deref(),
        Some("agentagent"),
        "its own copy, with no host clipboard"
    );
    form.set_clipboard(Some("from outside\nline two".into()));
    form.handle_key(ctrl('v'));
    assert_eq!(
        form.text("name").as_deref(),
        Some("agentagentfrom outside line two")
    );
}

#[test]
fn pasted_text_is_cleaned_and_cut_to_what_the_field_takes() {
    let mut form = Form::new(
        "t",
        Keymap::Standard,
        vec![
            Field::text("a", "A").max_chars(8),
            Field::multiline("b", "B"),
        ],
    );
    form.paste("ab\u{1b}[31mc\r\nd\u{202e}e\tf");
    let a = form.text("a").unwrap();
    assert_eq!(a, "ab[31mc ");
    assert!(!a.chars().any(|c| c.is_control() || c == '\u{202e}'));
    assert_eq!(a.chars().count(), 8, "cut to the field's limit");
    type_str(&mut form, "zzz");
    assert_eq!(
        form.text("a").unwrap().chars().count(),
        8,
        "and typing stops there too"
    );
    press(&mut form, KeyCode::Tab);
    form.paste("x\r\ny\u{7}z\u{e001}\tw");
    assert_eq!(form.text("b").as_deref(), Some("x\nyz  w"));
}

#[test]
fn typed_bidi_overrides_are_dropped_without_affecting_multiline_text() {
    let mut form = Form::new(
        "t",
        Keymap::Standard,
        vec![Field::multiline("instructions", "Instructions")],
    );
    type_str(&mut form, "Keep this");
    press(&mut form, KeyCode::Char('\u{202e}'));
    press(&mut form, KeyCode::Enter);
    type_str(&mut form, "and this.");
    assert_eq!(
        form.text("instructions").as_deref(),
        Some("Keep this\nand this.")
    );
}

#[test]
fn text_given_to_the_form_is_cleaned_on_the_way_in() {
    let form = Form::new(
        "ti\u{1b}[2Jtle",
        Keymap::Standard,
        vec![
            Field::text("a", "La\u{1b}]0;x\u{7}bel")
                .value("v\u{1b}[31mal\nue\u{e000}")
                .help("he\u{9b}lp"),
            Field::multiline("b", "B").value("one\r\ntwo\u{1b}"),
            Field::choice("c", "C", ["o\u{1b}ne", "two"]),
            Field::list("l", "L").items(["/a\u{1b}b", "\u{7}", "  "]),
        ],
    );
    let bad = |s: &str| s.chars().any(|c| c.is_control() && c != '\n');
    assert!(!bad(form.title()));
    assert!(form.fields.iter().all(|f| !bad(&f.label)));
    assert!(
        form.fields
            .iter()
            .all(|f| f.help.as_deref().is_none_or(|h| !bad(h)))
    );
    assert_eq!(form.text("a").as_deref(), Some("v[31mal ue"));
    assert_eq!(form.text("b").as_deref(), Some("one\ntwo"));
    assert_eq!(form.choice("c"), Some("one"));
    assert_eq!(form.items("l"), Some(vec!["/ab".to_string()]));
}

#[test]
fn a_choice_changes_with_the_arrows_space_home_end_and_letters() {
    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 2);
    assert_eq!(form.choice("model"), Some("medium"));
    press(&mut form, KeyCode::Right);
    assert_eq!(form.choice("model"), Some("large"));
    press(&mut form, KeyCode::Right);
    assert_eq!(form.choice("model"), Some("small"), "round the list");
    press(&mut form, KeyCode::Left);
    assert_eq!(form.choice("model"), Some("large"));
    press(&mut form, KeyCode::Home);
    assert_eq!(form.choice("model"), Some("small"));
    press(&mut form, KeyCode::End);
    assert_eq!(form.choice("model"), Some("large"));
    press(&mut form, KeyCode::Char(' '));
    assert_eq!(form.choice("model"), Some("small"));
    press(&mut form, KeyCode::Char('M'));
    assert_eq!(
        form.choice("model"),
        Some("medium"),
        "a letter finds an option, in any case"
    );
    press(&mut form, KeyCode::Char('z'));
    assert_eq!(
        form.choice("model"),
        Some("medium"),
        "no such option: no change"
    );
    assert_eq!(form.focus, Focus::Field(2));
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.focus, Focus::Field(3));
    assert_eq!(form.choice_index("model"), Some(1));
}

#[test]
fn a_checkbox_toggles_with_space_and_enter() {
    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 3);
    press(&mut form, KeyCode::Char(' '));
    assert_eq!(form.checked("web"), Some(true));
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.checked("web"), Some(false));
    press(&mut form, KeyCode::Char('x'));
    assert_eq!(
        form.checked("web"),
        Some(false),
        "no bare-letter commands in the standard keymap"
    );
}

#[test]
fn a_list_adds_edits_removes_and_moves_entries() {
    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 4);
    // Edit the first entry.
    press(&mut form, KeyCode::Enter);
    type_str(&mut form, "x");
    assert_eq!(form.items("dirs").unwrap()[0], "/a", "not kept until it is");
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.items("dirs").unwrap(), ["/ax", "/b"]);
    // The add row.
    press(&mut form, KeyCode::Down);
    press(&mut form, KeyCode::Down);
    press(&mut form, KeyCode::Enter);
    type_str(&mut form, "  /c  ");
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.items("dirs").unwrap(), ["/ax", "/b", "/c"], "trimmed");
    // Insert adds after the selection.
    press(&mut form, KeyCode::Up);
    press(&mut form, KeyCode::Insert);
    type_str(&mut form, "/mid");
    press(&mut form, KeyCode::Enter);
    assert_eq!(
        form.items("dirs").unwrap(),
        ["/ax", "/b", "/mid", "/c"].map(String::from)
    );
    // Move and remove.
    form.handle_key(with(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!(
        form.items("dirs").unwrap(),
        ["/ax", "/mid", "/b", "/c"].map(String::from)
    );
    form.handle_key(with(KeyCode::Down, KeyModifiers::ALT));
    form.handle_key(with(KeyCode::Down, KeyModifiers::ALT));
    assert_eq!(
        form.items("dirs").unwrap(),
        ["/ax", "/b", "/c", "/mid"].map(String::from)
    );
    press(&mut form, KeyCode::Delete);
    assert_eq!(
        form.items("dirs").unwrap(),
        ["/ax", "/b", "/c"].map(String::from)
    );
    press(&mut form, KeyCode::Home);
    press(&mut form, KeyCode::Delete);
    assert_eq!(form.items("dirs").unwrap(), ["/b", "/c"].map(String::from));
    // Ctrl-N adds too.
    press(&mut form, KeyCode::End);
    form.handle_key(ctrl('n'));
    type_str(&mut form, "/n");
    press(&mut form, KeyCode::Enter);
    assert_eq!(
        form.items("dirs").unwrap(),
        ["/b", "/c", "/n"].map(String::from)
    );
}

#[test]
fn an_empty_entry_is_not_kept_and_leaving_a_list_keeps_what_was_typed() {
    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 4);
    press(&mut form, KeyCode::Insert);
    press(&mut form, KeyCode::Enter);
    assert_eq!(
        form.items("dirs").unwrap().len(),
        2,
        "an entry left empty goes"
    );
    press(&mut form, KeyCode::Insert);
    type_str(&mut form, "/kept");
    press(&mut form, KeyCode::Tab);
    assert_eq!(form.focus, Focus::Ok);
    assert_eq!(form.items("dirs").unwrap().len(), 3);
    assert!(form.items("dirs").unwrap().contains(&"/kept".to_string()));
    // Ctrl-S commits what is being typed too.
    tab_to(&mut form, 4);
    press(&mut form, KeyCode::Insert);
    type_str(&mut form, "/last");
    assert_eq!(form.handle_key(ctrl('s')), FormEvent::Accepted);
    assert!(form.items("dirs").unwrap().contains(&"/last".to_string()));
}

#[test]
fn esc_in_a_list_entry_drops_that_edit_only() {
    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 4);
    press(&mut form, KeyCode::Insert);
    type_str(&mut form, "/new");
    assert_eq!(
        press(&mut form, KeyCode::Esc),
        FormEvent::Pending,
        "the entry, not the form"
    );
    assert_eq!(
        form.items("dirs").unwrap(),
        ["/a", "/b"],
        "a new entry goes"
    );
    press(&mut form, KeyCode::Enter);
    type_str(&mut form, "zzz");
    assert_eq!(press(&mut form, KeyCode::Esc), FormEvent::Pending);
    assert_eq!(
        form.items("dirs").unwrap(),
        ["/a", "/b"],
        "an old entry keeps what it had"
    );
    assert_eq!(
        press(&mut form, KeyCode::Esc),
        FormEvent::Cancelled,
        "and now the form"
    );
}

#[test]
fn entries_are_checked_one_by_one_and_the_error_names_the_entry() {
    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 4);
    press(&mut form, KeyCode::Down);
    press(&mut form, KeyCode::Enter);
    type_str(&mut form, "?");
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.error("dirs"), Some("entry 2: no question marks"));
    assert_eq!(form.handle_key(ctrl('s')), FormEvent::Pending);
    let (buf, _) = draw_to(&form, 100, 40);
    assert!(screen_text(&buf).contains("entry 2: no question marks"));
}

// -- model: the vim keymap -----------------------------------------------------------------

#[test]
fn vim_text_starts_in_normal_mode_and_esc_leaves_insert_before_it_can_cancel() {
    let mut form = sample(Keymap::Vim);
    let mode = |f: &Form| match &f.fields[0].body {
        Body::Text { ed, .. } => ed.mode(),
        _ => unreachable!(),
    };
    assert_eq!(mode(&form), Mode::Normal);
    press(&mut form, KeyCode::Char('A'));
    assert_eq!(mode(&form), Mode::Insert);
    type_str(&mut form, "xy");
    assert_eq!(form.text("name").as_deref(), Some("agentxy"));
    assert_eq!(press(&mut form, KeyCode::Esc), FormEvent::Pending);
    assert_eq!(
        mode(&form),
        Mode::Normal,
        "the first Esc only leaves insert mode"
    );
    assert!(form.hint().contains("cancel the form"), "{}", form.hint());
    assert_eq!(
        press(&mut form, KeyCode::Esc),
        FormEvent::Cancelled,
        "the second cancels"
    );
}

#[test]
fn vim_esc_in_a_pending_command_or_visual_mode_is_the_editors() {
    let mut form = sample(Keymap::Vim);
    press(&mut form, KeyCode::Char('d'));
    assert_eq!(
        press(&mut form, KeyCode::Esc),
        FormEvent::Pending,
        "a half-typed command"
    );
    press(&mut form, KeyCode::Char('v'));
    assert_eq!(
        press(&mut form, KeyCode::Esc),
        FormEvent::Pending,
        "visual mode"
    );
    press(&mut form, KeyCode::Char(':'));
    assert_eq!(
        press(&mut form, KeyCode::Esc),
        FormEvent::Pending,
        "a command line"
    );
    assert_eq!(press(&mut form, KeyCode::Esc), FormEvent::Cancelled);
}

#[test]
fn vim_ctrl_c_is_esc_and_ctrl_s_accepts_from_insert_mode() {
    let mut form = sample(Keymap::Vim);
    press(&mut form, KeyCode::Char('i'));
    assert_eq!(form.handle_key(ctrl('c')), FormEvent::Pending);
    assert_eq!(form.handle_key(ctrl('c')), FormEvent::Cancelled);

    let mut form = sample(Keymap::Vim);
    press(&mut form, KeyCode::Char('i'));
    type_str(&mut form, "q");
    assert_eq!(form.handle_key(ctrl('s')), FormEvent::Accepted);
    assert!(form.text("name").unwrap().contains('q'));
}

#[test]
fn vim_leaving_a_field_puts_its_editor_back_in_normal_mode() {
    let mut form = sample(Keymap::Vim);
    press(&mut form, KeyCode::Char('i'));
    press(&mut form, KeyCode::Tab);
    press(&mut form, KeyCode::BackTab);
    let Body::Text { ed, .. } = &form.fields[0].body else {
        unreachable!()
    };
    assert_eq!(ed.mode(), Mode::Normal);
    // In insert mode Enter leaves a single line for the next field, Up and Down too.
    press(&mut form, KeyCode::Char('i'));
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.focus, Focus::Field(1));
    press(&mut form, KeyCode::Char('i'));
    press(&mut form, KeyCode::Enter);
    assert_eq!(
        form.focus,
        Focus::Field(1),
        "a multi-line text takes the new line"
    );
    assert_eq!(form.text("notes").unwrap().lines().count(), 3);
    press(&mut form, KeyCode::Esc);
    press(&mut form, KeyCode::Char('j'));
    assert_eq!(
        form.focus,
        Focus::Field(1),
        "j in normal mode moves in the text"
    );
}

#[test]
fn vim_esc_on_anything_but_a_text_cancels_at_once() {
    for to in [2, 3, 4, 5] {
        let mut form = sample(Keymap::Vim);
        tab_to(&mut form, to);
        assert_eq!(
            press(&mut form, KeyCode::Esc),
            FormEvent::Cancelled,
            "field {to}"
        );
    }
}

#[test]
fn vim_list_entries_use_the_same_two_step_esc() {
    let mut form = sample(Keymap::Vim);
    tab_to(&mut form, 4);
    press(&mut form, KeyCode::Char('a'));
    type_str(&mut form, "/new");
    assert_eq!(
        press(&mut form, KeyCode::Esc),
        FormEvent::Pending,
        "out of insert mode"
    );
    assert_eq!(
        form.items("dirs").unwrap(),
        ["/a", "/b"],
        "the new entry is not in the list yet"
    );
    assert!(form.hint().contains("Esc"), "{}", form.hint());
    assert_eq!(
        press(&mut form, KeyCode::Esc),
        FormEvent::Pending,
        "drops the entry"
    );
    assert_eq!(form.items("dirs").unwrap(), ["/a", "/b"]);
    assert_eq!(
        press(&mut form, KeyCode::Esc),
        FormEvent::Cancelled,
        "then the form"
    );
}

#[test]
fn vim_list_keys() {
    let mut form = sample(Keymap::Vim);
    tab_to(&mut form, 4);
    press(&mut form, KeyCode::Char('a'));
    type_str(&mut form, "/c");
    press(&mut form, KeyCode::Enter);
    assert_eq!(
        form.items("dirs").unwrap(),
        ["/a", "/c", "/b"],
        "a adds after the selection"
    );
    press(&mut form, KeyCode::Char('K'));
    assert_eq!(form.items("dirs").unwrap(), ["/c", "/a", "/b"]);
    press(&mut form, KeyCode::Char('x'));
    assert_eq!(form.items("dirs").unwrap(), ["/a", "/b"]);
    press(&mut form, KeyCode::Char('e'));
    type_str(&mut form, "!");
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.items("dirs").unwrap(), ["/a!", "/b"]);
}

#[test]
fn vim_choice_and_checkbox_keys() {
    let mut form = sample(Keymap::Vim);
    tab_to(&mut form, 2);
    press(&mut form, KeyCode::Char('l'));
    assert_eq!(form.choice("model"), Some("large"));
    press(&mut form, KeyCode::Char('h'));
    press(&mut form, KeyCode::Char('h'));
    assert_eq!(form.choice("model"), Some("small"));
    press(&mut form, KeyCode::Char('j'));
    assert_eq!(form.focus, Focus::Field(3));
    press(&mut form, KeyCode::Char('x'));
    assert_eq!(form.checked("web"), Some(true));
    press(&mut form, KeyCode::Char('k'));
    assert_eq!(form.focus, Focus::Field(2));
}

#[test]
fn vim_p_pastes_what_the_host_put_on_its_clipboard() {
    let mut form = sample(Keymap::Vim);
    form.set_clipboard(Some("PASTED".into()));
    press(&mut form, KeyCode::Char('p'));
    assert!(
        form.text("name").unwrap().contains("PASTED"),
        "{:?}",
        form.text("name")
    );
}

// -- layout --------------------------------------------------------------------------------------

#[test]
fn text_wraps_at_spaces_and_inside_long_words_and_keeps_every_character() {
    let lines = [
        "aaa bbb ccc".to_string(),
        String::new(),
        "0123456789".into(),
        "日本語日本語".into(),
    ];
    let rows = layout::wrap_lines(&lines, 7);
    let shown: Vec<String> = rows
        .iter()
        .map(|r| {
            lines[r.line]
                .chars()
                .skip(r.from)
                .take(r.to - r.from)
                .collect()
        })
        .collect();
    assert_eq!(
        shown,
        ["aaa ", "bbb ccc", "", "0123456", "789", "日本語", "日本語"].map(String::from)
    );
    for line in 0..lines.len() {
        let mine: Vec<_> = rows.iter().filter(|r| r.line == line).collect();
        assert!(mine.last().unwrap().last);
        assert_eq!(mine[0].from, 0);
        for pair in mine.windows(2) {
            assert_eq!(pair[0].to, pair[1].from, "nothing lost between rows");
            assert!(!pair[0].last);
        }
    }
    assert_eq!(layout::wrap_lines(&[], 5).len(), 1);
    assert_eq!(
        layout::wrap_lines(&["x".into()], 0).len(),
        1,
        "no width does not loop"
    );
}

#[test]
fn the_cursor_and_a_screen_place_map_to_each_other_across_wrapped_rows() {
    let lines = vec!["aaa bbb ccc".to_string(), "日本".to_string()];
    let rows = layout::wrap_lines(&lines, 7);
    assert_eq!(layout::cursor_at(&rows, &lines, (0, 0)), (0, 0));
    assert_eq!(
        layout::cursor_at(&rows, &lines, (0, 4)),
        (1, 0),
        "a wrap point belongs to the next row"
    );
    assert_eq!(layout::cursor_at(&rows, &lines, (0, 11)), (1, 7));
    assert_eq!(layout::cursor_at(&rows, &lines, (1, 1)), (2, 2));
    assert_eq!(
        layout::cursor_at(&rows, &lines, (9, 9)),
        (0, 0),
        "a line that is not there"
    );
    for line in 0..2 {
        for col in 0..=lines[line].chars().count() {
            let (r, x) = layout::cursor_at(&rows, &lines, (line, col));
            let back = layout::char_at(&rows, &lines, r, x);
            assert_eq!(
                back,
                (line, col),
                "line {line} col {col} via row {r} column {x}"
            );
        }
    }
    assert_eq!(
        layout::char_at(&rows, &lines, 0, 50),
        (0, 3),
        "beyond a wrapped row: its last character"
    );
    assert_eq!(
        layout::char_at(&rows, &lines, 99, 0).0,
        1,
        "a row past the end is the last"
    );
}

#[test]
fn a_single_line_scrolls_to_keep_its_cursor_in_view() {
    assert_eq!(layout::window_skip("abcdef", 3, 10), 0);
    assert_eq!(layout::window_skip("abcdef", 6, 6), 1);
    assert_eq!(layout::window_skip("abcdef", 6, 0), 0);
    let (cells, cut) = layout::place("abcdef", 0, 6, 1, 5);
    assert!(!cut);
    assert_eq!(
        cells.iter().map(|c| c.text.as_str()).collect::<String>(),
        "bcdef"
    );
    let (cells, cut) = layout::place("abcdef", 0, 6, 0, 4);
    assert!(cut);
    assert_eq!(cells.len(), 4);
    assert_eq!(layout::char_in_window("abcdef", 1, 0), 1);
    assert_eq!(layout::char_in_window("abcdef", 0, 50), 6);
    assert_eq!(layout::char_in_window("日本", 0, 2), 1);
}

#[test]
fn the_plan_scrolls_to_the_focused_field_and_the_wheel_lets_go_of_the_focus() {
    let fields: Vec<Field> = (0..12)
        .map(|i| Field::text(&format!("f{i}"), &format!("Field {i}")).help("some help"))
        .collect();
    let mut form = Form::new("Many", Keymap::Standard, fields);
    let small = Rect::new(0, 0, 60, 14);
    let first = form.plan(small);
    assert_eq!(first.scroll, 0);
    assert!(first.more_below && !first.more_above);
    assert!(first.rows.iter().all(|r| r.field < 5));
    for _ in 0..8 {
        press(&mut form, KeyCode::Down);
        form.fit(small);
    }
    let plan = form.plan(small);
    assert!(plan.scroll > 0);
    assert!(
        plan.rows
            .iter()
            .any(|r| r.field == 8 && r.kind == RowKind::Label),
        "the focused field is on screen"
    );
    assert!(plan.more_above);
    form.handle_mouse(small, mouse(MouseEventKind::ScrollUp, 30, 7));
    let up = form.plan(small);
    assert_eq!(
        up.scroll,
        plan.scroll - 3,
        "the wheel moves the view and the view stays there"
    );
    form.fit(small);
    assert_eq!(form.plan(small).scroll, up.scroll);
    press(&mut form, KeyCode::Down);
    assert!(
        form.plan(small)
            .rows
            .iter()
            .any(|r| r.field == 9 && r.kind == RowKind::Label),
        "a key brings the focus back into view"
    );
}

// -- mouse -----------------------------------------------------------------------------------------

#[test]
fn a_click_hits_what_was_drawn() {
    let form = sample(Keymap::Standard);
    let plan = form.plan(SCREEN);
    plan_is_sane(&plan, SCREEN);
    for row in &plan.rows {
        let hit = plan.hit(row.content.x + 1, row.y);
        match row.kind {
            RowKind::Input(k) => assert_eq!(
                hit,
                Some(Hit::Input {
                    field: row.field,
                    row: k,
                    col: 1
                })
            ),
            _ => assert_eq!(hit, Some(Hit::Field(row.field))),
        }
        assert_eq!(
            plan.hit(row.rect.x, row.y),
            Some(Hit::Field(row.field)),
            "the gutter"
        );
    }
    let (ok, cancel) = (plan.buttons[0].1, plan.buttons[1].1);
    assert_eq!(plan.hit(ok.x, ok.y), Some(Hit::Button(Button::Ok)));
    assert_eq!(
        plan.hit(cancel.right() - 1, cancel.y),
        Some(Hit::Button(Button::Cancel))
    );
    assert_eq!(
        plan.hit(ok.x, ok.y - 1),
        None,
        "the row above the buttons holds the hint"
    );
    assert_eq!(plan.hit(0, 0), None);
    assert!(!plan.contains(0, 0));
    assert!(plan.contains(plan.outer.x, plan.outer.y));
    // Words drawn are where the plan says: the label of each field is on its label row.
    let (buf, _) = draw_to(&form, 100, 40);
    for (i, label) in ["Name", "Instructions", "Model"].iter().enumerate() {
        let row = plan
            .rows
            .iter()
            .find(|r| r.field == i && r.kind == RowKind::Label)
            .unwrap();
        assert!(row_text(&buf, row.y).contains(label), "{label}");
    }
    assert!(row_text(&buf, ok.y).contains("OK"));
    assert!(row_text(&buf, cancel.y).contains("Cancel"));
}

#[test]
fn clicking_a_field_focuses_it_and_acts_on_it() {
    let mut form = sample(Keymap::Standard);
    let plan = form.plan(SCREEN);

    // A single-line text puts the cursor where it was clicked.
    let r = input_row(&plan, 0, 0);
    assert_eq!(
        click(&mut form, SCREEN, r.content.x + 2, r.y),
        FormEvent::Pending
    );
    assert_eq!(form.focus, Focus::Field(0));
    type_str(&mut form, "-");
    assert_eq!(form.text("name").as_deref(), Some("ag-ent"));

    // A multi-line text, on its second row.
    let r = input_row(&plan, 1, 1);
    click(&mut form, SCREEN, r.content.x + 3, r.y);
    assert_eq!(form.focus, Focus::Field(1));
    type_str(&mut form, "_");
    assert_eq!(form.text("notes").as_deref(), Some("line one\nlin_e two"));

    // A choice: the arrows step, the middle only focuses.
    let plan = form.plan(SCREEN);
    let r = input_row(&plan, 2, 0);
    click(&mut form, SCREEN, r.content.x + 6, r.y);
    assert_eq!(
        (form.focus, form.choice("model")),
        (Focus::Field(2), Some("medium"))
    );
    click(&mut form, SCREEN, r.content.right() - 1, r.y);
    assert_eq!(form.choice("model"), Some("large"));
    click(&mut form, SCREEN, r.content.x, r.y);
    click(&mut form, SCREEN, r.content.x, r.y);
    assert_eq!(form.choice("model"), Some("small"));

    // A checkbox toggles.
    let r = input_row(&plan, 3, 0);
    click(&mut form, SCREEN, r.content.x + 8, r.y);
    assert_eq!(
        (form.focus, form.checked("web")),
        (Focus::Field(3), Some(true))
    );
    click(&mut form, SCREEN, r.content.x + 8, r.y);
    assert_eq!(form.checked("web"), Some(false));
}

#[test]
fn clicking_in_a_list_selects_edits_adds_and_removes() {
    let mut form = sample(Keymap::Standard);
    let plan = form.plan(SCREEN);
    let (second, add) = (input_row(&plan, 4, 1), input_row(&plan, 4, 2));
    click(&mut form, SCREEN, second.content.x + 4, second.y);
    let sel = |f: &Form| match &f.fields[4].body {
        Body::List { sel, .. } => *sel,
        _ => unreachable!(),
    };
    assert_eq!((form.focus, sel(&form)), (Focus::Field(4), 1));
    // A second click on the selected entry edits it.
    click(&mut form, SCREEN, second.content.x + 4, second.y);
    type_str(&mut form, "!");
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.items("dirs").unwrap(), ["/a", "/b!"]);
    // The add row adds an entry and edits it.
    click(&mut form, SCREEN, add.content.x + 2, add.y);
    type_str(&mut form, "/new");
    press(&mut form, KeyCode::Enter);
    assert_eq!(form.items("dirs").unwrap(), ["/a", "/b!", "/new"]);
    // A click on the mark at the end of a row removes the entry.
    let plan = form.plan(SCREEN);
    let first = input_row(&plan, 4, 0);
    click(&mut form, SCREEN, first.content.right() - 1, first.y);
    assert_eq!(form.items("dirs").unwrap(), ["/b!", "/new"]);
}

#[test]
fn clicking_elsewhere_while_typing_an_entry_keeps_it_and_clicking_a_button_acts() {
    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 4);
    press(&mut form, KeyCode::Insert);
    type_str(&mut form, "/typed");
    let plan = form.plan(SCREEN);
    let r = input_row(&plan, 0, 0);
    click(&mut form, SCREEN, r.content.x, r.y);
    assert_eq!(form.focus, Focus::Field(0));
    assert!(form.items("dirs").unwrap().contains(&"/typed".to_string()));

    let plan = form.plan(SCREEN);
    let cancel = plan.buttons[1].1;
    assert_eq!(
        click(&mut form, SCREEN, 0, 0),
        FormEvent::Pending,
        "outside: nothing"
    );
    assert_eq!(
        click(&mut form, SCREEN, cancel.x, cancel.y),
        FormEvent::Cancelled
    );

    let mut form = sample(Keymap::Standard);
    let ok = form.plan(SCREEN).buttons[0].1;
    assert_eq!(
        click(&mut form, SCREEN, ok.x + 1, ok.y),
        FormEvent::Accepted
    );

    let mut form = sample(Keymap::Standard);
    form.handle_key(ctrl('a'));
    press(&mut form, KeyCode::Backspace);
    tab_to(&mut form, 2);
    let ok = form.plan(SCREEN).buttons[0].1;
    assert_eq!(
        click(&mut form, SCREEN, ok.x + 1, ok.y),
        FormEvent::Pending,
        "invalid: refused"
    );
    assert_eq!(form.focus, Focus::Field(0));
}

#[test]
fn dragging_in_a_standard_text_selects() {
    let mut form = sample(Keymap::Standard);
    let plan = form.plan(SCREEN);
    let r = input_row(&plan, 0, 0);
    click(&mut form, SCREEN, r.content.x + 1, r.y);
    form.handle_mouse(
        SCREEN,
        mouse(
            MouseEventKind::Drag(MouseButton::Left),
            r.content.x + 4,
            r.y,
        ),
    );
    type_str(&mut form, "Z");
    assert_eq!(form.text("name").as_deref(), Some("aZt"));
}

// -- drawing ---------------------------------------------------------------------------------------

#[test]
fn the_form_draws_its_title_fields_values_help_and_buttons() {
    let form = sample(Keymap::Standard);
    let (buf, plan) = draw_to(&form, 100, 40);
    let shown = screen_text(&buf);
    for word in [
        "Agent settings",
        "Name",
        "agent",
        "A short name for this agent.",
        "Instructions",
        "line one",
        "line two",
        "‹ medium",
        "[ ] Allow web access",
        "1. /a",
        "2. /b",
        "+ Add an entry",
        "OK (Ctrl-S)",
        "Cancel (Esc)",
        "Tab next field",
    ] {
        assert!(shown.contains(word), "{word:?} missing from\n{shown}");
    }
    no_controls(&buf);
    nothing_outside(&buf, plan.outer);
    assert!(
        plan.outer.width <= 100 && plan.outer.width >= 60,
        "{:?}",
        plan.outer
    );
}

#[test]
fn vim_shows_its_mode_and_the_standard_keymap_shows_the_row_of_a_long_text() {
    let mut form = sample(Keymap::Vim);
    let (buf, _) = draw_to(&form, 100, 40);
    assert!(screen_text(&buf).contains("NORMAL"));
    press(&mut form, KeyCode::Char('i'));
    let (buf, _) = draw_to(&form, 100, 40);
    assert!(screen_text(&buf).contains("INSERT"));
    let mut form = sample(Keymap::Standard);
    tab_to(&mut form, 1);
    let (buf, _) = draw_to(&form, 100, 40);
    assert!(screen_text(&buf).contains(" 2/2 "), "{}", screen_text(&buf));
}

#[test]
fn the_form_clips_safely_on_every_size_and_never_draws_outside_its_area() {
    let sizes = [
        (100, 40),
        (80, 24),
        (60, 16),
        (40, 12),
        (30, 8),
        (20, 6),
        (12, 5),
        (9, 4),
        (5, 3),
        (3, 3),
        (2, 2),
        (1, 1),
        (200, 60),
        (100, 3),
        (3, 40),
    ];
    for keymap in [Keymap::Standard, Keymap::Vim] {
        for (w, h) in sizes {
            // With an error showing, which makes it taller still.
            let mut form = sample(keymap);
            if let Body::Text { ed, .. } = &mut form.fields[0].body {
                ed.set_text("");
            }
            form.fields[0].revalidate();
            assert_eq!(form.handle_key(ctrl('s')), FormEvent::Pending);
            for field in [0, 1, 2, 3, 4, 5] {
                let last = form.fields.len();
                tab_to(&mut form, field.min(last));
                form.fit(Rect::new(0, 0, w, h));
                let (buf, plan) = draw_to(&form, w, h);
                plan_is_sane(&plan, Rect::new(0, 0, w, h));
                nothing_outside(&buf, plan.outer);
                no_controls(&buf);
                if let Some(at) = cursor_at_frame(&form, w, h) {
                    assert!(
                        crate::view::Geometry::contains(plan.body, at.0, at.1),
                        "{w}x{h} {at:?}"
                    );
                }
            }
        }
    }
}

/// Where the cursor was put when the form was drawn at this size.
fn cursor_at_frame(form: &Form, w: u16, h: u16) -> Option<(u16, u16)> {
    let plan = form.plan(Rect::new(0, 0, w, h));
    draw::cursor_position(form, &plan).map(|p| (p.x, p.y))
}

#[test]
fn a_roomy_screen_shows_every_field_and_a_small_one_shows_the_focused_one() {
    let form = sample(Keymap::Standard);
    let plan = form.plan(SCREEN);
    assert!(!plan.more_above && !plan.more_below);
    assert_eq!(
        plan.rows
            .iter()
            .filter(|r| r.kind == RowKind::Label)
            .count(),
        4,
        "the checkbox has no label row"
    );

    let mut form = sample(Keymap::Standard);
    let small = Rect::new(0, 0, 50, 10);
    tab_to(&mut form, 4);
    form.fit(small);
    let (buf, plan) = draw_to(&form, 50, 10);
    assert!(plan.more_above);
    assert!(screen_text(&buf).contains("Directories") || screen_text(&buf).contains("/a"));
    assert!(plan.rows.iter().any(|r| r.field == 4));
    assert!(screen_text(&buf).contains('▲'));
}

#[test]
fn a_form_keeps_a_blank_row_inside_its_border_only_when_the_screen_can_spare_it() {
    let form = sample(Keymap::Standard);
    let roomy = form.plan(SCREEN);
    assert_eq!(
        roomy.inner.y,
        roomy.outer.y + 2,
        "a row under the top border"
    );
    assert_eq!(
        roomy.inner.bottom() + 1,
        roomy.outer.bottom() - 1,
        "a row above the bottom border"
    );
    // A screen that holds the form with nothing over: no padding, and nothing scrolls that did not.
    let snug = form.plan(Rect::new(0, 0, SCREEN.width, roomy.outer.height));
    assert_eq!(snug.inner.y, snug.outer.y + 1);
    assert!(!snug.more_above && !snug.more_below);
}

#[test]
fn the_cursor_is_put_in_the_text_being_edited() {
    let mut form = sample(Keymap::Standard);
    let plan = form.plan(SCREEN);
    let r = input_row(&plan, 0, 0);
    let at = draw::cursor_position(&form, &plan).unwrap();
    assert_eq!((at.x, at.y), (r.content.x + 5, r.y), "after `agent`");
    tab_to(&mut form, 1);
    let plan = form.plan(SCREEN);
    let r = input_row(&plan, 1, 1);
    let at = draw::cursor_position(&form, &plan).unwrap();
    assert_eq!((at.x, at.y), (r.content.x + 8, r.y));
    tab_to(&mut form, 2);
    assert_eq!(draw::cursor_position(&form, &form.plan(SCREEN)), None);
    // A long single line scrolls to keep the cursor visible.
    let mut form = Form::new(
        "t",
        Keymap::Standard,
        vec![Field::text("a", "A").value(&"x".repeat(300))],
    );
    form.fit(Rect::new(0, 0, 40, 12));
    let plan = form.plan(Rect::new(0, 0, 40, 12));
    let at = draw::cursor_position(&form, &plan).unwrap();
    assert!(crate::view::Geometry::contains(plan.body, at.x, at.y));
    let (buf, _) = draw_to(&form, 40, 12);
    assert!(screen_text(&buf).contains("xxxxxxxx"));
}

#[test]
fn hostile_text_never_reaches_a_cell_as_a_control_character() {
    let evil = "\u{1b}]0;pwned\u{7}\u{1b}[2J\u{9b}31m\u{202e}\u{e000}\u{0}";
    let mut form = Form::new(
        &format!("T{evil}"),
        Keymap::Standard,
        vec![
            Field::text("a", &format!("L{evil}"))
                .value(&format!("v{evil}"))
                .help(&format!("h{evil}"))
                .validate(|_| Some("e\u{1b}[31m\u{7}".into())),
            Field::multiline("b", &format!("M{evil}")).value(&format!("m{evil}\n{evil}")),
            Field::choice("c", "C", [format!("o{evil}"), format!("p{evil}")]),
            Field::checkbox("d", &format!("D{evil}"), true),
            Field::list("e", &format!("E{evil}")).items([format!("i{evil}")]),
        ],
    );
    form.paste(&format!("pasted{evil}"));
    tab_to(&mut form, 4);
    press(&mut form, KeyCode::Enter);
    form.paste(&format!("entry{evil}"));
    press(&mut form, KeyCode::Enter);
    form.handle_key(ctrl('s'));
    for (w, h) in [(100, 40), (30, 10)] {
        let (buf, _) = draw_to(&form, w, h);
        no_controls(&buf);
    }
    for (_, value) in form.values() {
        let strings: Vec<String> = match value {
            Value::Text(t) => vec![t],
            Value::Choice(c) => c.into_iter().collect(),
            Value::List(l) => l,
            Value::Bool(_) => vec![],
        };
        for s in strings {
            assert!(
                !s.chars()
                    .any(|c| (c.is_control() && c != '\n') || c == '\u{202e}' || c == '\u{e000}'),
                "{s:?}"
            );
        }
    }
}

// -- random input ------------------------------------------------------------------------------------

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next()).unwrap_or(0) % n.max(1)
    }
}

fn kitchen_sink(keymap: Keymap) -> Form {
    Form::new(
        "Everything",
        keymap,
        vec![
            Field::text("name", "Name")
                .value("agent é😀")
                .help("A short name; it is also used for the file.")
                .required()
                .max_chars(40),
            Field::multiline("notes", "Instructions")
                .value("fn main() {\n    println!(\"hi\");\n}\n\n- item é😀\n日本語 text that goes on and on and on and on and on and on")
                .max_chars(400),
            Field::choice("model", "Model", ["small", "medium", "large", "日本"]),
            Field::checkbox("web", "Allow web access", false),
            Field::list("dirs", "Directories")
                .items(["/a", "/b/c", "/日本/語"])
                .validate_text(|p| p.contains('?').then(|| "no question marks".into())),
            Field::list("empty", "Nothing yet").required(),
        ],
    )
}

fn random_key(rng: &mut Lcg) -> KeyEvent {
    const CHARS: &[char] = &[
        'a', 'b', 'i', 'a', 'o', 'x', 'd', 'j', 'k', 'h', 'l', 'p', 'u', 'v', 'V', 'w', 'e', 'A',
        'J', 'K', ' ', '0', '$', ':', '"', 'é', '😀', '日', '?', '/', '-', '*', '\u{7}', '\u{1b}',
    ];
    const CODES: &[KeyCode] = &[
        KeyCode::Enter,
        KeyCode::Backspace,
        KeyCode::Delete,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Insert,
        KeyCode::F(2),
        KeyCode::Esc,
    ];
    let mods = [
        KeyModifiers::NONE,
        KeyModifiers::NONE,
        KeyModifiers::NONE,
        KeyModifiers::SHIFT,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL,
    ][rng.below(6)];
    match rng.below(10) {
        0..=3 => KeyEvent::new(CODES[rng.below(CODES.len())], mods),
        4 => KeyEvent::new(
            KeyCode::Char(['a', 'c', 'x', 'v', 'z', 'y', 'n', 'w', 'h', 'j', '['][rng.below(11)]),
            KeyModifiers::CONTROL,
        ),
        _ => KeyEvent::new(KeyCode::Char(CHARS[rng.below(CHARS.len())]), mods),
    }
}

#[test]
fn random_keys_clicks_and_pastes_never_panic_and_keep_the_form_sound() {
    let sizes = [
        Rect::new(0, 0, 100, 40),
        Rect::new(0, 0, 60, 14),
        Rect::new(0, 0, 36, 9),
        Rect::new(0, 0, 14, 5),
        Rect::new(0, 0, 4, 3),
        Rect::new(0, 0, 120, 8),
    ];
    for keymap in [Keymap::Standard, Keymap::Vim] {
        for seed in 0..10u64 {
            let mut rng =
                Lcg(seed.wrapping_mul(0x9e37_79b9) + 1 + u64::from(keymap == Keymap::Vim) * 77);
            let mut form = kitchen_sink(keymap);
            let mut area = sizes[0];
            let mut accepted = 0;
            for step in 0..1200 {
                if rng.below(40) == 0 {
                    area = sizes[rng.below(sizes.len())];
                }
                let event = match rng.below(12) {
                    0 => {
                        let kind = [
                            MouseEventKind::Down(MouseButton::Left),
                            MouseEventKind::Drag(MouseButton::Left),
                            MouseEventKind::ScrollUp,
                            MouseEventKind::ScrollDown,
                            MouseEventKind::Moved,
                        ][rng.below(5)];
                        let (c, r) = (
                            u16::try_from(rng.below(130)).unwrap_or(0),
                            u16::try_from(rng.below(45)).unwrap_or(0),
                        );
                        form.handle_mouse(area, mouse(kind, c, r))
                    }
                    1 => {
                        let junk = [
                            "x\u{1b}[31my",
                            "multi\nline\r\ntext\ttab",
                            "日本語 é😀",
                            "",
                            &"long ".repeat(200),
                        ];
                        form.paste(junk[rng.below(junk.len())]);
                        FormEvent::Pending
                    }
                    2 if rng.below(3) == 0 => {
                        form.set_clipboard(Some("clip\nboard".into()));
                        FormEvent::Pending
                    }
                    _ => {
                        // Keep Esc and Ctrl-S from ending every run in a few keys.
                        let k = random_key(&mut rng);
                        let ends = k.code == KeyCode::Esc
                            || (k.code == KeyCode::Char('s')
                                && k.modifiers.contains(KeyModifiers::CONTROL));
                        if ends && rng.below(12) != 0 {
                            continue;
                        }
                        form.handle_key(k)
                    }
                };
                match event {
                    FormEvent::Pending => {}
                    FormEvent::Accepted => {
                        assert!(form.is_valid(), "accepted with errors: {:?}", form.errors());
                        accepted += 1;
                        form = kitchen_sink(keymap);
                    }
                    FormEvent::Cancelled => form = kitchen_sink(keymap),
                }
                form.take_yanked();
                if step % 7 == 0 {
                    form.fit(area);
                }
                check_invariants(&form, area);
                if step % 50 == 0 && area.width >= 1 && area.height >= 1 {
                    let (buf, plan) = draw_to(&form, area.width, area.height);
                    nothing_outside(&buf, plan.outer);
                    no_controls(&buf);
                }
            }
            let _ = accepted;
        }
    }
}

fn check_invariants(form: &Form, area: Rect) {
    assert!(match form.focus {
        Focus::Field(i) => i < form.fields.len(),
        _ => true,
    });
    for field in &form.fields {
        match &field.body {
            Body::Text { ed, multi, max, .. } => {
                if !*multi {
                    assert_eq!(ed.lines().len(), 1, "{}: {:?}", field.id, ed.lines());
                }
                assert!(
                    char_count(ed.lines()) <= *max,
                    "{} over its limit",
                    field.id
                );
                let text = ed.text();
                assert!(
                    !text.chars().any(|c| c.is_control() && c != '\n'),
                    "{}: {text:?}",
                    field.id
                );
            }
            Body::List {
                items, sel, edit, ..
            } => {
                assert!(*sel <= items.len());
                assert!(items.len() <= MAX_ITEMS);
                if let Some(e) = edit {
                    assert!(e.index < items.len(), "the edited entry has its slot");
                    assert_eq!(e.ed.lines().len(), 1);
                }
                for item in items {
                    assert!(!item.chars().any(char::is_control));
                }
            }
            Body::Choice { options, selected } => {
                assert!(selected.is_none_or(|s| s < options.len()));
            }
            Body::Check { .. } => {}
        }
        // The stored error is what the validators say now.
        let value = field.current();
        let again = field.checks.iter().find_map(|c| c(&value));
        assert_eq!(
            field.error.is_some(),
            again.is_some(),
            "{} has a stale error: {again:?}",
            field.id
        );
    }
    plan_is_sane(&form.plan(area), area);
}

#[test]
fn a_form_of_every_kind_can_be_filled_in_and_accepted_with_typed_values() {
    for keymap in [Keymap::Standard, Keymap::Vim] {
        let mut form = Form::new(
            "Agent settings",
            keymap,
            vec![
                Field::text("name", "Name").required(),
                Field::multiline("rules", "Instructions"),
                Field::choice("model", "Model", ["fast", "smart"]),
                Field::checkbox("web", "Web", false),
                Field::list("dirs", "Directories").required(),
            ],
        );
        let vim = keymap == Keymap::Vim;
        if vim {
            press(&mut form, KeyCode::Char('i'));
        }
        type_str(&mut form, "helper");
        press(&mut form, KeyCode::Tab);
        if vim {
            press(&mut form, KeyCode::Char('i'));
        }
        type_str(&mut form, "be brief");
        press(&mut form, KeyCode::Enter);
        type_str(&mut form, "be kind");
        press(&mut form, KeyCode::Tab);
        press(&mut form, KeyCode::Right);
        press(&mut form, KeyCode::Tab);
        press(&mut form, KeyCode::Char(' '));
        press(&mut form, KeyCode::Tab);
        assert_eq!(
            form.handle_key(ctrl('s')),
            FormEvent::Pending,
            "{keymap:?}: the list is required"
        );
        assert_eq!(form.focus, Focus::Field(4));
        press(
            &mut form,
            if vim {
                KeyCode::Char('a')
            } else {
                KeyCode::Enter
            },
        );
        type_str(&mut form, "/work");
        press(&mut form, KeyCode::Enter);
        tab_to(&mut form, 5);
        assert_eq!(
            press(&mut form, KeyCode::Enter),
            FormEvent::Accepted,
            "{keymap:?}"
        );
        assert_eq!(form.text("name").as_deref(), Some("helper"));
        assert_eq!(form.text("rules").as_deref(), Some("be brief\nbe kind"));
        assert_eq!(form.choice("model"), Some("smart"));
        assert_eq!(form.checked("web"), Some(true));
        assert_eq!(form.items("dirs"), Some(vec!["/work".to_string()]));
    }
}
