//! The dialog that gives a chat its assistant and edits it afterwards.

use super::*;
use crate::agent::Outbound;
use crate::chat_settings::ChatSettings;

/// An app with the scripted agent, the chats loaded and the first chat open; the standard keymap, so typing is typing.
fn app_in_a_chat() -> (App, Arc<std::sync::Mutex<Vec<Outbound>>>, String) {
    let (mut app, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |app| app.chats.loaded() && app.me.is_some());
    ready_agent(&mut app);
    // eady_agent leaves the unseen main session being prompted; a person starts with a message box.
    app.show_teams_tab();
    let chat = app.chats.items()[0].id.clone();
    app.select_chat(&chat);
    (app, outbound, chat)
}

fn new_sessions(outbound: &Arc<std::sync::Mutex<Vec<Outbound>>>) -> Vec<crate::agent::NewSession> {
    outbound
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| match request {
            Outbound::NewSession(session) => Some(session.clone()),
            _ => None,
        })
        .collect()
}

fn ctrl_s(app: &mut App) {
    press(app, KeyCode::Char('s'), KeyModifiers::CONTROL);
}

#[test]
fn the_first_ctrl_g_in_a_chat_asks_what_the_assistant_is_to_do_and_cancel_starts_nothing() {
    let (mut app, outbound, chat) = app_in_a_chat();
    let before = new_sessions(&outbound).len();
    press(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert_eq!(app.overlay, Overlay::AgentSettings);
    assert!(!app.assistant_tab_active(), "nothing started yet");
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(screen.contains("Assistant for"), "{screen}");
    for label in [
        "Folders",
        "Instructions",
        "Model",
        "Effort",
        "Permission mode",
    ] {
        assert!(screen.contains(label), "{label}: {screen}");
    }
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::None);
    assert!(!app.agent_on_here());
    assert_eq!(
        new_sessions(&outbound).len(),
        before,
        "no session was asked for"
    );
    assert!(app.pending_agent_settings.is_empty() && app.bound_session_of(&chat).is_none());
}

#[test]
fn starting_with_settings_gives_the_session_its_folders_and_model_and_tells_the_agent_the_instructions()
 {
    let (mut app, outbound, chat) = app_in_a_chat();
    press(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    // The folders list is first; Tab goes on to the instructions.
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    type_text(&mut app, "Answer in one line.");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    type_text(&mut app, "opus");
    ctrl_s(&mut app);
    assert_eq!(app.overlay, Overlay::None);
    assert!(
        app.agent_on_here() && app.assistant_tab_active(),
        "the box is a prompt for it"
    );

    let created = new_sessions(&outbound).pop().unwrap();
    assert_eq!(
        created.model.as_deref(),
        Some("opus"),
        "its own model, over the profile's"
    );
    pump(&mut app, |app| app.agent_ready());
    say(&mut app, "hello");
    let prompt = outbound
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|request| match request {
            Outbound::Prompt { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    assert!(prompt.contains("Answer in one line."), "{prompt}");
    assert!(prompt.ends_with("hello"), "{prompt}");
    // The person's own words do not show as part of the prompt.
    let rows = agent_rows(&app);
    assert_eq!(rows[0].1, "hello", "{rows:?}");
    let session = app.bound_session_of(&chat).unwrap();
    let settings = app.agent.as_ref().unwrap().additional_sessions[&session]
        .settings
        .clone();
    assert_eq!(settings.instructions, "Answer in one line.");
    assert_eq!(settings.model.as_deref(), Some("opus"));
}

#[test]
fn a_folder_that_is_not_absolute_stops_the_form_and_a_good_one_is_given_to_the_agent() {
    let (mut app, outbound, _) = app_in_a_chat();
    press(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    // Add an entry to the folders list (Insert), type a relative path and try to start.
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    type_text(&mut app, "relative/path");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    ctrl_s(&mut app);
    assert_eq!(
        app.overlay,
        Overlay::AgentSettings,
        "refused, and still open"
    );
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(screen.contains("not an absolute path"), "{screen}");
    assert!(
        new_sessions(&outbound)
            .iter()
            .all(|s| s.directories.is_empty())
    );
}

#[test]
fn a_folder_written_with_a_tilde_is_saved_and_given_to_the_agent_as_the_home_folder_path() {
    let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) else {
        return; // nowhere to expand to on this machine
    };
    let (mut app, outbound, chat) = app_in_a_chat();
    press(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    type_text(&mut app, "~/projects");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    ctrl_s(&mut app);
    assert_eq!(app.overlay, Overlay::None, "a ~ folder is accepted");
    let session = app.bound_session_of(&chat).unwrap();
    let saved = app.agent.as_ref().unwrap().additional_sessions[&session]
        .settings
        .directories
        .clone();
    assert_eq!(saved.len(), 1);
    assert!(
        !saved[0].starts_with('~'),
        "stored as a real path: {saved:?}"
    );
    assert_eq!(
        std::path::PathBuf::from(&saved[0]),
        std::path::PathBuf::from(home).join("projects")
    );
    assert_eq!(
        new_sessions(&outbound).pop().unwrap().directories,
        [std::path::PathBuf::from(&saved[0])]
    );
}

#[test]
fn settings_edited_later_take_effect_where_they_can_and_say_where_they_cannot() {
    let (mut app, outbound, chat) = app_in_a_chat();
    app.agent_on();
    pump(&mut app, |app| app.agent_ready());
    let session = app.bound_session_of(&chat).unwrap();
    say(&mut app, "zero");

    app.open_agent_settings();
    assert_eq!(app.overlay, Overlay::AgentSettings);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(screen.contains("Assistant settings"), "{screen}");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    type_text(&mut app, "Be terse.");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    type_text(&mut app, "sonnet");
    ctrl_s(&mut app);
    assert_eq!(app.overlay, Overlay::None);

    let configured = outbound
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| match request {
            Outbound::Configure {
                session: s, model, ..
            } if *s == session => model.clone(),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(configured, ["sonnet"], "the model is asked for at once");
    let status = app.status.as_ref().map_or("", |(text, ..)| text.as_str());
    assert!(status.contains("saved"), "{status}");

    // The instructions go with the next prompt: it is briefed again, and only that one.
    let prompts = || {
        outbound
            .lock()
            .unwrap()
            .iter()
            .filter_map(|request| match request {
                Outbound::Prompt { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(
        !prompts().concat().contains("Be terse."),
        "the prompt sent before the change did not have them"
    );
    say(&mut app, "first");
    assert!(
        prompts().pop().unwrap().contains("Be terse."),
        "{:?}",
        prompts()
    );
    say(&mut app, "second");
    assert_eq!(
        prompts().pop().unwrap(),
        "second",
        "only the first after a change is briefed"
    );
    // Unchanged is said as such, and nothing is asked of the agent.
    let asked = outbound.lock().unwrap().len();
    app.open_agent_settings();
    ctrl_s(&mut app);
    assert_eq!(outbound.lock().unwrap().len(), asked);
    let status = app.status.as_ref().map_or("", |(text, ..)| text.as_str());
    assert!(status.contains("unchanged"), "{status}");
}

#[test]
fn a_chats_settings_are_saved_with_its_session_and_come_back_next_run() {
    let store = Arc::new(teams_client::MemoryStore::new());
    let (mut first, _, chat) = app_in_a_chat();
    first.set_assistant_state(store.clone(), "claude".into());
    first.pending_agent_settings.insert(
        chat.clone(),
        ChatSettings {
            instructions: "Use the formal register.".into(),
            effort: Some("high".into()),
            ..ChatSettings::default()
        },
    );
    first.agent_on();
    pump(&mut first, |app| app.agent_ready());
    say(&mut first, "hello");
    let saved = String::from_utf8(
        teams_client::CredentialStore::load(store.as_ref())
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(saved.contains("formal register"), "{saved}");

    let (mut next, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    next.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut next);
    next.start();
    pump(&mut next, |app| app.chats.loaded() && app.me.is_some());
    next.select_chat(&chat);
    pump(&mut next, |app| app.agent_on_here());
    let session = next.bound_session_of(&chat).unwrap();
    let settings = next.agent.as_ref().unwrap().additional_sessions[&session]
        .settings
        .clone();
    assert_eq!(settings.instructions, "Use the formal register.");
    assert_eq!(settings.effort.as_deref(), Some("high"));
    let loaded = new_sessions(&outbound);
    assert!(
        loaded.iter().any(|s| s.effort.as_deref() == Some("high")),
        "the chat's own effort is asked for when its session loads: {loaded:?}"
    );
}

#[test]
fn an_empty_model_effort_and_mode_show_what_the_profile_gives_them_until_something_is_typed() {
    let (mut app, _, _) = app_in_a_chat();
    app.set_assistant_session_options(
        Some("opus".into()),
        Some("high".into()),
        Some("default".into()),
    );
    app.open_agent_settings();
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    for default in ["opus", "high", "default"] {
        assert!(screen.contains(default), "{default}: {screen}");
    }
    // Typing in Model replaces what it showed; the others still show theirs.
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    type_text(&mut app, "sonnet");
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    let model_row = screen
        .lines()
        .find(|line| line.contains("sonnet"))
        .unwrap_or_default();
    assert!(!model_row.contains("opus"), "{model_row}");
    assert!(screen.contains("high"), "{screen}");
    // With no profile value it says the agent chooses.
    let (mut bare, _, _) = app_in_a_chat();
    bare.open_agent_settings();
    let screen = crate::ui::render_to_string(&mut bare, 120, 40);
    assert!(screen.contains("the agent's own default"), "{screen}");
}

#[test]
fn what_the_agent_reports_as_its_own_default_is_shown_and_its_choices_are_listed() {
    use crate::agent::{ConfigChoice, Inbound};
    let (mut app, _, _) = app_in_a_chat();
    let session = app.agent.as_ref().expect("an agent").session;
    app.on_agent_event(Inbound::SessionConfig {
        session,
        model: ConfigChoice {
            current: Some("default · Default (recommended)".into()),
            values: vec!["default".into(), "sonnet".into()],
        },
        effort: ConfigChoice {
            current: Some("medium".into()),
            values: vec!["low".into(), "medium".into(), "high".into()],
        },
        mode: ConfigChoice::default(),
    });
    app.open_agent_settings();
    let screen = crate::ui::render_to_string(&mut app, 120, 90);
    assert!(
        screen.contains("default · Default (recommended)"),
        "{screen}"
    );
    assert!(screen.contains("medium"), "{screen}");
    // The help wraps, so it is read in pieces.
    assert!(screen.contains("Offered: low,"), "{screen}");
    assert!(screen.contains("medium, high."), "{screen}");
    // A setting the agent says nothing about still says that it chooses.
    assert!(screen.contains("the agent's own default"), "{screen}");
}
