//! Every chat can have an assistant, but only so many run at once: one over that puts the one used longest ago to sleep,
//! and it wakes when it is next needed.

use super::*;
use crate::agent::scripted::ScriptedLink;
use crate::agent::{Outbound, SessionId};

type Observed = Arc<std::sync::Mutex<Vec<Outbound>>>;

/// An app with the chat list loaded, an assistant that has started, and room for `live` running assistants.
fn app_with_room_for(live: usize, link: ScriptedLink) -> (App, Observed) {
    let (mut app, outbound) = app_with_agent(link, false);
    app.set_assistant_live_sessions(live);
    app.start();
    pump(&mut app, |app| app.chats.loaded() && app.me.is_some());
    app.start_agent();
    app.on_tick();
    (app, outbound)
}

fn chat(app: &App, index: usize) -> String {
    app.chats.items()[index].id.clone()
}

/// Give chat number `index` an assistant and say something to it, so the agent keeps the session.
fn give_an_assistant(app: &mut App, index: usize) -> String {
    let id = chat(app, index);
    app.select_chat(&id);
    app.agent_on();
    app.on_tick();
    say(app, "what was the last build?");
    id
}

fn closed(outbound: &Observed) -> Vec<SessionId> {
    outbound
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| match request {
            Outbound::CloseSession { session } => Some(*session),
            _ => None,
        })
        .collect()
}

fn agent(app: &mut App) -> &mut AgentHost {
    app.agent.as_mut().unwrap()
}

fn session_of(app: &App, chat: &str) -> SessionId {
    app.bound_session_of(chat)
        .expect("the chat has an assistant")
}

#[test]
fn an_assistant_over_the_limit_puts_the_one_used_longest_ago_to_sleep() {
    let (mut app, outbound) = app_with_room_for(3, ScriptedLink::new());
    let first = give_an_assistant(&mut app, 0);
    let second = give_an_assistant(&mut app, 1);
    let third = give_an_assistant(&mut app, 2);
    assert!(closed(&outbound).is_empty(), "three fit");
    assert_eq!(app.live_agent_sessions().len(), 3);

    let fourth = give_an_assistant(&mut app, 3);

    assert_eq!(
        closed(&outbound),
        [session_of(&app, &first)],
        "the first chat's was used longest ago"
    );
    assert_eq!(app.live_agent_sessions().len(), 3);
    assert!(app.agent_session_asleep(session_of(&app, &first)));
    for awake in [&second, &third, &fourth] {
        assert!(!app.agent_session_asleep(session_of(&app, awake)));
    }
}

#[test]
fn using_an_assistant_again_makes_it_the_last_to_go_to_sleep() {
    let (mut app, outbound) = app_with_room_for(2, ScriptedLink::new());
    let first = give_an_assistant(&mut app, 0);
    let second = give_an_assistant(&mut app, 1);
    // The first chat is used again, so the second is the one used longest ago.
    app.select_chat(&first);
    app.agent_on();
    say(&mut app, "and the one before?");

    give_an_assistant(&mut app, 2);

    assert_eq!(closed(&outbound), [session_of(&app, &second)]);
}

#[test]
fn a_sleeping_assistant_wakes_when_its_chat_is_opened_and_another_goes_to_sleep() {
    use crate::agent::transcript::RowKind;
    let (mut app, outbound) =
        app_with_room_for(2, ScriptedLink::new().with_history(earlier_exchange()));
    let first = give_an_assistant(&mut app, 0);
    let second = give_an_assistant(&mut app, 1);
    let third = give_an_assistant(&mut app, 2);
    let (first_session, second_session) = (session_of(&app, &first), session_of(&app, &second));
    assert_eq!(closed(&outbound), [first_session]);
    assert!(app.agent_session_asleep(first_session));
    let first_remote = app.agent.as_ref().unwrap().additional_sessions[&first_session]
        .remote_id
        .clone()
        .unwrap();

    app.select_chat(&first);
    // Waking is asked for as soon as the chat is open (the dwell is zero in a test), and it loads what was said.
    pump(&mut app, |app| !app.agent_session_asleep(first_session));
    pump(&mut app, |app| app.agent_session_ready(first_session));

    assert_eq!(
        closed(&outbound),
        [first_session, second_session],
        "the second chat's had been used longest ago"
    );
    let loads: Vec<_> = session_requests(&outbound).into_iter().flatten().collect();
    assert_eq!(loads, [first_remote], "its own session, loaded by its id");
    app.agent_on();
    let rows: Vec<_> = app
        .agent_transcript()
        .unwrap()
        .rows()
        .iter()
        .map(|row| row.kind)
        .collect();
    assert_eq!(
        rows,
        [RowKind::User, RowKind::Tool, RowKind::Assistant],
        "the history replaced what was there, and was not added to it"
    );
    assert!(app.agent_session_asleep(second_session));
    assert!(!app.agent_session_asleep(session_of(&app, &third)));
}

#[test]
fn a_sleeping_chat_still_shows_its_turns_and_says_it_is_asleep() {
    let (mut app, _) = app_with_room_for(1, ScriptedLink::new());
    let first = give_an_assistant(&mut app, 0);
    let before = app.overlay_for_chat(&first, 100, 0);
    assert!(!before.0.is_empty());
    give_an_assistant(&mut app, 1);
    // Nothing wakes the first until it is opened again; hold that off to look at it asleep.
    app.agent_wake_dwell = Duration::from_secs(3600);
    app.select_chat(&first);

    assert!(app.agent_asleep_here());
    assert_eq!(app.agent_chat_status().as_deref(), Some("agent asleep"));
    let (blocks, key) = app.overlay_for_chat(&first, 100, 0);
    assert_eq!(blocks.len(), before.0.len(), "the same turns are there");
    assert_ne!(key, before.1, "drawn again, greyed");
    assert!(
        blocks
            .iter()
            .flat_map(|block| &block.lines)
            .flat_map(|line| &line.spans)
            .all(|span| span.style.fg == Some(crate::theme::DIM)),
        "all of it in the quiet colour"
    );
    let screen = crate::ui::render_to_string(&mut app, 140, 40);
    assert!(screen.contains("agent asleep"), "{screen}");
    assert!(screen.contains("scripted response"), "{screen}");
}

#[test]
fn passing_a_sleeping_chat_does_not_wake_it_at_the_cost_of_another() {
    let (mut app, outbound) = app_with_room_for(1, ScriptedLink::new());
    let first = give_an_assistant(&mut app, 0);
    let second = give_an_assistant(&mut app, 1);
    let closed_so_far = closed(&outbound);
    assert_eq!(closed_so_far, [session_of(&app, &first)]);

    app.agent_wake_dwell = Duration::from_secs(3600);
    app.select_chat(&first);
    assert_eq!(
        app.agent_wake.as_deref(),
        Some(first.as_str()),
        "waiting for the chat to stay open"
    );
    app.on_tick();
    app.select_chat(&chat(&app, 4));
    assert_eq!(app.agent_wake, None, "the chat was left");
    app.on_tick();

    assert_eq!(
        closed(&outbound),
        closed_so_far,
        "nothing more was put to sleep"
    );
    assert!(!app.agent_session_asleep(session_of(&app, &second)));
}

#[test]
fn an_assistant_that_is_busy_is_not_put_to_sleep_and_the_person_is_told_what_holds_the_place() {
    let permission = permission_with_three_options();
    let (mut app, outbound) = app_with_room_for(1, ScriptedLink::new().with_permission(permission));
    let first = chat(&app, 0);
    app.select_chat(&first);
    app.agent_on();
    app.on_tick();
    app.editor.set_text("run it");
    app.submit_agent_prompt();
    app.on_tick();
    assert!(app.agent_session_prompt_open(session_of(&app, &first)));

    let second = chat(&app, 1);
    app.select_chat(&second);
    app.agent_on();

    assert!(closed(&outbound).is_empty(), "a turn was running");
    assert!(
        app.bound_session_of(&second).is_none(),
        "no assistant was made"
    );
    let status = app
        .status
        .as_ref()
        .map(|(text, ..)| text.clone())
        .unwrap_or_default();
    assert!(status.contains("unbind"), "{status}");
    assert!(
        status.contains("1 assistants are running") || status.contains("1 assistant"),
        "{status}"
    );
}

#[test]
fn each_thing_that_makes_an_assistant_busy_keeps_it_awake_on_its_own() {
    let (mut app, _) = app_with_room_for(4, ScriptedLink::new());
    let id = give_an_assistant(&mut app, 0);
    app.show_teams_tab();
    let session = session_of(&app, &id);
    assert!(app.agent_session_can_sleep(session), "idle, it can");

    agent(&mut app)
        .additional_sessions
        .get_mut(&session)
        .unwrap()
        .prompt_open = true;
    assert!(!app.agent_session_can_sleep(session), "a turn is running");
    agent(&mut app)
        .additional_sessions
        .get_mut(&session)
        .unwrap()
        .prompt_open = false;

    agent(&mut app).watching_turns.insert(session);
    assert!(
        !app.agent_session_can_sleep(session),
        "it is watching a chat"
    );
    agent(&mut app).watching_turns.remove(&session);

    agent(&mut app)
        .additional_sessions
        .get_mut(&session)
        .unwrap()
        .restoring = true;
    assert!(
        !app.agent_session_can_sleep(session),
        "its history is loading"
    );
    agent(&mut app)
        .additional_sessions
        .get_mut(&session)
        .unwrap()
        .restoring = false;

    app.switch_to_agent_session(session);
    assert!(
        !app.agent_session_can_sleep(session),
        "its prompt is on screen"
    );
    app.show_teams_tab();
    assert!(app.agent_session_can_sleep(session));
}
#[test]
fn an_agent_that_cannot_close_a_session_keeps_the_limit_and_says_so() {
    let (mut app, outbound) = app_with_room_for(1, ScriptedLink::new().without_close());
    give_an_assistant(&mut app, 0);
    let second = chat(&app, 1);
    app.select_chat(&second);
    app.agent_on();

    assert!(closed(&outbound).is_empty(), "it was never asked to");
    assert!(app.bound_session_of(&second).is_none());
    let status = app
        .status
        .as_ref()
        .map(|(text, ..)| text.clone())
        .unwrap_or_default();
    assert!(status.contains("cannot close"), "{status}");
    assert!(status.contains("live_sessions"), "{status}");
}

#[test]
fn removing_an_assistant_closes_its_running_session() {
    let (mut app, outbound) = app_with_room_for(4, ScriptedLink::new());
    let id = give_an_assistant(&mut app, 0);
    let session = session_of(&app, &id);
    app.show_teams_tab();

    app.agent_unbind();

    assert_eq!(closed(&outbound), [session]);
    assert!(app.bound_session_of(&id).is_none());
}

#[test]
fn many_chats_can_each_have_a_saved_assistant_and_none_of_them_runs_until_needed() {
    use crate::agent::SessionKind;
    use crate::assistant_state::{Saved, SavedSession};
    let store = Arc::new(teams_client::MemoryStore::new());
    let mut sessions = vec![SavedSession::new("main-remote", &SessionKind::Main, false)];
    for index in 0..100 {
        sessions.push(SavedSession::new(
            format!("remote-{index}"),
            &SessionKind::Chat(format!("19:chat-{index}@thread.v2")),
            true,
        ));
    }
    Saved::new("claude", &agent_cwd_for_tests().to_string_lossy(), sessions).save(store.as_ref());

    let (mut app, outbound) = app_with_agent(ScriptedLink::new(), false);
    app.set_assistant_state(store, "claude".into());
    app.start_agent();
    app.on_tick();

    assert_eq!(
        app.bound_agent_conversations().len(),
        100,
        "every chat's assistant is remembered"
    );
    assert!(
        app.live_agent_sessions().is_empty(),
        "and none of them is running"
    );
    assert_eq!(
        session_requests(&outbound).len(),
        1,
        "only the main session was asked for"
    );
}

fn agent_cwd_for_tests() -> std::path::PathBuf {
    if cfg!(windows) {
        std::path::PathBuf::from("C:/agent-fixture")
    } else {
        std::path::PathBuf::from("/agent-fixture")
    }
}
