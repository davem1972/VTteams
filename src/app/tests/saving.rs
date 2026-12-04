//! Saving the pictures and files of a message: the popup, saving to Downloads under a name that takes nothing over,
//! copying a picture, and saying so when there is nothing to save.

use super::*;
use crate::app::saving::FilesView;

/// The demo, except that a download is "from outside your organisation" unless the person said to fetch it anyway.
struct Unverified(DemoBackend);

impl Backend for Unverified {
    fn label(&self) -> String {
        self.0.label()
    }
    fn me(&self) -> Result<Me, Error> {
        self.0.me()
    }
    fn chats(&self) -> Result<Vec<Chat>, Error> {
        self.0.chats()
    }
    fn find_people(&self, q: &str) -> Result<Vec<Contact>, Error> {
        self.0.find_people(q)
    }
    fn open_chat(&self, who: &Contact) -> Result<Chat, Error> {
        self.0.open_chat(who)
    }
    fn messages(&self, id: &str, older: Option<&str>) -> Result<Page, Error> {
        self.0.messages(id, older)
    }
    fn send(
        &self,
        id: &str,
        html: &str,
        m: &[teams_client::OutMention],
        reply_to: Option<&teams_client::ReplyTarget>,
    ) -> Result<Msg, Error> {
        self.0.send(id, html, m, reply_to)
    }
    fn serves_image(&self, url: &str) -> bool {
        self.0.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        self.0.image(url)
    }
    fn can_download(&self) -> bool {
        true
    }
    fn download(&self, url: &str, outside: bool) -> Result<teams_client::Download, Error> {
        if !outside {
            return Err(Error::UnverifiedContent {
                operation: "download",
                url: url.to_string(),
            });
        }
        self.0.download(url, true)
    }
}

/// The demo's chat with Ada, opened and drawn until its picture has arrived, with the message holding it selected.
fn ada_with_her_picture() -> (App, Fakes) {
    ada_on(Arc::new(DemoBackend::instant()))
}

fn ada_on(backend: Arc<dyn Backend>) -> (App, Fakes) {
    let (mut app, fakes) = App::for_test(backend);
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |a| a.chats.loaded());
    app.select_chat("demo-ada");
    for _ in 0..50 {
        crate::ui::render_to_string(&mut app, 120, 40);
        app.on_tick();
        if app
            .state()
            .is_some_and(|s| !s.transcript.image_rows.is_empty())
        {
            break;
        }
    }
    let st = app.state_mut().unwrap();
    let line = st.transcript.image_rows[0].0.start;
    let holder = st
        .transcript
        .starts
        .iter()
        .rposition(|&s| s <= line)
        .unwrap();
    st.sel = holder;
    app.focus = Focus::Messages;
    (app, fakes)
}

fn downloads(app: &App) -> std::path::PathBuf {
    app.downloads_dir.clone().unwrap()
}

#[test]
fn ctrl_s_on_a_message_with_a_picture_lists_it_and_enter_saves_it_to_downloads_without_writing_over()
 {
    let (mut app, _) = ada_with_her_picture();
    press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let Overlay::Files(FilesView {
        rows,
        sel: 0,
        confirm: None,
    }) = app.overlay.clone()
    else {
        panic!("the popup is open: {:?}", app.overlay);
    };
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].picture && rows[0].url == "https://demo.invalid/plasma/1");
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains("Pictures and files") && screen.contains("picture 1"),
        "{screen}"
    );

    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::None);
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(s, _, _)| s.starts_with("saved"))
    });
    let saved = downloads(&app).join("picture 1.png");
    let bytes = std::fs::read(&saved).expect("saved with the extension its bytes call for");
    assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']));

    // Again: a second file, numbered; the first is untouched.
    press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| {
        downloads(a).join("picture 1 (1).png").exists()
    });
    assert_eq!(std::fs::read(&saved).unwrap(), bytes);
}

#[test]
fn c_copies_the_picture_to_the_clipboard_and_o_opens_it() {
    let (mut app, fakes) = ada_with_her_picture();
    app.open_files();
    press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(s, _, _)| s.starts_with("copied"))
    });
    let copied = fakes
        .clipboard
        .picture()
        .expect("a picture on the clipboard");
    assert!(copied.starts_with(&[0x89, b'P', b'N', b'G']));
    // `o` opens a loaded picture in the browser, as `o` on the message does.
    pump(&mut app, |a| {
        a.images
            .store()
            .map
            .values()
            .any(|s| matches!(s, ImgState::Ready(_)))
    });
    app.open_files();
    press(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(s, _, _)| s.contains("browser"))
    });
}

#[test]
fn a_message_with_nothing_to_save_says_so_and_esc_closes_the_popup() {
    let (mut app, _) = ada_with_her_picture();
    // A message of Ada's with no picture in it and no file.
    let count = app.state().unwrap().messages().len();
    let plain = (0..count)
        .find(|&i| {
            app.state_mut().unwrap().sel = i;
            app.files_of_selected_for_test().is_empty()
        })
        .expect("the demo chat has a message with nothing to save");
    app.state_mut().unwrap().sel = plain;
    app.open_files();
    assert_eq!(app.overlay, Overlay::None);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(s, _, err)| *err && s.contains("no pictures or files")),
        "{:?}",
        app.status
    );
    let (mut app, _) = ada_with_her_picture();
    app.open_files();
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::None);
    assert!(
        std::fs::read_dir(downloads(&app)).is_err(),
        "nothing was saved"
    );
}

#[test]
fn saving_over_ssh_says_where_the_file_went() {
    let (mut app, _) = ada_with_her_picture();
    app.set_remote(true);
    app.open_files();
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(s, _, _)| s.starts_with("saved"))
    });
    let said = app.status.clone().unwrap().0;
    assert!(said.ends_with("on the machine vtteams runs on"), "{said}");
}

#[test]
fn a_file_that_cannot_be_verified_is_shown_again_and_saved_only_on_a_second_enter() {
    let (mut app, _) = ada_on(Arc::new(Unverified(DemoBackend::instant())));
    app.open_files();
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| {
        matches!(
            a.overlay,
            Overlay::Files(FilesView {
                confirm: Some(_),
                ..
            })
        )
    });
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains("From outside your organisation"),
        "{screen}"
    );
    assert!(
        std::fs::read_dir(downloads(&app)).is_err(),
        "nothing saved yet"
    );

    // Esc grants nothing: the next attempt asks again.
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    app.open_files();
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| {
        matches!(
            a.overlay,
            Overlay::Files(FilesView {
                confirm: Some(_),
                ..
            })
        )
    });

    // The second Enter, in the popup that asked, fetches it anyway.
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| downloads(a).join("picture 1.png").exists());
}
