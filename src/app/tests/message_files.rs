//! Files attached to a message: how they come in (`:attach` with Tab, a pasted path, copied files), how they go with
//! the message, and what happens when they cannot.

use super::*;
use crate::clipboard::Attachable;

/// The standard keymap on a 1:1 chat, the box focused, with `files` (name, contents) in the test's home folder.
fn writing(backend: Arc<DemoBackend>, files: &[(&str, &[u8])]) -> (App, Fakes, PathBuf) {
    let (mut app, fakes) = App::for_test(backend);
    let home = app.home_dir.clone().expect("a scratch home");
    std::fs::create_dir_all(home.join("Documents")).unwrap();
    for (name, bytes) in files {
        std::fs::write(home.join(name), bytes).unwrap();
    }
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Editor;
    (app, fakes, home)
}

fn status(app: &App) -> String {
    app.status.clone().map(|s| s.0).unwrap_or_default()
}

#[test]
fn attach_takes_a_name_from_the_home_folder_and_the_file_goes_with_the_message() {
    let demo = Arc::new(DemoBackend::instant());
    let (mut app, _fakes, home) = writing(demo.clone(), &[("notes.txt", b"twelve bytes")]);
    app.run_command("attach notes.txt");
    assert_eq!(app.message_attachments().len(), 1, "{}", status(&app));
    assert_eq!(
        app.message_attachments()[0].path.as_deref(),
        Some(home.join("notes.txt").as_path())
    );
    assert!(
        status(&app).contains("shared with the people in this chat"),
        "{}",
        status(&app)
    );
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(screen.contains("notes.txt 12 B"), "{screen}");

    type_text(&mut app, "the notes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    assert_eq!(demo.uploaded(), [("notes.txt".to_string(), 12)]);
    assert!(app.message_attachments().is_empty());
    let last = app.state().unwrap().messages().last().unwrap().clone();
    assert_eq!(last.delivery, Delivery::Sent);
    assert_eq!(last.attachments.len(), 1);
    assert_eq!(last.attachments[0].name, "notes.txt");
}

#[test]
fn tab_completes_the_name_in_either_command_line() {
    let (mut app, _fakes, _home) =
        writing(Arc::new(DemoBackend::instant()), &[("notes.txt", b"x")]);
    app.cmdline = Some("attach no".into());
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.cmdline.as_deref(), Some("attach notes.txt"));
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.message_attachments().len(), 1, "{}", status(&app));

    app.cmdline = Some("attach Doc".into());
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(
        app.cmdline.as_deref(),
        Some(format!("attach Documents{}", std::path::MAIN_SEPARATOR).as_str())
    );
    app.cmdline = None;

    // Vim's own command line in the box.
    app.set_keymap(Keymap::Vim);
    app.focus = Focus::Editor;
    type_text(&mut app, ":attach no");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.editor.command_line(), Some("attach notes.txt"));
}

#[test]
fn a_pasted_path_or_copied_files_attach_and_a_picture_file_is_a_file() {
    let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
    let demo = Arc::new(DemoBackend::instant());
    let (mut app, fakes, home) = writing(demo.clone(), &[("a.txt", b"a"), ("shot.png", png)]);
    let a = home.join("a.txt");
    app.on_paste(&format!("\"{}\"", a.display()));
    assert!(app.editor.is_empty(), "the path is not typed");
    assert_eq!(app.message_attachments().len(), 1);

    fakes
        .clipboard
        .put_attachable(Attachable::Files(vec![home.join("shot.png")]));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    assert_eq!(app.message_attachments().len(), 2, "{}", status(&app));
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    let last = app.state().unwrap().messages().last().unwrap().clone();
    assert_eq!(last.attachments.len(), 2, "both went as files");
    assert!(
        !last.body.contains("<img"),
        "a picture file is not shown as a picture: {}",
        last.body
    );

    // Text that is not a path is typed as it is.
    app.on_paste("see C:\\nowhere\\x.txt");
    assert_eq!(app.editor.text(), "see C:\\nowhere\\x.txt");
}

#[test]
fn a_file_gone_before_the_send_gives_back_the_text_and_the_file() {
    let demo = Arc::new(DemoBackend::instant());
    let (mut app, _fakes, home) = writing(demo.clone(), &[("gone.txt", b"soon gone")]);
    app.run_command("attach gone.txt");
    std::fs::remove_file(home.join("gone.txt")).unwrap();
    type_text(&mut app, "here it is");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    assert!(status(&app).starts_with("send failed"), "{}", status(&app));
    assert!(status(&app).contains("gone.txt"), "{}", status(&app));
    assert_eq!(app.editor.text(), "here it is");
    assert_eq!(
        app.message_attachments().len(),
        1,
        "the file is back on the box"
    );
    assert!(demo.uploaded().is_empty(), "nothing went up");
}

#[test]
fn what_went_up_for_a_send_that_was_refused_is_taken_back_and_after_an_unknown_outcome_it_is_not() {
    // The service refused the message: nothing was delivered, so the files are of no use and are removed.
    let demo = Arc::new(DemoBackend::refusing_sends(403));
    let (mut app, _fakes, _home) = writing(demo.clone(), &[("a.txt", b"one"), ("b.txt", b"two")]);
    app.run_command("attach a.txt");
    app.run_command("attach b.txt");
    type_text(&mut app, "two files");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    assert!(status(&app).starts_with("send failed"), "{}", status(&app));
    assert_eq!(demo.uploaded().len(), 2);
    assert_eq!(
        demo.discarded(),
        ["uploaded-1", "uploaded-2"],
        "both, and nothing else"
    );
    assert_eq!(app.message_attachments().len(), 2, "back on the box");

    // A server error may have delivered the message, which then names the files: they stay.
    let demo = Arc::new(DemoBackend::refusing_sends(500));
    let (mut app, _fakes, _home) = writing(demo.clone(), &[("a.txt", b"one")]);
    app.run_command("attach a.txt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    assert_eq!(demo.uploaded().len(), 1);
    assert!(demo.discarded().is_empty(), "{:?}", demo.discarded());

    // A message that went is never followed by a removal.
    let demo = Arc::new(DemoBackend::instant());
    let (mut app, _fakes, _home) = writing(demo.clone(), &[("a.txt", b"one")]);
    app.run_command("attach a.txt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    assert!(demo.discarded().is_empty());
}

#[test]
fn what_cannot_be_attached_says_why_and_attaches_nothing() {
    let (mut app, _fakes, home) = writing(Arc::new(DemoBackend::instant()), &[("ok.txt", b"ok")]);
    let big = std::fs::File::create(home.join("big.bin")).unwrap();
    big.set_len(5_000_001).unwrap();
    drop(big);
    app.run_command("attach big.bin");
    assert!(
        status(&app).contains("more than the 5.0 MB"),
        "{}",
        status(&app)
    );
    app.run_command("attach missing.txt");
    assert!(status(&app).contains("no such file"), "{}", status(&app));
    app.run_command("attach Documents");
    assert!(
        status(&app).contains("no such file"),
        "a folder: {}",
        status(&app)
    );
    app.run_command("attach");
    assert!(status(&app).contains("say which file"), "{}", status(&app));
    assert!(app.message_attachments().is_empty());

    // Each chat has its own; a message being edited takes none.
    app.run_command("attach ok.txt");
    app.select_chat("demo-grace");
    assert!(app.message_attachments().is_empty());
    app.select_chat("demo-ada");
    assert_eq!(app.message_attachments().len(), 1);
}
