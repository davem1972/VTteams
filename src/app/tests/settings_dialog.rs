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
fn the_title_says_the_mode_the_assistant_is_in_and_marks_one_that_lets_its_tools_act_unasked() {
    use crate::agent::{ConfigChoice, Inbound};
    let (mut app, _, chat) = app_in_a_chat();
    app.agent_on();
    pump(&mut app, |app| app.agent_ready());
    let session = app.bound_session_of(&chat).expect("the chat's own session");
    let in_mode = |app: &mut App, mode: &str| {
        app.on_agent_event(Inbound::SessionConfig {
            session,
            model: ConfigChoice::default(),
            effort: ConfigChoice::default(),
            mode: ConfigChoice {
                current: Some(mode.into()),
                values: Vec::new(),
            },
        });
    };
    assert!(app.agent_mode_pill().is_none(), "nothing before it says");

    in_mode(&mut app, "default · Manual");
    assert_eq!(app.agent_mode_pill(), Some(("mode default".into(), false)));
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(screen.contains("mode default"), "{screen}");

    in_mode(&mut app, "auto · Auto");
    assert_eq!(
        app.agent_mode_pill(),
        Some(("mode auto · runs unasked".into(), true))
    );
    // A change the agent announces while it works is followed, whichever session it is told for.
    app.on_agent_event(Inbound::SessionMode {
        session,
        mode: "acceptEdits".into(),
    });
    assert_eq!(
        app.agent_mode_pill(),
        Some(("mode acceptEdits · edits unasked".into(), true))
    );
    app.on_agent_event(Inbound::SessionMode {
        session,
        mode: "something-new".into(),
    });
    let (words, unasked) = app.agent_mode_pill().unwrap();
    assert!(unasked && words.contains("unchecked"), "{words}");
    let screen = crate::ui::render_to_string(&mut app, 140, 40);
    assert!(
        screen.contains("mode something-new · unchecked"),
        "{screen}"
    );

    // The warning colour is for a mode that leaves something unasked, and only for it.
    let background_of = |app: &mut App, text: &str| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 40)).unwrap();
        let buffer = terminal
            .draw(|f| crate::ui::render(f, app))
            .unwrap()
            .buffer
            .clone();
        (0..buffer.area.height).find_map(|y| {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect();
            let at = row.find(text)?;
            let x = row[..at].chars().count() as u16;
            Some(buffer[(x, y)].bg)
        })
    };
    in_mode(&mut app, "default");
    let plain = background_of(&mut app, "mode default").expect("the pill is drawn");
    in_mode(&mut app, "auto");
    let warned = background_of(&mut app, "mode auto").expect("the pill is drawn");
    assert_eq!(warned, crate::theme::WARN);
    assert_ne!(plain, crate::theme::WARN);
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

/// The assistant of `session` calls one of the Teams tools; the answer, when there is one, arrives on the receiver.
fn call_tool(
    app: &mut App,
    session: crate::agent::SessionId,
    name: &str,
    arguments: serde_json::Value,
) -> std::sync::mpsc::Receiver<crate::agent::mcp::McpResponse> {
    let (response, received) = std::sync::mpsc::sync_channel(1);
    app.on_mcp_request(crate::agent::mcp::McpRequest {
        session,
        protocol_version: None,
        method: crate::agent::mcp::McpMethod::Call {
            name: name.into(),
            arguments,
        },
        response,
    });
    received
}

/// Whether the call was an error, and what it said, once the app has had the ticks it needs to answer.
fn answer_of(
    app: &mut App,
    received: &std::sync::mpsc::Receiver<crate::agent::mcp::McpResponse>,
) -> Option<(bool, String)> {
    for _ in 0..200 {
        app.on_tick();
        if let Ok(crate::agent::mcp::McpResponse::Result(value)) = received.try_recv() {
            return Some((
                value["isError"].as_bool().unwrap_or(false),
                value["content"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned(),
            ));
        }
    }
    None
}

/// Open the settings of the open chat's assistant, flip "Reach all chats" (the last field) and save.
fn toggle_reach_all_chats(app: &mut App) {
    app.open_agent_settings();
    for _ in 0..5 {
        press(app, KeyCode::Tab, KeyModifiers::NONE);
    }
    press(app, KeyCode::Char(' '), KeyModifiers::NONE);
    ctrl_s(app);
    assert_eq!(app.overlay, Overlay::None);
}

#[test]
fn a_chats_assistant_reaches_only_that_chat_until_the_person_allows_all_chats() {
    let (mut app, outbound, chat) = app_in_a_chat();
    let other = app.chats.items()[1].id.clone();
    app.agent_on();
    pump(&mut app, |app| app.agent_ready());
    let session = app.bound_session_of(&chat).unwrap();
    let prompt = |outbound: &Arc<std::sync::Mutex<Vec<Outbound>>>| {
        outbound
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|request| match request {
                Outbound::Prompt { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap()
    };

    say(&mut app, "what did Alex say?");
    assert!(
        prompt(&outbound).contains("You can reach only this chat."),
        "the agent is told so in its first prompt"
    );

    // Anything that names another conversation, or lists them, is refused at once and reads nothing.
    for (tool, arguments) in [
        (
            "teams_read_messages",
            serde_json::json!({ "conversation_id": other }),
        ),
        (
            "teams_search",
            serde_json::json!({ "conversation_id": other, "query": "x" }),
        ),
        (
            "teams_wait_for_messages",
            serde_json::json!({ "conversation_id": other }),
        ),
        ("teams_list_chats", serde_json::json!({})),
        ("teams_list_teams", serde_json::json!({})),
    ] {
        let received = call_tool(&mut app, session, tool, arguments);
        let (is_error, text) = answer_of(&mut app, &received).expect(tool);
        assert!(
            is_error && text.contains("bound to one conversation"),
            "{tool}: {text}"
        );
    }
    assert!(app.watches.is_empty(), "no watch was started");
    assert!(
        !app.states.contains_key(&other),
        "the other chat was not even opened for reading"
    );

    // Its own chat, and who the person is, are not in question.
    for (tool, arguments) in [
        (
            "teams_read_messages",
            serde_json::json!({ "conversation_id": chat }),
        ),
        ("teams_me", serde_json::json!({})),
    ] {
        let received = call_tool(&mut app, session, tool, arguments);
        let (is_error, text) = answer_of(&mut app, &received).expect(tool);
        assert!(
            !text.contains("bound to one conversation"),
            "{tool}: {text}"
        );
        assert!(!is_error, "{tool}: {text}");
    }

    // The person allows all chats: the same call now goes through, and the next prompt says so.
    toggle_reach_all_chats(&mut app);
    let received = call_tool(
        &mut app,
        session,
        "teams_read_messages",
        serde_json::json!({ "conversation_id": other }),
    );
    let (_, text) = answer_of(&mut app, &received).expect("answered");
    assert!(!text.contains("bound to one conversation"), "{text}");
    say(&mut app, "and in the other one?");
    let told = prompt(&outbound);
    assert!(
        told.contains("Go to other conversations only when asked")
            && !told.contains("can reach only"),
        "{told}"
    );

    // Taking it away again ends a watch it had allowed on another chat, and refuses the next call.
    let watch = call_tool(
        &mut app,
        session,
        "teams_wait_for_messages",
        serde_json::json!({ "conversation_id": other }),
    );
    app.on_tick();
    assert_eq!(app.watches.len(), 1);
    toggle_reach_all_chats(&mut app);
    assert!(app.watches.is_empty());
    let (is_error, text) = answer_of(&mut app, &watch).expect("the watch was ended");
    assert!(is_error && text.contains("no longer allows"), "{text}");
    let received = call_tool(
        &mut app,
        session,
        "teams_read_messages",
        serde_json::json!({ "conversation_id": other }),
    );
    let (is_error, _) = answer_of(&mut app, &received).unwrap();
    assert!(is_error);
}

#[test]
fn the_unbound_main_session_is_not_held_to_a_conversation() {
    let (mut app, _, chat) = app_in_a_chat();
    let main = app.main_agent_session_id().unwrap();
    let received = call_tool(&mut app, main, "teams_list_chats", serde_json::json!({}));
    let (is_error, text) = answer_of(&mut app, &received).expect("answered");
    assert!(!text.contains("bound to one conversation"), "{text}");
    assert!(!is_error, "{text}");
    let received = call_tool(
        &mut app,
        main,
        "teams_read_messages",
        serde_json::json!({ "conversation_id": chat }),
    );
    let (_, text) = answer_of(&mut app, &received).expect("answered");
    assert!(!text.contains("bound to one conversation"), "{text}");
}
