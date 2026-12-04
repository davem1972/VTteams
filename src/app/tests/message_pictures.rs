//! Pictures pasted into a message: how they come in (Ctrl-V, Alt-V), how they show, how they go with the message, and
//! what happens when they cannot. Files are in `message_files.rs`.

use super::*;
use crate::clipboard::Attachable;

const PNG_BYTES: [u8; 12] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];

/// The standard keymap on a 1:1 chat, the box focused, on `backend`.
fn writing(backend: Arc<DemoBackend>) -> (App, Fakes) {
    let (mut app, fakes) = App::for_test(backend);
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Editor;
    (app, fakes)
}

fn status(app: &App) -> String {
    app.status.clone().map(|s| s.0).unwrap_or_default()
}

#[test]
fn a_pasted_picture_becomes_a_chip_and_goes_with_the_message_even_with_no_text() {
    let demo = Arc::new(DemoBackend::instant());
    let (mut app, fakes) = writing(demo.clone());
    fakes
        .clipboard
        .put_attachable(Attachable::Png(PNG_BYTES.to_vec()));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert!(app.editor.is_empty(), "nothing is typed");
    assert_eq!(app.message_attachments().len(), 1);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(screen.contains("pasted picture 1.png 12 B"), "{screen}");

    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    assert_eq!(demo.uploaded(), [("pasted picture 1.png".to_string(), 12)]);
    assert!(
        app.message_attachments().is_empty(),
        "sent with it, gone from the box"
    );
    let last = app.state().unwrap().messages().last().unwrap().clone();
    assert!(
        last.body
            .contains(r#"<img src="https://demo.invalid/uploaded-1""#),
        "{}",
        last.body
    );
    assert_eq!(last.delivery, Delivery::Sent);
}

#[test]
fn vim_p_attaches_a_copied_picture_instead_of_putting_old_text() {
    let (mut app, fakes) = writing(Arc::new(DemoBackend::instant()));
    app.set_keymap(Keymap::Vim);
    app.focus = Focus::Editor;
    fakes.clipboard.put("copied long ago");
    app.sync_register_from_clipboard();
    assert_eq!(app.editor.mode(), Mode::Normal);
    fakes
        .clipboard
        .put_attachable(Attachable::Png(PNG_BYTES.to_vec()));
    press(&mut app, KeyCode::Char('p'), KeyModifiers::NONE);
    assert!(app.editor.is_empty(), "{:?}", app.editor.text());
    assert_eq!(app.message_attachments().len(), 1);

    // Text on the clipboard is put as before.
    fakes.clipboard.put("new text");
    app.sync_register_from_clipboard();
    press(&mut app, KeyCode::Char('p'), KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "new text");
    assert_eq!(app.message_attachments().len(), 1);
}

#[test]
fn a_refused_upload_gives_back_the_text_and_the_picture() {
    let (mut app, fakes) = writing(Arc::new(DemoBackend::refusing_uploads()));
    fakes
        .clipboard
        .put_attachable(Attachable::Png(PNG_BYTES.to_vec()));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    type_text(&mut app, "look at this");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    assert!(status(&app).starts_with("send failed"), "{}", status(&app));
    assert_eq!(app.editor.text(), "look at this");
    assert_eq!(
        app.message_attachments().len(),
        1,
        "the picture is back on the box"
    );
}

#[test]
fn copied_files_that_cannot_be_read_attach_nothing_and_backspace_takes_a_picture_off() {
    let (mut app, fakes) = writing(Arc::new(DemoBackend::instant()));
    fakes
        .clipboard
        .put_attachable(Attachable::Files(vec!["C:\\no\\such\\notes.txt".into()]));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    assert!(app.message_attachments().is_empty());
    assert!(
        status(&app).contains("notes.txt: cannot be read"),
        "{}",
        status(&app)
    );

    fakes
        .clipboard
        .put_attachable(Attachable::Png(PNG_BYTES.to_vec()));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    assert_eq!(app.message_attachments().len(), 2);
    assert_eq!(app.message_attachments()[1].name, "pasted picture 2.png");
    press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(app.message_attachments().len(), 1);
    // Each chat has its own: another chat's box has none, and coming back finds the picture still there.
    app.select_chat("demo-grace");
    assert!(app.message_attachments().is_empty());
    app.select_chat("demo-ada");
    assert_eq!(app.message_attachments().len(), 1);
}
