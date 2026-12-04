//! Files and pictures attached to a prompt: how they come in (a pasted path, Ctrl-V, Alt-V), how they show, how they
//! go with the prompt, and when they are not taken.

use super::*;
use crate::agent::{Outbound, PromptAttachment};
use crate::clipboard::{Attachable, Memory};

const PNG_BYTES: [u8; 12] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];

/// A ready assistant bound to the first chat, the box a prompt, with a clipboard the test controls.
fn prompting(
    link: crate::agent::scripted::ScriptedLink,
) -> (App, Arc<Mutex<Vec<Outbound>>>, Arc<Memory>) {
    let (mut app, outbound) = app_with_agent(link, false);
    app.set_keymap(Keymap::Standard);
    let clipboard = Arc::new(Memory::default());
    app.set_clipboard(clipboard.clone());
    ready_agent(&mut app);
    bind_a_chat(&mut app);
    assert!(app.assistant_tab_active(), "the box is a prompt");
    (app, outbound, clipboard)
}

fn last_prompt(outbound: &Mutex<Vec<Outbound>>) -> (String, Vec<PromptAttachment>) {
    outbound
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|request| match request {
            Outbound::Prompt {
                text, attachments, ..
            } => Some((text.clone(), attachments.clone())),
            _ => None,
        })
        .expect("a prompt was sent")
}

struct Files {
    dir: crate::testdir::TestDir,
}

impl Files {
    fn new() -> Self {
        Self {
            dir: crate::testdir::TestDir::new("attachments"),
        }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> String {
        let path = self.dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }
}

#[test]
fn a_pasted_path_to_a_picture_becomes_a_chip_and_goes_with_the_prompt_as_a_picture() {
    let (mut app, outbound, _) = prompting(crate::agent::scripted::ScriptedLink::new());
    let files = Files::new();
    let shot = files.write("Screenshot 1.png", &PNG_BYTES);
    // Explorer's "Copy as path": quoted, and a line break after it.
    app.on_paste(&format!("\"{shot}\"\r\n"));
    assert!(app.editor.is_empty(), "the path is not typed");
    assert_eq!(app.prompt_attachments().len(), 1);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains('📎') && screen.contains("Screenshot 1.png 12 B"),
        "{screen}"
    );

    type_text(&mut app, "what is in this?");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let (text, attachments) = last_prompt(&outbound);
    assert!(text.ends_with("what is in this?"), "{text}");
    assert!(
        matches!(attachments.as_slice(), [PromptAttachment::Image { mime: "image/png", data }] if data.len() == 12),
        "{attachments:?}"
    );
    assert!(
        app.prompt_attachments().is_empty(),
        "sent with it, gone from the box"
    );
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains("Screenshot 1.png") && !screen.contains("12 B"),
        "the prompt in the chat says what went with it: {screen}"
    );
}

#[test]
fn a_pasted_path_is_text_when_the_file_is_not_there_and_goes_to_the_message_out_of_the_assistant() {
    let (mut app, _, _) = prompting(crate::agent::scripted::ScriptedLink::new());
    let files = Files::new();
    let notes = files.write("notes.txt", b"hello");
    // Not there (a path from another machine, over SSH): typed as it is.
    app.on_paste("\"C:\\no\\such\\file.png\"");
    assert_eq!(app.editor.text(), "\"C:\\no\\such\\file.png\"");
    assert!(app.prompt_attachments().is_empty());
    app.editor.clear();
    // A message to the chat: the file is the message's, not the prompt's.
    app.toggle_prompt_mode();
    assert!(!app.assistant_tab_active());
    app.on_paste(&notes);
    assert!(app.editor.is_empty());
    assert!(app.prompt_attachments().is_empty());
    assert_eq!(app.message_attachments().len(), 1);
}

#[test]
fn ctrl_v_with_a_picture_on_the_clipboard_attaches_it_and_alt_v_attaches_copied_files_as_links() {
    let (mut app, outbound, clipboard) = prompting(crate::agent::scripted::ScriptedLink::new());
    clipboard.put_attachable(Attachable::Png(PNG_BYTES.to_vec()));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert!(app.editor.is_empty());
    assert_eq!(app.prompt_attachments()[0].name, "pasted picture 1.png");

    let files = Files::new();
    let notes = files.write("notes.txt", b"hello");
    clipboard.put_attachable(Attachable::Files(vec![notes.into()]));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    assert_eq!(app.prompt_attachments().len(), 2);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains("pasted picture 1.png") && screen.contains("notes.txt 5 B"),
        "{screen}"
    );

    // Pictures and links go in the order they were attached, even with nothing typed.
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let (_, attachments) = last_prompt(&outbound);
    assert!(
        matches!(
            attachments.as_slice(),
            [
                PromptAttachment::Image { .. },
                PromptAttachment::Link { uri, name, size: Some(5) }
            ] if uri.starts_with("file://") && uri.ends_with("notes.txt") && name == "notes.txt"
        ),
        "{attachments:?}"
    );
}

#[test]
fn text_on_the_clipboard_is_still_pasted_and_alt_v_says_when_there_is_nothing_to_attach() {
    let (mut app, _, clipboard) = prompting(crate::agent::scripted::ScriptedLink::new());
    clipboard.put("just words");
    press(&mut app, KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert_eq!(app.editor.text(), "just words");
    assert!(app.prompt_attachments().is_empty());
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    assert!(app.prompt_attachments().is_empty());
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(said, _, err)| *err && said.contains("no files or picture")),
        "{:?}",
        app.status
    );
}

#[test]
fn backspace_in_an_empty_prompt_takes_the_last_attachment_off_and_detach_takes_them_all() {
    let (mut app, _, clipboard) = prompting(crate::agent::scripted::ScriptedLink::new());
    for _ in 0..3 {
        clipboard.put_attachable(Attachable::Png(PNG_BYTES.to_vec()));
        press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    }
    assert_eq!(app.prompt_attachments().len(), 3);
    press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(app.prompt_attachments().len(), 2);
    // With text in the box Backspace is Backspace.
    type_text(&mut app, "ab");
    press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "a");
    assert_eq!(app.prompt_attachments().len(), 2);
    app.run_command("detach");
    assert!(app.prompt_attachments().is_empty());
}

#[test]
fn an_agent_that_takes_no_pictures_gets_a_link_to_a_picture_file_and_no_screenshot_at_all() {
    let (mut app, outbound, clipboard) =
        prompting(crate::agent::scripted::ScriptedLink::new().without_pictures());
    clipboard.put_attachable(Attachable::Png(PNG_BYTES.to_vec()));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    assert!(app.prompt_attachments().is_empty(), "nothing to link to");
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(said, _, _)| said.contains("takes no pictures")),
        "{:?}",
        app.status
    );
    let files = Files::new();
    let shot = files.write("shot.png", &PNG_BYTES);
    app.on_paste(&shot);
    type_text(&mut app, "look");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let (_, attachments) = last_prompt(&outbound);
    assert!(
        matches!(attachments.as_slice(), [PromptAttachment::Link { name, .. }] if name == "shot.png"),
        "{attachments:?}"
    );
}

#[test]
fn a_picture_too_big_for_a_prompt_and_too_many_attachments_are_refused_and_said() {
    let (mut app, _, clipboard) = prompting(crate::agent::scripted::ScriptedLink::new());
    let mut huge = PNG_BYTES.to_vec();
    huge.resize(crate::app::attachments::MAX_PICTURE_BYTES + 1, 0);
    clipboard.put_attachable(Attachable::Png(huge));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    assert!(app.prompt_attachments().is_empty());
    let files = Files::new();
    let many: Vec<std::path::PathBuf> = (0..=crate::app::attachments::MAX_ATTACHMENTS)
        .map(|i| files.write(&format!("f{i}.txt"), b"x").into())
        .collect();
    clipboard.put_attachable(Attachable::Files(many));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::ALT);
    assert!(app.prompt_attachments().is_empty(), "all or none");
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(said, _, err)| *err && said.contains("at most")),
        "{:?}",
        app.status
    );
}
