use super::chat::{AUTOFILL_MAX_PAGES, AUTOFILL_MIN_MESSAGES, merge_messages};
use super::*;
use crate::demo::DemoBackend;
use crate::editor::Mode;
use crate::emoji;
use crate::render::ImageStore;
use ratatui::crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::collections::HashSet;
use std::io::{Read, Write};
use teams_client::Reaction;

#[derive(Debug)]
struct ObservingAgentLink {
    inner: crate::agent::scripted::ScriptedLink,
    outbound: Arc<std::sync::Mutex<Vec<crate::agent::Outbound>>>,
    reject_prompts: bool,
}

impl crate::agent::AgentLink for ObservingAgentLink {
    fn request(&mut self, request: crate::agent::Outbound) -> Result<(), crate::agent::AgentError> {
        if self.reject_prompts && matches!(&request, crate::agent::Outbound::Prompt { .. }) {
            return Err(crate::agent::AgentError::Busy);
        }
        self.outbound.lock().unwrap().push(request.clone());
        self.inner.request(request)
    }

    fn poll(&mut self, max: usize) -> Vec<crate::agent::Inbound> {
        self.inner.poll(max)
    }

    fn shutdown(&mut self, budget: Duration) {
        self.inner.shutdown(budget);
    }
}

fn app_with_agent(
    inner: crate::agent::scripted::ScriptedLink,
    reject_prompts: bool,
) -> (App, Arc<std::sync::Mutex<Vec<crate::agent::Outbound>>>) {
    let outbound = Arc::new(std::sync::Mutex::new(Vec::new()));
    let link = ObservingAgentLink {
        inner,
        outbound: outbound.clone(),
        reject_prompts,
    };
    let cwd = if cfg!(windows) {
        std::path::PathBuf::from("C:/agent-fixture")
    } else {
        std::path::PathBuf::from("/agent-fixture")
    };
    let launch = crate::agent::Launch {
        program: cwd.join("agent"),
        args: Vec::new(),
        cwd: cwd.clone(),
    };
    let (app, _) = App::for_test_with_agent(
        Arc::new(DemoBackend::instant()),
        Box::new(link),
        launch,
        cwd,
    );
    (app, outbound)
}

fn ready_agent(app: &mut App) {
    app.start_agent();
    app.show_agent_tab();
    app.on_tick();
    assert!(app.agent_ready(), "scripted session opened");
}

struct AgentWriteSpy {
    inner: DemoBackend,
    sent: Arc<std::sync::Mutex<Vec<String>>>,
    send_failure_status: Option<u16>,
    code_style: teams_client::CodeBlockStyle,
}

impl Backend for AgentWriteSpy {
    fn label(&self) -> String {
        self.inner.label()
    }
    fn me(&self) -> Result<Me, Error> {
        self.inner.me()
    }
    fn chats(&self) -> Result<Vec<Chat>, Error> {
        self.inner.chats()
    }
    fn find_people(&self, query: &str) -> Result<Vec<Contact>, Error> {
        self.inner.find_people(query)
    }
    fn open_chat(&self, who: &Contact) -> Result<Chat, Error> {
        self.inner.open_chat(who)
    }
    fn messages(&self, chat_id: &str, older: Option<&str>) -> Result<Page, Error> {
        self.inner.messages(chat_id, older)
    }
    fn send(
        &self,
        chat_id: &str,
        html: &str,
        mentions: &[teams_client::OutMention],
        reply_to: Option<&teams_client::ReplyTarget>,
    ) -> Result<Msg, Error> {
        self.sent.lock().unwrap().push(html.to_owned());
        if let Some(status) = self.send_failure_status {
            return Err(Error::Status {
                operation: "send message",
                status,
                message: if status >= 500 {
                    "delivery is unknown".to_owned()
                } else {
                    "the service refused the send".to_owned()
                },
            });
        }
        self.inner.send(chat_id, html, mentions, reply_to)
    }
    fn can_edit(&self) -> bool {
        self.inner.can_edit()
    }
    fn edit(
        &self,
        chat_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[teams_client::OutMention],
    ) -> Result<(), Error> {
        self.inner.edit(chat_id, message_id, html, mentions)
    }
    fn can_quote_reply(&self) -> bool {
        true
    }
    fn code_block_style(&self) -> teams_client::CodeBlockStyle {
        self.code_style
    }
    fn can_post_to_channels(&self) -> bool {
        self.inner.can_post_to_channels()
    }
    fn can_list_teams(&self) -> bool {
        self.inner.can_list_teams()
    }
    fn teams(&self) -> Result<Vec<teams_client::Team>, Error> {
        self.inner.teams()
    }
    fn reaction_emoji(&self) -> Result<Vec<teams_client::EmojiInfo>, Error> {
        self.inner.reaction_emoji()
    }
    fn serves_image(&self, url: &str) -> bool {
        self.inner.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        self.inner.image(url)
    }
}

fn agent_write_app(
    policy: crate::settings::AssistantConfirm,
    fail_as_unknown: bool,
) -> (App, Arc<std::sync::Mutex<Vec<String>>>) {
    agent_write_app_with_send_failure(policy, fail_as_unknown.then_some(500))
}

fn agent_write_app_with_send_failure(
    policy: crate::settings::AssistantConfirm,
    send_failure_status: Option<u16>,
) -> (App, Arc<std::sync::Mutex<Vec<String>>>) {
    agent_write_app_with_style(
        policy,
        send_failure_status,
        teams_client::CodeBlockStyle::Codeblock,
    )
}

fn agent_write_app_with_style(
    policy: crate::settings::AssistantConfirm,
    send_failure_status: Option<u16>,
    code_style: teams_client::CodeBlockStyle,
) -> (App, Arc<std::sync::Mutex<Vec<String>>>) {
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let backend = Arc::new(AgentWriteSpy {
        inner: DemoBackend::instant(),
        sent: sent.clone(),
        send_failure_status,
        code_style,
    });
    let cwd = if cfg!(windows) {
        std::path::PathBuf::from("C:/agent-write-fixture")
    } else {
        std::path::PathBuf::from("/agent-write-fixture")
    };
    let launch = crate::agent::Launch {
        program: cwd.join("agent"),
        args: Vec::new(),
        cwd: cwd.clone(),
    };
    let (mut app, _) = App::for_test_with_agent(
        backend,
        Box::new(crate::agent::scripted::ScriptedLink::new()),
        launch,
        cwd,
    );
    app.set_assistant_confirm(policy);
    app.start();
    pump(&mut app, |app| app.chats.loaded() && app.me.is_some());
    ready_agent(&mut app);
    (app, sent)
}

fn prepared_agent_send(
    app: &App,
    conversation: &str,
    body: &str,
) -> crate::agent::tools::PreparedWrite {
    app.prepare_agent_write(
        "teams_send",
        &serde_json::json!({
            "conversation_id": conversation,
            "body": body
        }),
        None,
    )
    .unwrap()
}

fn mcp_tool_result_is_error(response: crate::agent::mcp::McpResponse) -> bool {
    match response {
        crate::agent::mcp::McpResponse::Result(value) => {
            value["isError"].as_bool().unwrap_or(false)
        }
        crate::agent::mcp::McpResponse::Error { code, message } => {
            panic!("unexpected MCP error {code}: {message}")
        }
    }
}

fn age_agent_write_modal(app: &mut App) -> crate::agent::permit::WritePermit {
    let Overlay::AgentWrite(mut write) = app.overlay.clone() else {
        panic!("prepared write is awaiting approval");
    };
    write.since = Instant::now() - Duration::from_secs(1);
    app.overlay = Overlay::AgentWrite(write.clone());
    write
}

fn mcp_frame(stream: &mut interprocess::local_socket::Stream, value: &serde_json::Value) {
    let mut bytes = serde_json::to_vec(value).unwrap();
    bytes.push(b'\n');
    stream.write_all(&bytes).unwrap();
}

fn mcp_response(
    stream: &mut interprocess::local_socket::Stream,
    mut app: Option<&mut App>,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut frame = Vec::new();
    let mut byte = [0u8; 1];
    while Instant::now() < deadline {
        if let Some(app) = app.as_deref_mut() {
            app.on_tick();
        }
        match stream.read(&mut byte) {
            // An empty nonblocking Windows named pipe reads as end of stream, so there it only means "nothing yet".
            #[cfg(unix)]
            Ok(0) => panic!("MCP endpoint disconnected before replying"),
            #[cfg(windows)]
            Ok(0) => std::thread::sleep(Duration::from_millis(5)),
            Ok(_) if byte[0] == b'\n' => {
                return serde_json::from_slice(&frame).unwrap();
            }
            Ok(_) => frame.push(byte[0]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("MCP response read failed: {error}"),
        }
    }
    panic!("MCP response did not arrive");
}

fn app_mcp_stream(app: &App) -> interprocess::local_socket::Stream {
    use interprocess::local_socket::traits::Stream as _;

    let endpoint = app
        .agent
        .as_ref()
        .and_then(|agent| agent.mcp_endpoint.as_ref())
        .expect("test app has an MCP endpoint")
        .declaration(std::path::PathBuf::new())
        .env
        .into_iter()
        .find(|(name, _)| name == std::ffi::OsStr::new("VTTEAMS_MCP_ENDPOINT"))
        .and_then(|(_, value)| value.into_string().ok())
        .expect("endpoint environment value is text");
    let stream = crate::agent::mcp::connect_endpoint(&endpoint).unwrap();
    // The test keeps the app running between reads, so a read must not wait. Named pipes have no read timeout, but
    // they can be nonblocking.
    #[cfg(unix)]
    stream
        .set_recv_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    #[cfg(windows)]
    stream.set_nonblocking(true).unwrap();
    stream
}

#[derive(Clone)]
struct McpSharedWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl Write for McpSharedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct FailOnceWriter(Arc<std::sync::atomic::AtomicBool>);

impl Write for FailOnceWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.0.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("the display write failed"));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn append_mcp_frame(bytes: &mut Vec<u8>, value: &serde_json::Value) {
    bytes.extend(serde_json::to_vec(value).unwrap());
    bytes.push(b'\n');
}

#[test]
fn mcp_bridge_discovers_tools_rejects_pre_ready_calls_and_returns_a_real_tool_result() {
    let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    let mut stream = app_mcp_stream(&app);

    mcp_frame(
        &mut stream,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "app-fixture", "version": "test" }
            }
        }),
    );
    let initialized = mcp_response(&mut stream, None);
    assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
    mcp_frame(
        &mut stream,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    );

    mcp_frame(
        &mut stream,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "teams_me", "arguments": {} }
        }),
    );
    let not_ready = mcp_response(&mut stream, Some(&mut app));
    assert_eq!(not_ready["result"]["isError"], true);

    ready_agent(&mut app);
    mcp_frame(
        &mut stream,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        }),
    );
    let discovery = mcp_response(&mut stream, Some(&mut app));
    assert!(
        discovery["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "teams_me")
    );

    mcp_frame(
        &mut stream,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "teams_me", "arguments": {} }
        }),
    );
    let tool_result = mcp_response(&mut stream, Some(&mut app));
    assert_eq!(tool_result["id"], 4);
    assert_eq!(tool_result["result"]["isError"], false);
    assert!(
        tool_result["result"]["structuredContent"]["display_name"]
            .as_str()
            .is_some()
    );
}

#[test]
fn mcp_stdio_bridge_returns_a_real_tool_result_from_the_selected_backend() {
    let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    ready_agent(&mut app);
    let stream = app_mcp_stream(&app);
    // The bridge reads on its own thread and, on Windows, needs a blocking stream (an empty nonblocking pipe reads as
    // end of stream).
    #[cfg(windows)]
    {
        use interprocess::local_socket::traits::Stream as _;
        stream.set_nonblocking(false).unwrap();
    }
    let mut input = Vec::new();
    append_mcp_frame(
        &mut input,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "bridge-fixture", "version": "test" }
            }
        }),
    );
    append_mcp_frame(
        &mut input,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    );
    append_mcp_frame(
        &mut input,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }),
    );
    append_mcp_frame(
        &mut input,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "teams_me", "arguments": {} }
        }),
    );

    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    let thread_output = Arc::clone(&output);
    let (done, completed) = std::sync::mpsc::channel();
    let bridge = std::thread::spawn(move || {
        let result = crate::agent::mcp::bridge_streams(
            stream,
            std::io::Cursor::new(input),
            McpSharedWriter(thread_output),
        );
        let _ = done.send(result);
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let result = loop {
        app.on_tick();
        if let Ok(result) = completed.try_recv() {
            break result;
        }
        assert!(Instant::now() < deadline, "stdio MCP bridge did not finish");
        std::thread::sleep(Duration::from_millis(5));
    };
    bridge.join().unwrap();
    result.unwrap();

    let output = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    let replies = output
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(replies.len(), 3);
    assert!(
        replies[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "teams_me")
    );
    assert_eq!(replies[2]["id"], 3);
    assert_eq!(replies[2]["result"]["isError"], false);
    assert!(
        replies[2]["result"]["structuredContent"]["display_name"]
            .as_str()
            .is_some()
    );
}

#[test]
fn assistant_write_requires_reviewable_allow_and_sends_the_exact_previewed_payload_once() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let prepared = prepared_agent_send(&app, "demo-platform", "hello **platform**");
    let exact_payload = prepared.payload.clone();
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);

    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(screen.contains("Confirm Teams write"), "{screen}");
    // The message is reviewed as Markdown, the form it was written in, not as the HTML that goes out.
    assert!(screen.contains("Message to send (Markdown)"), "{screen}");
    assert!(
        !screen.contains("Session mode:"),
        "always mode does not arm later writes: {screen}"
    );
    // Drawn as Teams will draw it: the emphasis is applied, not shown as asterisks.
    assert!(screen.contains("hello platform"), "{screen}");
    assert!(
        !screen.contains("**") && !screen.contains("<p>"),
        "{screen}"
    );
    assert!(screen.contains("Reject"), "{screen}");
    assert!(
        sent.lock().unwrap().is_empty(),
        "preparation is not dispatch"
    );
    assert!(result.try_recv().is_err(), "no MCP result before approval");
    let Overlay::AgentWrite(default) = app.overlay.clone() else {
        panic!("write modal remains open");
    };
    assert!(!default.allow_selected, "Reject is the default choice");
    app.confirm_agent_write(default, true);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        sent.lock().unwrap().is_empty(),
        "immediate confirmation is ignored"
    );
    assert!(result.try_recv().is_err());

    let too_small = age_agent_write_modal(&mut app);
    crate::ui::render_to_string(&mut app, 20, 8);
    app.confirm_agent_write(too_small, true);
    assert!(
        sent.lock().unwrap().is_empty(),
        "unreviewable writes stay local"
    );
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(result.try_recv().is_err());

    let reviewable = age_agent_write_modal(&mut app);
    crate::ui::render_to_string(&mut app, 100, 30);
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    assert!(
        app.write_preview_line_count(&reviewable, &plan) <= usize::from(plan.payload.height),
        "a short preview fits without scrolling"
    );
    let reviewable = age_agent_write_modal(&mut app);
    app.confirm_agent_write(reviewable, true);
    app.on_tick();
    let mcp_result = match result.try_recv().unwrap() {
        crate::agent::mcp::McpResponse::Result(value) => value,
        crate::agent::mcp::McpResponse::Error { code, message } => {
            panic!("unexpected MCP error {code}: {message}")
        }
    };
    assert_eq!(mcp_result["isError"], false);
    assert_eq!(sent.lock().unwrap().as_slice(), [exact_payload]);
}

#[test]
fn assistant_write_allow_requires_complete_preview_coverage_for_keyboard_and_mouse() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let body = (0..40)
        .map(|n| format!("Paragraph {n}: this complete message must be reviewed before sending."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let prepared = prepared_agent_send(&app, "demo-platform", &body);
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);

    let screen = crate::ui::render_to_string(&mut app, 100, 20);
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal remains open");
    };
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    let total = app.write_preview_line_count(&write, &plan);
    assert!(plan.payload.height > 0);
    assert!(
        total > usize::from(plan.payload.height),
        "the preview extends below the viewport: {screen}"
    );
    assert!(
        screen.contains("below"),
        "the footer counts the hidden tail: {screen}"
    );
    let _ = age_agent_write_modal(&mut app);

    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    crate::ui::render_to_string(&mut app, 100, 20);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(sent.lock().unwrap().is_empty(), "keyboard Allow is refused");
    assert!(result.try_recv().is_err());
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(message, _, error)| *error && message.contains("review every row")),
        "{:?}",
        app.status
    );

    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: plan.allow.x,
        row: plan.allow.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        sent.lock().unwrap().is_empty(),
        "mouse Allow is refused too"
    );
    assert!(result.try_recv().is_err());

    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal remains open");
    };
    assert!(
        write.layout_stale,
        "the changed offset has not been drawn yet"
    );
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        sent.lock().unwrap().is_empty(),
        "keyboard Allow waits for redraw"
    );
    assert!(result.try_recv().is_err());
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: plan.allow.x,
        row: plan.allow.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        sent.lock().unwrap().is_empty(),
        "mouse Allow waits for redraw too"
    );
    assert!(result.try_recv().is_err());

    let screen = crate::ui::render_to_string(&mut app, 100, 20);
    assert!(
        screen.contains("tail visible"),
        "the end is now visible: {screen}"
    );
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal remains open");
    };
    assert!(!write.layout_stale, "the changed offset has been drawn");
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    assert!(
        usize::from(write.scroll) >= plan.payload_scroll_limit(total),
        "End reaches the current preview tail"
    );
    assert!(
        !write.preview_coverage_complete(&plan, total),
        "jumping to End does not cover the unseen middle"
    );
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        sent.lock().unwrap().is_empty(),
        "End cannot approve by keyboard"
    );
    assert!(result.try_recv().is_err());
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: plan.allow.x,
        row: plan.allow.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        sent.lock().unwrap().is_empty(),
        "End cannot approve by mouse"
    );
    assert!(result.try_recv().is_err());

    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    crate::ui::render_to_string(&mut app, 100, 20);
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal remains open");
    };
    assert!(write.preview_coverage_rows(&plan, total) > 0);
    loop {
        let Overlay::AgentWrite(write) = app.overlay.clone() else {
            panic!("write modal remains open");
        };
        let plan = app.view.geometry.agent_write_plan.clone().unwrap();
        if write.preview_coverage_complete(&plan, total) {
            break;
        }
        press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
        crate::ui::render_to_string(&mut app, 100, 20);
    }
    let _ = age_agent_write_modal(&mut app);
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: plan.allow.x,
        row: plan.allow.y,
        modifiers: KeyModifiers::NONE,
    });
    app.on_tick();
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "fully reviewed write is sent once"
    );
    assert!(!mcp_tool_result_is_error(result.try_recv().unwrap()));
}

#[test]
fn assistant_write_resize_invalidates_old_coverage_and_requires_sequential_review() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let body = (0..40)
        .map(|n| format!("Paragraph {n}: resize must not hide the message tail."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let prepared = prepared_agent_send(&app, "demo-platform", &body);
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    crate::ui::render_to_string(&mut app, 100, 30);
    let _ = age_agent_write_modal(&mut app);
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    crate::ui::render_to_string(&mut app, 100, 30);
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);

    app.on_resize(None);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        sent.lock().unwrap().is_empty(),
        "End cannot approve by mouse"
    );
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(message, _, error)| *error && message.contains("redraw")),
        "{:?}",
        app.status
    );

    crate::ui::render_to_string(&mut app, 100, 18);
    let Overlay::AgentWrite(resized) = app.overlay.clone() else {
        panic!("write modal remains open");
    };
    assert!(!resized.layout_stale, "the new layout has been drawn");
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    let total = app.write_preview_line_count(&resized, &plan);
    assert_eq!(
        resized.preview_coverage_rows(&plan, total),
        0,
        "the old frame's coverage cannot be reused after resizing"
    );
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        sent.lock().unwrap().is_empty(),
        "a resized preview requires complete review"
    );

    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    crate::ui::render_to_string(&mut app, 100, 18);
    loop {
        let Overlay::AgentWrite(write) = app.overlay.clone() else {
            panic!("write modal remains open");
        };
        let plan = app.view.geometry.agent_write_plan.clone().unwrap();
        if write.preview_coverage_complete(&plan, total) {
            break;
        }
        press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
        crate::ui::render_to_string(&mut app, 100, 18);
    }
    let _ = age_agent_write_modal(&mut app);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    app.on_tick();
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(!mcp_tool_result_is_error(result.try_recv().unwrap()));
}

#[test]
fn a_write_to_a_chat_with_a_long_id_is_shown_whole_and_can_be_allowed() {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let prepared = prepared_agent_send(&app, "demo-platform", "I am not a bot");
    let (response, _result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    let Overlay::AgentWrite(mut write) = app.overlay.clone() else {
        panic!("write modal is open");
    };
    // A real chat id is longer than the dialog's width with its label.
    let id = "19:b179e430-451e-4f12-a9a6-fc10c92cb327_fe8b816b-107f-4b9d-a36f-d84338803b7e@unq.gbl.spaces";
    write.details[0] = format!("Conversation id: {id}");
    app.overlay = Overlay::AgentWrite(write);

    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        screen.contains("d84338803b7e@unq.gbl.spaces"),
        "the end of the id: {screen}"
    );
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal is open");
    };
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    assert!(crate::agent::permit::labels_fit(&plan, &write), "{screen}");
    // Enter on Allow is not refused as "too small" (it waits out the confirmation gap instead).
    let aged = age_agent_write_modal(&mut app);
    crate::ui::render_to_string(&mut app, 100, 30);
    let mut aged = aged;
    aged.details[0] = format!("Conversation id: {id}");
    app.confirm_agent_write(aged, true);
    assert!(
        app.status
            .as_ref()
            .is_none_or(|(text, ..)| !text.contains("too small")),
        "{:?}",
        app.status
    );
}

#[test]
fn in_the_write_dialog_left_is_allow_right_is_reject_and_tab_goes_to_the_other() {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let prepared = prepared_agent_send(&app, "demo-platform", "hello");
    let (response, _result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    let selected = |app: &App| match &app.overlay {
        Overlay::AgentWrite(write) => write.allow_selected,
        _ => panic!("write modal is open"),
    };
    assert!(!selected(&app), "Reject is the default");
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert!(
        selected(&app),
        "Left is the Allow button, drawn on the left"
    );
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert!(!selected(&app), "Right is the Reject button");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(selected(&app));
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(!selected(&app));
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert!(selected(&app));
}

#[test]
fn e_in_the_write_dialog_edits_the_draft_in_place_and_the_edited_text_is_what_is_sent() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    app.set_keymap(Keymap::Standard);
    // The person is writing a prompt when the assistant's draft comes up for approval.
    let chat = app.chats.items()[0].id.clone();
    app.show_teams_tab();
    app.select_chat(&chat);
    app.agent_on();
    pump(&mut app, |app| app.agent_ready());
    app.editor.set_text("a prompt being typed");
    let prepared = prepared_agent_send(&app, "demo-platform", "draft from the agent");
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains("e edit"),
        "the dialog says it can be edited: {screen}"
    );

    // `e` edits the message where it is, in a form over the dialog; the box and its mode are left alone.
    press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::AgentWriteEdit);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains("Edit the draft") && screen.contains("draft from the agent"),
        "{screen}"
    );
    assert!(app.assistant_tab_active(), "still a prompt");
    assert_eq!(app.editor.text(), "a prompt being typed");

    // Esc goes back to the dialog with the agent's text.
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(app.assistant_tab_active());

    // Edit it for real, and review: the dialog shows the new text, nothing is sent, the agent has no answer yet.
    press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
    type_text(&mut app, " plus my own words");
    press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let Overlay::AgentWrite(shown) = app.overlay.clone() else {
        panic!(
            "the edited write is shown to be allowed again: {:?}",
            app.overlay
        );
    };
    assert!(shown.preview.contains("plus my own words"), "{shown:?}");
    assert!(!shown.allow_selected, "Reject is the default again");
    assert!(app.assistant_tab_active(), "and it is still a prompt");
    assert_eq!(app.editor.text(), "a prompt being typed");
    assert!(sent.lock().unwrap().is_empty());
    assert!(result.try_recv().is_err());

    // The edited dialog has to be seen like any other before it can be allowed.
    crate::ui::render_to_string(&mut app, 100, 30);
    let write = age_agent_write_modal(&mut app);
    crate::ui::render_to_string(&mut app, 100, 30);
    app.confirm_agent_write(write, true);
    app.on_tick();
    let sent_now = sent.lock().unwrap().clone();
    assert_eq!(sent_now.len(), 1, "{sent_now:?}");
    assert!(sent_now[0].contains("plus my own words"), "{sent_now:?}");
    // The agent is told that what it wrote is not what went.
    let answer = match result.try_recv().unwrap() {
        crate::agent::mcp::McpResponse::Result(value) => value.to_string(),
        other => panic!("{other:?}"),
    };
    assert!(
        answer.contains("edited your draft") && answer.contains("plus my own words"),
        "{answer}"
    );
}
#[test]
fn a_write_is_previewed_as_the_message_will_look_without_escape_backslashes() {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let body = "Ugh, error() and malloc never play nicely.\n\n1. Hoist the \\$vector checks above the allocation.\n2. Throwing \\<STORE>/\\<MAXSTACK> may be fine; see `ZSTORE` and *before* the free.";
    let prepared = prepared_agent_send(&app, "demo-platform", body);
    let (response, _result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(screen.contains("<STORE>/<MAXSTACK>"), "{screen}");
    assert!(screen.contains("$vector"), "{screen}");
    assert!(
        screen.contains("ZSTORE") && !screen.contains('`'),
        "code is drawn, not fenced in ticks: {screen}"
    );
    assert!(
        !screen.contains("\\<") && !screen.contains("\\$"),
        "no escape backslash is left in the preview: {screen}"
    );
    assert!(!screen.contains("*before*"), "{screen}");
}

#[test]
fn assistant_session_mode_dialog_discloses_that_later_writes_skip_confirmation() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let prepared = prepared_agent_send(&app, "demo-platform", "first write");
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);

    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        screen.contains("Session mode: Allow arms this conversation;"),
        "{screen}"
    );
    assert!(
        screen.contains("later link-free writes skip confirmation."),
        "{screen}"
    );
    assert!(
        screen.contains("Links") && screen.contains("always ask again."),
        "{screen}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "disclosing session arming does not dispatch the write"
    );
    assert!(result.try_recv().is_err(), "approval is still required");
}

/// The assistant proposes a send to the demo chat; the receiver gets the answer, and the flag says whether it waits for
/// the person.
fn propose_send(
    app: &mut App,
    session: crate::agent::SessionId,
    body: &str,
) -> (
    std::sync::mpsc::Receiver<crate::agent::mcp::McpResponse>,
    bool,
) {
    let prepared = prepared_agent_send(app, "demo-platform", body);
    let (response, result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    let asked = matches!(app.overlay, Overlay::AgentWrite(_));
    (result, asked)
}

/// Allow the write that waits, as the person would: after the dialog has been drawn and the pause has passed.
fn allow_waiting_write(app: &mut App) {
    let _ = age_agent_write_modal(app);
    crate::ui::render_to_string(app, 100, 30);
    let write = age_agent_write_modal(app);
    app.confirm_agent_write(write, true);
    app.on_tick();
}

#[test]
fn a_session_approval_does_not_cover_what_the_assistant_writes_while_watching() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let session = app.agent.as_ref().unwrap().session;
    let (first, asked) = propose_send(&mut app, session, "first, in conversation");
    assert!(asked);
    allow_waiting_write(&mut app);
    assert!(!mcp_tool_result_is_error(first.try_recv().unwrap()));
    let (second, asked) = propose_send(&mut app, session, "second, same conversation");
    assert!(
        !asked,
        "the approval covers a later write while the person is prompting"
    );
    app.on_tick();
    assert!(!mcp_tool_result_is_error(second.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 2);

    // The agent is now told to watch a chat. What it writes meanwhile answers messages nobody has read.
    let (watch, _) = std::sync::mpsc::sync_channel(1);
    app.on_mcp_request(crate::agent::mcp::McpRequest {
        session,
        protocol_version: None,
        method: crate::agent::mcp::McpMethod::Call {
            name: "teams_wait_for_messages".into(),
            arguments: serde_json::json!({ "conversation_id": "demo-platform" }),
        },
        response: watch,
    });
    let (third, asked) = propose_send(&mut app, session, "third, while watching");
    assert!(!asked, "a watching turn opens no dialog by itself");
    assert_eq!(app.parked_drafts(), 1);
    app.run_command("agent drafts");
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        screen.contains("Allow covers this write only")
            && screen.contains("watching a conversation"),
        "the dialog says why: {screen}"
    );
    assert!(
        !screen.contains("Allow arms this conversation"),
        "and does not offer to arm: {screen}"
    );
    assert_eq!(sent.lock().unwrap().len(), 2, "nothing went out unasked");
    allow_waiting_write(&mut app);
    assert!(!mcp_tool_result_is_error(third.try_recv().unwrap()));
    let (fourth, asked) = propose_send(&mut app, session, "fourth, still watching");
    assert!(!asked);
    app.run_command("agent drafts");
    assert!(
        matches!(app.overlay, Overlay::AgentWrite(_)),
        "allowing one write while watching arms nothing"
    );
    allow_waiting_write(&mut app);
    assert!(!mcp_tool_result_is_error(fourth.try_recv().unwrap()));

    // When the turn ends the person is back in charge, and what they approved before covers the next prompt.
    app.on_agent_event(crate::agent::Inbound::PromptFinished {
        session,
        stop: crate::agent::PromptStop::EndTurn,
    });
    let (fifth, asked) = propose_send(&mut app, session, "fifth, a new turn");
    assert!(!asked);
    app.on_tick();
    assert!(!mcp_tool_result_is_error(fifth.try_recv().unwrap()));
}

#[test]
fn a_session_approval_covers_one_write_in_a_session_restored_from_history() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let session = app.agent.as_ref().unwrap().session;
    // The agent loads the session it was asked to: its history came back, and with it whatever it had read.
    let agent = app.agent.as_mut().unwrap();
    agent.restoring = true;
    agent.remote_id = Some("earlier".into());
    app.on_agent_event(crate::agent::Inbound::SessionOpened {
        local_id: session,
        remote_id: "earlier".into(),
    });
    assert!(
        app.agent
            .as_ref()
            .unwrap()
            .restored_sessions
            .contains(&session)
    );

    let (first, asked) = propose_send(&mut app, session, "first in a restored session");
    assert!(asked);
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        screen.contains("Allow covers this write only") && screen.contains("earlier history"),
        "{screen}"
    );
    allow_waiting_write(&mut app);
    assert!(!mcp_tool_result_is_error(first.try_recv().unwrap()));
    let (_second, asked) = propose_send(&mut app, session, "second in a restored session");
    assert!(asked, "the first approval armed nothing");
    assert_eq!(sent.lock().unwrap().len(), 1);

    // A session the agent opened afresh has no such history.
    let agent = app.agent.as_mut().unwrap();
    agent.restoring = false;
    app.on_agent_event(crate::agent::Inbound::SessionOpened {
        local_id: session,
        remote_id: "new".into(),
    });
    assert!(
        !app.agent
            .as_ref()
            .unwrap()
            .restored_sessions
            .contains(&session)
    );
}

/// The assistant calls one of the Teams tools; the answer is not waited for.
fn assistant_calls(
    app: &mut App,
    session: crate::agent::SessionId,
    tool: &str,
    arguments: serde_json::Value,
) {
    let (response, answer) = std::sync::mpsc::sync_channel(1);
    app.on_mcp_request(crate::agent::mcp::McpRequest {
        session,
        protocol_version: None,
        method: crate::agent::mcp::McpMethod::Call {
            name: tool.into(),
            arguments,
        },
        response,
    });
    app.on_tick();
    drop(answer);
}

/// The assistant reports a call of one of its own tools, as an agent does while it works.
fn assistant_announces(
    app: &mut App,
    session: crate::agent::SessionId,
    id: &str,
    kind: crate::agent::ToolKind,
) {
    app.on_agent_event(crate::agent::Inbound::Update {
        session,
        update: crate::agent::SessionUpdate::ToolCall {
            id: id.into(),
            title: Some("A tool".into()),
            status: Some(crate::agent::ToolStatus::InProgress),
            kind: Some(kind),
            announced: true,
        },
    });
}

#[test]
fn a_session_approval_does_not_cover_a_write_to_people_who_cannot_see_what_the_assistant_read() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let session = app.agent.as_ref().unwrap().session;
    // A one-to-one chat with Ada, then a write to the Platform group, which has two people who are not Ada.
    assistant_calls(
        &mut app,
        session,
        "teams_read_messages",
        serde_json::json!({ "conversation_id": "demo-ada" }),
    );
    let (first, asked) = propose_send(&mut app, session, "first, to the group");
    assert!(asked);
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        screen.contains("This session has read")
            && screen.contains("2 people who will see this message cannot see"),
        "the dialog says what was read and who cannot see it: {screen}"
    );
    assert!(
        screen.contains("Allow covers this write only"),
        "and that the approval is for this write only: {screen}"
    );
    assert!(!screen.contains("Allow arms this conversation"), "{screen}");
    allow_waiting_write(&mut app);
    assert!(!mcp_tool_result_is_error(first.try_recv().unwrap()));
    let (_second, asked) = propose_send(&mut app, session, "second, to the group");
    assert!(asked, "allowing one write armed nothing");
    assert_eq!(sent.lock().unwrap().len(), 1);
}

#[test]
fn reading_only_what_the_recipients_can_see_leaves_the_session_approval_alone() {
    let (mut app, _sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let session = app.agent.as_ref().unwrap().session;
    // The group's own messages, and a chat with Ada, who is in the group: everyone in the group can see both.
    assistant_calls(
        &mut app,
        session,
        "teams_read_messages",
        serde_json::json!({ "conversation_id": "demo-platform" }),
    );
    assistant_calls(
        &mut app,
        session,
        "teams_search",
        serde_json::json!({ "conversation_id": "demo-platform", "query": "p99" }),
    );
    let (first, asked) = propose_send(&mut app, session, "first, to the group");
    assert!(asked);
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        !screen.contains("This session has read") && !screen.contains("own tools"),
        "nothing to add: {screen}"
    );
    allow_waiting_write(&mut app);
    assert!(!mcp_tool_result_is_error(first.try_recv().unwrap()));
    let (second, asked) = propose_send(&mut app, session, "second, to the group");
    assert!(!asked, "the approval covers the next write");
    app.on_tick();
    assert!(!mcp_tool_result_is_error(second.try_recv().unwrap()));
}

#[test]
fn the_assistants_own_tools_and_the_chat_list_are_shown_with_a_write_and_end_the_session_approval()
{
    use crate::agent::ToolKind;
    let (mut app, _sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let session = app.agent.as_ref().unwrap().session;
    assistant_announces(&mut app, session, "a", ToolKind::Read);
    assistant_announces(&mut app, session, "a", ToolKind::Read);
    assistant_announces(&mut app, session, "b", ToolKind::Execute);
    assistant_announces(&mut app, session, "c", ToolKind::Think);
    assistant_calls(&mut app, session, "teams_list_chats", serde_json::json!({}));
    let (first, asked) = propose_send(&mut app, session, "first, to the group");
    assert!(asked);
    let screen = crate::ui::render_to_string(&mut app, 110, 40);
    assert!(
        screen.contains("own tools in this session (1 read, 1 command)"),
        "each call counted once, and only the kinds that bring something in: {screen}"
    );
    assert!(screen.contains("listed your chats or teams"), "{screen}");
    assert!(screen.contains("Allow covers this write only"), "{screen}");
    allow_waiting_write(&mut app);
    assert!(!mcp_tool_result_is_error(first.try_recv().unwrap()));
    let (_second, asked) = propose_send(&mut app, session, "second, to the group");
    assert!(asked);
}

#[test]
fn what_the_assistant_reads_while_a_write_waits_must_be_seen_before_it_is_allowed() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let session = app.agent.as_ref().unwrap().session;
    let (write, asked) = propose_send(&mut app, session, "waiting for the person");
    assert!(asked);
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(!screen.contains("This session has read"), "{screen}");
    // While the dialog is open the assistant reads a chat the group's other people cannot see.
    assistant_calls(
        &mut app,
        session,
        "teams_read_messages",
        serde_json::json!({ "conversation_id": "demo-ada" }),
    );
    allow_waiting_write(&mut app);
    assert!(
        sent.lock().unwrap().is_empty(),
        "this press did not allow it"
    );
    assert!(write.try_recv().is_err());
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        screen.contains("This session has read") && screen.contains("cannot see"),
        "the dialog came back with what changed: {screen}"
    );
    allow_waiting_write(&mut app);
    assert!(!mcp_tool_result_is_error(write.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 1);
}

#[test]
fn drafts_made_while_the_assistant_watches_wait_until_the_person_asks_for_them() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let session = app.agent.as_ref().unwrap().session;
    assistant_calls(
        &mut app,
        session,
        "teams_wait_for_messages",
        serde_json::json!({ "conversation_id": "demo-platform" }),
    );
    let (first, asked) = propose_send(&mut app, session, "first draft, from a guest's question");
    assert!(!asked, "no dialog takes the screen");
    assert!(matches!(app.overlay, Overlay::None));
    let (second, _) = propose_send(&mut app, session, "second draft");
    assert_eq!(app.parked_drafts(), 2);
    assert!(sent.lock().unwrap().is_empty());
    assert!(first.try_recv().is_err() && second.try_recv().is_err());
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        screen.contains("2 drafts wait for you: :agent drafts"),
        "the person is told, where they look: {screen}"
    );

    // Asking opens the oldest, as the dialog it would have been, with the usual checks before Allow.
    app.run_command("agent drafts");
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        matches!(app.overlay, Overlay::AgentWrite(_)) && screen.contains("first draft"),
        "{screen}"
    );
    allow_waiting_write(&mut app);
    assert!(!mcp_tool_result_is_error(first.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(
        matches!(app.overlay, Overlay::None),
        "the next draft does not open by itself"
    );
    assert_eq!(app.parked_drafts(), 1);

    app.run_command("agent drafts");
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("the second draft opens when asked for");
    };
    app.answer_agent_write(write.id, false);
    assert!(mcp_tool_result_is_error(second.try_recv().unwrap()));
    assert_eq!(app.parked_drafts(), 0);
    assert_eq!(sent.lock().unwrap().len(), 1);

    app.run_command("agent drafts");
    assert!(matches!(app.overlay, Overlay::None));
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(text, ..)| text.contains("no draft waiting"))
    );
}

#[test]
fn a_draft_is_not_opened_over_another_dialog_and_one_made_outside_a_watch_still_opens_at_once() {
    let (mut app, _sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let session = app.agent.as_ref().unwrap().session;
    let (_ordinary, asked) = propose_send(&mut app, session, "not while watching");
    assert!(asked, "outside a watch the dialog opens as before");
    assert_eq!(app.parked_drafts(), 0);

    assistant_calls(
        &mut app,
        session,
        "teams_wait_for_messages",
        serde_json::json!({ "conversation_id": "demo-platform" }),
    );
    let (_parked, _) = propose_send(&mut app, session, "while watching, different text");
    assert_eq!(app.parked_drafts(), 1);
    app.run_command("agent drafts");
    assert!(
        matches!(&app.overlay, Overlay::AgentWrite(w) if w.preview.contains("not while watching")),
        "the dialog already open is not replaced"
    );
    assert_eq!(app.parked_drafts(), 1);
}

#[test]
fn a_write_in_always_mode_shows_what_was_read_too() {
    let (mut app, _sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let session = app.agent.as_ref().unwrap().session;
    assistant_calls(
        &mut app,
        session,
        "teams_read_messages",
        serde_json::json!({ "conversation_id": "demo-grace" }),
    );
    let (_write, asked) = propose_send(&mut app, session, "to the group");
    assert!(asked);
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(
        screen.contains("This session has read") && screen.contains("cannot see"),
        "{screen}"
    );
    assert!(
        !screen.contains("Session mode:"),
        "there is no session approval to explain when every write asks: {screen}"
    );
}

#[test]
fn assistant_session_confirmation_is_scoped_and_rejection_does_not_arm_it() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);

    let rejected = prepared_agent_send(&app, "demo-platform", "reject me");
    let (response, rejected_result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, rejected, response);
    let rejected = age_agent_write_modal(&mut app);
    app.answer_agent_write(rejected.id, false);
    assert!(mcp_tool_result_is_error(
        rejected_result.try_recv().unwrap()
    ));
    assert!(sent.lock().unwrap().is_empty());

    let first = prepared_agent_send(&app, "demo-platform", "approve me");
    let (response, first_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, first, response);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    let _ = age_agent_write_modal(&mut app);
    crate::ui::render_to_string(&mut app, 100, 30);
    let first = age_agent_write_modal(&mut app);
    app.confirm_agent_write(first, true);
    app.on_tick();
    assert!(!mcp_tool_result_is_error(first_result.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 1);

    let next = prepared_agent_send(&app, "demo-platform", "same session, same conversation");
    let (response, next_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, next, response);
    assert!(
        matches!(app.overlay, Overlay::None),
        "session arm skips the modal"
    );
    app.on_tick();
    assert!(!mcp_tool_result_is_error(next_result.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 2);

    let other_conversation = prepared_agent_send(&app, "demo-grace", "confirm the other chat");
    let (response, other_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, other_conversation, response);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    let other_conversation = age_agent_write_modal(&mut app);
    app.answer_agent_write(other_conversation.id, false);
    assert!(mcp_tool_result_is_error(other_result.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 2);

    app.set_assistant_confirm(crate::settings::AssistantConfirm::Always);
    let always = prepared_agent_send(&app, "demo-platform", "always confirm");
    let (response, always_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, always, response);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    let always = age_agent_write_modal(&mut app);
    app.answer_agent_write(always.id, false);
    assert!(mcp_tool_result_is_error(always_result.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 2);
}

#[test]
fn selected_profile_mcp_servers_attach_to_main_and_additional_sessions() {
    let (mut app, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    let extra = crate::agent::McpServer {
        name: "docs".into(),
        command: std::path::PathBuf::from("/fixture/docs-server"),
        args: vec!["--stdio".into()],
        env: vec![("DOCS_TOKEN".into(), "synthetic".into())],
    };
    app.set_assistant_mcp_servers(vec![extra.clone()]);
    ready_agent(&mut app);
    assert!(app.add_agent_session(SessionKind::Workspace).is_some());

    let requests = outbound.lock().unwrap();
    let sessions = requests
        .iter()
        .filter_map(|request| match request {
            crate::agent::Outbound::NewSession(session) => Some(session),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(sessions.len(), 2);
    for session in sessions {
        assert_eq!(
            session
                .mcp_servers
                .iter()
                .map(|server| server.name.as_str())
                .collect::<Vec<_>>(),
            ["vtteams", "docs"]
        );
        assert_eq!(session.mcp_servers[1], extra);
    }
    drop(requests);
    app.shutdown_agent(Duration::from_millis(50));
}

#[test]
fn assistant_exit_cancels_an_unapproved_write_without_dispatching_it() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let prepared = prepared_agent_send(&app, "demo-platform", "cancel on exit");
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);

    app.on_agent_event(crate::agent::Inbound::Exited { code: Some(0) });

    assert!(matches!(app.overlay, Overlay::None));
    assert!(mcp_tool_result_is_error(result.try_recv().unwrap()));
    assert!(sent.lock().unwrap().is_empty());
}

#[test]
fn assistant_write_resolves_mentions_for_the_requested_chat_and_shows_channel_audience() {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    app.select_chat("demo-grace");
    let prepared =
        prepared_agent_send(&app, "demo-platform", "Please review this, @Linus Torvalds");
    let crate::agent::tools::WriteOperation::Send { mentions, .. } = &prepared.operation else {
        panic!("prepared operation is a chat send");
    };
    assert!(
        mentions.iter().any(|mention| mention.user_id == "u-linus"),
        "the requested conversation's roster resolved Linus: {:?}",
        mentions
            .iter()
            .map(|mention| &mention.user_id)
            .collect::<Vec<_>>()
    );
    assert!(
        !mentions.iter().any(|mention| mention.user_id == "u-grace"),
        "the visible chat's roster did not retarget mention resolution"
    );

    app.show_tab(crate::view::Tab::Teams);
    pump(&mut app, |app| app.teams.loaded());
    let channel = app
        .prepare_agent_write(
            "teams_post",
            &serde_json::json!({
                "conversation_id": "demo-chan-releases",
                "body": "Release update",
                "subject": "4.3"
            }),
            None,
        )
        .unwrap();
    assert_eq!(
        channel.audience.as_deref(),
        Some("Everyone in Engineering › Releases will see this.")
    );
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, channel, response);
    let write = age_agent_write_modal(&mut app);
    crate::ui::render_to_string(&mut app, 100, 9);
    app.confirm_agent_write(write, true);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        result.try_recv().is_err(),
        "hidden audience/fields cannot be approved"
    );
    let screen = crate::ui::render_to_string(&mut app, 100, 14);
    assert!(
        screen.contains("Everyone in Engineering › Releases will see this."),
        "{screen}"
    );
}

#[test]
fn an_inflight_write_blocks_retries_across_session_replacement_until_a_definite_result() {
    let (mut app, sent) = agent_write_app_with_style(
        crate::settings::AssistantConfirm::Always,
        None,
        teams_client::CodeBlockStyle::EditorCard,
    );
    let body = "one send\n\n```rust\nlet n = 1;\n```";
    let prepared = prepared_agent_send(&app, "demo-platform", body);
    let original_html = prepared.payload.clone();
    let session = app.agent.as_ref().unwrap().session;
    let (response, first_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    let id = match &app.overlay {
        Overlay::AgentWrite(write) => write.id,
        _ => panic!("write awaits approval"),
    };
    app.answer_agent_write(id, true);
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert_eq!(app.active_agent_writes.len(), 1);

    let cwd = if cfg!(windows) {
        std::path::PathBuf::from("C:/agent-write-replacement")
    } else {
        std::path::PathBuf::from("/agent-write-replacement")
    };
    app.set_agent_link(
        Box::new(crate::agent::scripted::ScriptedLink::new()),
        crate::agent::Launch {
            program: cwd.join("agent"),
            args: Vec::new(),
            cwd: cwd.clone(),
        },
        cwd,
        None,
    );
    app.agent.as_mut().unwrap().ready = true;
    let new_session = app.agent.as_ref().unwrap().session;
    let retry = prepared_agent_send(&app, "demo-platform", body);
    assert_ne!(retry.payload, original_html);
    let (response, retry_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(new_session, retry.clone(), response);
    assert!(mcp_tool_result_is_error(retry_result.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 1);

    app.on_tick();
    assert!(!mcp_tool_result_is_error(first_result.try_recv().unwrap()));
    assert!(app.active_agent_writes.is_empty());
    let (response, _) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(new_session, retry, response);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
}

#[test]
fn a_previously_queued_duplicate_cannot_dispatch_while_another_session_is_inflight() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let first_session = app.agent.as_ref().unwrap().session;
    let second_session = app
        .add_agent_session(crate::agent::SessionKind::Workspace)
        .unwrap();
    app.agent
        .as_mut()
        .unwrap()
        .additional_sessions
        .get_mut(&second_session)
        .unwrap()
        .ready = true;
    let prepared = prepared_agent_send(&app, "demo-platform", "same request");
    let source = prepared.source_with_body("same request".into()).unwrap();
    let mut retry = prepared.clone();
    retry.payload = "<p>changed mention resolution</p>".into();
    let crate::agent::tools::WriteOperation::Send { html, .. } = &mut retry.operation else {
        panic!("prepared write is a send");
    };
    *html = retry.payload.clone();
    let retry = retry.with_source(source);
    assert_ne!(prepared.fingerprint(), retry.fingerprint());
    assert_eq!(prepared.fingerprints()[1], retry.fingerprints()[1]);

    let (first_response, first_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(first_session, prepared, first_response);
    let first_id = match &app.overlay {
        Overlay::AgentWrite(write) => write.id,
        _ => panic!("first write awaits approval"),
    };
    let (second_response, second_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(second_session, retry, second_response);
    let second_id = match &app.overlay {
        Overlay::AgentWrite(write) => write.id,
        _ => panic!("second write awaits approval"),
    };
    app.answer_agent_write(first_id, true);
    app.answer_agent_write(second_id, true);
    assert!(mcp_tool_result_is_error(second_result.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(
        !app.agent
            .as_ref()
            .unwrap()
            .confirm
            .is_armed(second_session, "demo-platform"),
        "the blocked duplicate cannot arm the second session"
    );
    app.on_tick();
    assert!(!mcp_tool_result_is_error(first_result.try_recv().unwrap()));
    assert!(app.active_agent_writes.is_empty());
}

#[test]
fn the_app_wide_inflight_limit_blocks_a_write_queued_before_saturation() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let session = app.agent.as_ref().unwrap().session;
    let prepared = prepared_agent_send(&app, "demo-platform", "queued before saturation");
    let (response, result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    let id = match &app.overlay {
        Overlay::AgentWrite(write) => write.id,
        _ => panic!("write awaits approval"),
    };
    for index in 0..crate::agent::confirm::MAX_ACTIVE_WRITES {
        app.active_agent_writes.insert(
            (session, index as u64 + 10),
            (
                format!("conversation-{index}"),
                vec![format!("write-{index}")],
            ),
        );
    }
    app.answer_agent_write(id, true);
    assert!(mcp_tool_result_is_error(result.try_recv().unwrap()));
    assert!(sent.lock().unwrap().is_empty());
    assert!(
        !app.agent
            .as_ref()
            .unwrap()
            .confirm
            .is_armed(session, "demo-platform")
    );
}

#[test]
fn ambiguous_assistant_write_result_survives_session_replacement_and_blocks_an_exact_retry() {
    let (mut app, sent) = agent_write_app_with_style(
        crate::settings::AssistantConfirm::Always,
        Some(500),
        teams_client::CodeBlockStyle::EditorCard,
    );
    let body = "do not retry blindly\n\n```rust\nlet n = 1;\n```";
    let prepared = prepared_agent_send(&app, "demo-platform", body);
    let original_html = prepared.payload.clone();
    let original_fingerprint = prepared.fingerprint().to_owned();
    let (response, first_result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    let _ = age_agent_write_modal(&mut app);
    crate::ui::render_to_string(&mut app, 100, 30);
    let write = age_agent_write_modal(&mut app);
    app.confirm_agent_write(write, true);

    let cwd = if cfg!(windows) {
        std::path::PathBuf::from("C:/agent-write-replacement")
    } else {
        std::path::PathBuf::from("/agent-write-replacement")
    };
    app.set_agent_link(
        Box::new(crate::agent::scripted::ScriptedLink::new()),
        crate::agent::Launch {
            program: cwd.join("agent"),
            args: Vec::new(),
            cwd: cwd.clone(),
        },
        cwd,
        None,
    );
    app.on_tick();
    let first_result = match first_result.try_recv().unwrap() {
        crate::agent::mcp::McpResponse::Result(value) => value,
        crate::agent::mcp::McpResponse::Error { code, message } => {
            panic!("unexpected MCP error {code}: {message}")
        }
    };
    assert_eq!(first_result["isError"], true);
    assert!(
        first_result["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("delivery not confirmed")),
        "{first_result}"
    );
    assert_eq!(sent.lock().unwrap().len(), 1);

    ready_agent(&mut app);
    let retry = prepared_agent_send(&app, "demo-platform", body);
    assert_ne!(retry.payload, original_html, "code cards use fresh IDs");
    assert_eq!(retry.fingerprint(), original_fingerprint);
    let (response, retry_result) = std::sync::mpsc::sync_channel(1);
    let new_session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(new_session, retry, response);
    let retry_result = match retry_result.try_recv().unwrap() {
        crate::agent::mcp::McpResponse::Result(value) => value,
        crate::agent::mcp::McpResponse::Error { code, message } => {
            panic!("unexpected MCP error {code}: {message}")
        }
    };
    assert_eq!(retry_result["isError"], true);
    assert_eq!(sent.lock().unwrap().len(), 1);
}

#[test]
fn write_approval_waits_for_drawn_selection_and_successful_frame() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let session = app.agent.as_ref().unwrap().session;
    let prepared = prepared_agent_send(&app, "demo-platform", "review this");
    let (response, result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    let _ = age_agent_write_modal(&mut app);
    let mut display = crate::output::Display::fixed(Vec::new(), 100, 30).unwrap();
    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(sent.lock().unwrap().is_empty());
    assert!(result.try_recv().is_err());
    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();
    display.make_size_fail(true);
    assert!(
        display
            .frame(&mut app, crate::output::CursorShape::Block)
            .is_err()
    );
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(sent.lock().unwrap().is_empty());
    display.make_size_fail(false);
    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    app.on_tick();
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(!mcp_tool_result_is_error(result.try_recv().unwrap()));
}

#[test]
fn assistant_write_preview_coverage_advances_only_after_output_succeeds() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let prepared = prepared_agent_send(&app, "demo-platform", "review this");
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    let output_failed = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut display =
        crate::output::Display::fixed(FailOnceWriter(output_failed), 100, 30).unwrap();

    assert!(
        display
            .frame(&mut app, crate::output::CursorShape::Block)
            .is_err(),
        "the first terminal write fails"
    );
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal remains open");
    };
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    let total = app.write_preview_line_count(&write, &plan);
    assert_eq!(
        write.preview_coverage_rows(&plan, total),
        0,
        "a frame that was not written contributes no reviewed rows"
    );

    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal remains open");
    };
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    let total = app.write_preview_line_count(&write, &plan);
    assert!(write.preview_coverage_complete(&plan, total));
    let write = age_agent_write_modal(&mut app);
    app.confirm_agent_write(write, true);
    app.on_tick();
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(!mcp_tool_result_is_error(result.try_recv().unwrap()));
}

#[test]
fn assistant_write_approval_fails_closed_when_the_text_viewport_is_too_narrow() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let prepared = prepared_agent_send(&app, "demo-platform", "must fit the actual text viewport");
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    crate::ui::render_to_string(&mut app, 17, 24);
    let write = age_agent_write_modal(&mut app);
    let plan = app.view.geometry.agent_write_plan.clone().unwrap();
    assert!(
        plan.payload_text().width < 16,
        "approval checks the text viewport after its interior margins: {plan:?}"
    );
    app.confirm_agent_write(write, true);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(sent.lock().unwrap().is_empty());
    assert!(result.try_recv().is_err());
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(message, _, error)| *error && message.contains("too small to review")),
        "{:?}",
        app.status
    );
}

#[test]
fn armed_session_requires_review_for_links_and_unverified_payloads() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let session = app.agent.as_ref().unwrap().session;
    let gate = &mut app.agent.as_mut().unwrap().confirm;
    let (id, _) = gate
        .register(session, "demo-platform".into(), "arm".into(), true)
        .unwrap();
    assert!(gate.approve(id, true));
    assert!(gate.cancel(id));

    let prepared = prepared_agent_send(&app, "demo-platform", "[site](https://example.test)");
    let (response, link_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(screen.contains("https://example.test"), "{screen}");
    assert!(sent.lock().unwrap().is_empty());
    let write = age_agent_write_modal(&mut app);
    app.confirm_agent_write(write, true);
    app.on_tick();
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(!mcp_tool_result_is_error(link_result.try_recv().unwrap()));

    let mut prepared = prepared_agent_send(&app, "demo-platform", "unverified");
    let payload = "<img srcset=\"https://example.test/image 1x\">".to_owned();
    prepared.payload = payload.clone();
    let crate::agent::tools::WriteOperation::Send { html, .. } = &mut prepared.operation else {
        panic!("prepared write is a send");
    };
    *html = payload;
    let (response, unverified_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    crate::ui::render_to_string(&mut app, 120, 40);
    let write = age_agent_write_modal(&mut app);
    let id = write.id;
    app.confirm_agent_write(write, true);
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(unverified_result.try_recv().is_err());
    app.answer_agent_write(id, false);

    let prepared = prepared_agent_send(&app, "demo-platform", "no links");
    let (response, plain_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    app.on_tick();
    assert_eq!(sent.lock().unwrap().len(), 2);
    assert!(!mcp_tool_result_is_error(plain_result.try_recv().unwrap()));
}

#[test]
fn assistant_write_preview_shows_exact_payload_link_targets() {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let targets = [
        "HTTPS://Upper.example.test/path",
        "ftp://files.example.test/notes",
        "javascript:alert(1)",
        "//cdn.example.test/resource",
    ];
    let source = "https://source.example.test/not-outgoing";
    let mut prepared = prepared_agent_send(&app, "demo-platform", &format!("[link]({source})"));
    let payload = targets
        .iter()
        .map(|target| format!("<a href=\"{target}\">link</a>"))
        .collect::<String>();
    prepared.payload = payload.clone();
    let crate::agent::tools::WriteOperation::Send { html, .. } = &mut prepared.operation else {
        panic!("prepared write is a send");
    };
    *html = payload;
    let (response, _) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    for target in targets {
        assert!(
            screen.contains(target),
            "missing payload target {target}: {screen}"
        );
    }
    assert!(
        !screen.contains(source),
        "source must not replace payload: {screen}"
    );
}

#[test]
fn assistant_write_preview_draws_inline_styles_as_the_timeline_does() {
    use ratatui::style::Modifier;
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let mut prepared = prepared_agent_send(&app, "demo-platform", "styled");
    let payload = concat!(
        "<p><strong>bold</strong> <del>struck</del> <u>under</u> ",
        "<span style=\"color:#c00\">red</span> <span>&#xE001;planted&#xE000;</span></p>"
    )
    .to_owned();
    prepared.payload = payload.clone();
    let crate::agent::tools::WriteOperation::Send { html, .. } = &mut prepared.operation else {
        panic!("prepared write is a send");
    };
    *html = payload;
    let (response, _) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    crate::ui::render_to_string(&mut app, 120, 40);
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("the write is being asked about");
    };
    let lines = app.write_preview_lines(&write, 80);
    let style_of = |word: &str| {
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains(word))
            .unwrap_or_else(|| panic!("no span with {word}: {lines:?}"))
            .style
    };
    assert!(style_of("bold").add_modifier.contains(Modifier::BOLD));
    assert!(
        style_of("struck")
            .add_modifier
            .contains(Modifier::CROSSED_OUT)
    );
    assert!(
        style_of("under")
            .add_modifier
            .contains(Modifier::UNDERLINED)
    );
    assert_ne!(style_of("red").fg, style_of("bold").fg);
    // A marker planted in the payload is not a style: it was removed on the way, so the word is drawn plain.
    let planted = style_of("planted");
    assert!(
        !planted.add_modifier.contains(Modifier::CROSSED_OUT)
            && !planted.add_modifier.contains(Modifier::UNDERLINED),
        "{planted:?}"
    );
}

#[test]
fn an_unverified_outgoing_link_attribute_cannot_be_approved() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let mut prepared = prepared_agent_send(&app, "demo-platform", "link");
    let payload = "<img srcset=\"https://example.test/image 1x\">".to_owned();
    prepared.payload = payload.clone();
    let crate::agent::tools::WriteOperation::Send { html, .. } = &mut prepared.operation else {
        panic!("prepared write is a send");
    };
    *html = payload;
    let (response, result) = std::sync::mpsc::sync_channel(1);
    let session = app.agent.as_ref().unwrap().session;
    app.queue_agent_write(session, prepared, response);
    crate::ui::render_to_string(&mut app, 120, 40);
    let write = age_agent_write_modal(&mut app);
    app.confirm_agent_write(write, true);
    assert!(sent.lock().unwrap().is_empty());
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(text, _, error)| *error && text.contains("could not verify"))
    );
    assert!(result.try_recv().is_err());
}

#[test]
fn session_approval_capacity_change_requires_a_redrawn_notice() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let session = app.agent.as_ref().unwrap().session;
    let prepared = prepared_agent_send(&app, "demo-platform", "review this write");
    let (response, result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    let initial = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(initial.contains("arms this conversation"), "{initial}");
    let _ = age_agent_write_modal(&mut app);

    let gate = &mut app.agent.as_mut().unwrap().confirm;
    for index in 0..256 {
        let (id, _) = gate
            .register(session, format!("other-{index}"), "action".into(), true)
            .unwrap();
        assert!(gate.approve(id, true));
        assert!(gate.cancel(id));
    }
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal")
    };
    app.confirm_agent_write(write, true);
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal")
    };
    assert!(write.layout_stale);
    assert!(write.session_approval_unavailable);
    assert!(
        write
            .details
            .iter()
            .any(|detail| detail.contains("this write only"))
    );
    assert!(
        !write
            .details
            .iter()
            .any(|detail| detail.contains("arms this conversation"))
    );
    app.confirm_agent_write(write, true);
    assert!(sent.lock().unwrap().is_empty());
    assert!(result.try_recv().is_err());

    let updated = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(updated.contains("this write only"), "{updated}");
    let Overlay::AgentWrite(write) = app.overlay.clone() else {
        panic!("write modal")
    };
    app.confirm_agent_write(write, true);
    app.on_tick();
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(!mcp_tool_result_is_error(result.try_recv().unwrap()));
    assert!(
        !app.agent
            .as_ref()
            .unwrap()
            .confirm
            .is_armed(session, "demo-platform")
    );
}

#[test]
fn a_queued_duplicate_is_rechecked_after_another_session_has_ambiguous_delivery() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let first_session = app.agent.as_ref().unwrap().session;
    let second_session = app
        .add_agent_session(crate::agent::SessionKind::Workspace)
        .unwrap();
    app.agent
        .as_mut()
        .unwrap()
        .additional_sessions
        .get_mut(&second_session)
        .unwrap()
        .ready = true;

    let prepared = prepared_agent_send(&app, "demo-platform", "same immutable write");
    let source = prepared
        .source_with_body("same immutable write".into())
        .unwrap();
    let mut retry = prepared.clone();
    retry.payload = "<p>changed resolution</p>".into();
    let crate::agent::tools::WriteOperation::Send { html, .. } = &mut retry.operation else {
        panic!("prepared write is a send");
    };
    *html = retry.payload.clone();
    let retry = retry.with_source(source);
    assert_ne!(prepared.fingerprint(), retry.fingerprint());
    assert_eq!(prepared.fingerprints()[1], retry.fingerprints()[1]);
    let (first_response, first_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(first_session, prepared.clone(), first_response);
    let first_id = app
        .agent
        .as_ref()
        .unwrap()
        .pending_writes
        .iter()
        .find_map(|(id, pending)| (pending.session == first_session).then_some(*id))
        .unwrap();
    let (second_response, second_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(second_session, retry, second_response);
    let second_id = match &app.overlay {
        Overlay::AgentWrite(write) => write.id,
        _ => panic!("second session's duplicate awaits approval"),
    };

    let first = {
        let agent = app.agent.as_mut().unwrap();
        assert!(agent.confirm.approve(first_id, false));
        assert!(agent.confirm.dispatch(first_id));
        agent.pending_writes.remove(&first_id).unwrap()
    };
    let conversation = first.prepared.conversation.clone();
    let fingerprint = first.prepared.fingerprint().to_owned();
    let action = first.prepared.action.clone();
    app.on_agent_write_finished(super::agent_write::FinishedAgentWrite {
        session: first_session,
        id: first_id,
        action,
        conversation: conversation.clone(),
        fingerprints: first.prepared.fingerprints(),
        result: Err(Error::Transport {
            operation: "send message",
            source: Box::new(std::io::Error::other("ambiguous")),
        }),
        response: first.response,
        edited: None,
    });
    assert!(mcp_tool_result_is_error(first_result.try_recv().unwrap()));

    app.answer_agent_write(second_id, true);
    assert!(mcp_tool_result_is_error(second_result.try_recv().unwrap()));
    assert!(
        app.uncertain_agent_writes
            .contains(&(conversation, fingerprint))
    );
    assert!(
        !app.agent
            .as_ref()
            .unwrap()
            .confirm
            .is_armed(second_session, "demo-platform"),
        "a blocked duplicate cannot arm the second session"
    );
    assert!(sent.lock().unwrap().is_empty());
}

#[test]
fn app_ambiguous_write_registry_saturates_without_evicting_fingerprints() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Session, false);
    let capacity = crate::agent::confirm::MAX_UNCERTAIN_WRITES;
    let session = app.agent.as_ref().unwrap().session;
    let prepared = prepared_agent_send(&app, "demo-platform", "queued before saturation");
    let (pending_response, pending_result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, pending_response);
    let pending_id = match &app.overlay {
        Overlay::AgentWrite(write) => write.id,
        _ => panic!("write awaits approval before saturation"),
    };
    for index in 0..capacity {
        app.uncertain_agent_writes.insert((
            format!("conversation-{index}"),
            format!("fingerprint-{index}"),
        ));
    }
    let original = ("conversation-0".to_owned(), "fingerprint-0".to_owned());
    let (response, result) = std::sync::mpsc::sync_channel(1);
    app.on_agent_write_finished(super::agent_write::FinishedAgentWrite {
        session,
        id: u64::MAX,
        action: "send".into(),
        conversation: "overflow-conversation".into(),
        fingerprints: vec!["overflow-fingerprint".into()],
        result: Err(Error::Transport {
            operation: "send message",
            source: Box::new(std::io::Error::other("ambiguous")),
        }),
        response,
        edited: None,
    });
    assert!(app.uncertain_agent_writes_saturated);
    assert_eq!(app.uncertain_agent_writes.len(), capacity);
    assert!(app.uncertain_agent_writes.contains(&original));
    assert!(mcp_tool_result_is_error(result.try_recv().unwrap()));

    app.answer_agent_write(pending_id, true);
    assert!(mcp_tool_result_is_error(pending_result.try_recv().unwrap()));
    assert!(
        !app.agent
            .as_ref()
            .unwrap()
            .confirm
            .is_armed(session, "demo-platform"),
        "saturation blocks before approval can arm the session"
    );

    let prepared = prepared_agent_send(&app, "demo-platform", "no dispatch after saturation");
    let (response, rejected) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    assert!(mcp_tool_result_is_error(rejected.try_recv().unwrap()));
    assert!(sent.lock().unwrap().is_empty());
}

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

#[test]
fn assistant_prompt_enqueue_failure_keeps_composer_and_adds_no_user_row() {
    let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), true);
    ready_agent(&mut app);
    app.show_agent_tab();
    app.editor.set_text("keep this prompt");
    app.submit_agent_prompt();

    assert_eq!(app.editor.text(), "keep this prompt");
    assert!(app.agent_transcript().unwrap().rows().is_empty());
    assert!(!app.agent_prompt_open());
}

/// Turn the assistant on in the first chat the demo has and wait for it to be ready: the box is then a prompt.
fn bind_a_chat(app: &mut App) -> String {
    app.start();
    pump(app, |app| app.chats.loaded() && app.me.is_some());
    let id = app.chats.items()[0].id.clone();
    app.select_chat(&id);
    app.agent_on();
    app.on_tick();
    id
}

#[test]
fn a_chat_with_an_assistant_says_so_in_its_title_and_the_box_says_what_it_sends_to() {
    let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    app.start();
    pump(&mut app, |app| app.chats.loaded() && app.me.is_some());
    let chat = app.chats.items()[0].id.clone();
    app.select_chat(&chat);
    let screen = crate::ui::render_to_string(&mut app, 160, 30);
    assert!(
        !screen.contains("agent"),
        "no assistant, nothing said: {screen}"
    );

    app.agent_on();
    pump(&mut app, |app| app.agent_ready());
    let screen = crate::ui::render_to_string(&mut app, 160, 30);
    assert!(app.assistant_tab_active());
    assert!(screen.contains("PROMPT"), "{screen}");
    assert!(
        screen.contains("direct   agent"),
        "the title has it: {screen}"
    );

    app.toggle_prompt_mode();
    let screen = crate::ui::render_to_string(&mut app, 160, 30);
    assert!(!app.assistant_tab_active());
    assert!(!screen.contains("PROMPT"), "{screen}");
    assert!(
        app.agent_on_here(),
        "still there, the box is a message again"
    );
}
#[test]
fn a_reply_is_rendered_as_markdown_and_a_long_wait_shows_what_the_agent_is_doing() {
    use crate::agent::{Inbound, SessionUpdate, ToolStatus};
    let reply = format!(
        "The last build was **111.0**.\n\n{}\n\nend marker",
        (1..=60)
            .map(|n| format!("- row {n}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let (mut app, _) = app_with_agent(
        crate::agent::scripted::ScriptedLink::new().with_response(reply),
        false,
    );
    ready_agent(&mut app);
    bind_a_chat(&mut app);
    app.editor.set_text("what was the last build?");
    app.submit_agent_prompt();
    let session = app.active_agent_session_id().unwrap();
    app.on_agent_event(Inbound::Update {
        session,
        update: SessionUpdate::ToolCall {
            id: "t1".into(),
            title: Some("Read Teams messages".into()),
            status: Some(ToolStatus::InProgress),
            kind: None,
            announced: true,
        },
    });

    // No words yet: the heading says the agent is working, and the tool is listed.
    let waiting = crate::ui::render_to_string(&mut app, 120, 30);
    assert!(waiting.contains("working"), "{waiting}");
    assert!(waiting.contains("Read Teams messages"), "{waiting}");

    for _ in 0..20 {
        if !app.agent_prompt_open() {
            break;
        }
        app.on_tick();
    }
    assert!(!app.agent_prompt_open());
    let done = crate::ui::render_to_string(&mut app, 120, 30);
    assert!(
        !done.contains("**"),
        "emphasis is rendered, not shown: {done}"
    );
    assert!(!done.contains("working"), "{done}");
    assert!(
        done.contains("end marker"),
        "the chat follows a long reply to its end: {done}"
    );
}

#[test]
fn what_the_assistant_is_doing_is_said_in_a_row_above_the_message_box_and_leaves_with_the_turn() {
    use crate::agent::{Inbound, PromptStop, SessionUpdate};
    let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    ready_agent(&mut app);
    bind_a_chat(&mut app);
    assert_eq!(app.agent_activity(), None, "nothing is running");
    app.editor.set_text("what was the last build?");
    app.submit_agent_prompt();
    let session = app.active_agent_session_id().unwrap();
    let say = |app: &mut App, update| app.on_agent_event(Inbound::Update { session, update });

    // Sent and nothing back yet: working. The row is directly above the box, and the title says nothing of it.
    assert_eq!(app.agent_activity(), Some("working"));
    let frame = crate::ui::render_to_string(&mut app, 120, 30);
    let g = &app.view.geometry;
    let row = frame
        .lines()
        .nth(usize::from(g.banner.bottom().saturating_sub(1)))
        .unwrap_or_default();
    assert!(row.contains("Agent is working…"), "{row:?}\n{frame}");
    assert_eq!(g.banner.bottom(), g.editor.y, "directly above the box");
    assert!(!frame.contains("agent working"), "{frame}");

    say(
        &mut app,
        SessionUpdate::AgentThoughtChunk {
            message_id: None,
            text: "hm".into(),
        },
    );
    assert_eq!(app.agent_activity(), Some("thinking"));
    say(
        &mut app,
        SessionUpdate::AgentMessageChunk {
            message_id: None,
            text: "The last".into(),
        },
    );
    assert_eq!(app.agent_activity(), Some("replying"));
    let frame = crate::ui::render_to_string(&mut app, 120, 30);
    assert!(frame.contains("Agent is replying…"), "{frame}");

    app.on_agent_event(Inbound::PromptFinished {
        session,
        stop: PromptStop::EndTurn,
    });
    assert_eq!(app.agent_activity(), None);
    let frame = crate::ui::render_to_string(&mut app, 120, 30);
    assert!(!frame.contains("Agent is"), "{frame}");
    assert_eq!(app.view.geometry.banner.height, 0, "the row goes with it");
}

/// An app with a ready assistant and one chat loaded, to watch.
fn watch_app() -> (App, String) {
    let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    app.start();
    pump(&mut app, |app| app.chats.loaded() && app.me.is_some());
    let chat = app.chats.items()[0].id.clone();
    app.select_chat(&chat);
    pump(&mut app, |app| {
        app.states.get(&chat).is_some_and(|state| state.loaded)
    });
    ready_agent(&mut app);
    (app, chat)
}

/// Make the agent call `teams_wait_for_messages`; the answer, when there is one, arrives on the receiver.
fn watch_call(
    app: &mut App,
    arguments: serde_json::Value,
) -> std::sync::mpsc::Receiver<crate::agent::mcp::McpResponse> {
    let (response, received) = std::sync::mpsc::sync_channel(1);
    let session = app.main_agent_session_id().unwrap();
    app.on_mcp_request(crate::agent::mcp::McpRequest {
        session,
        protocol_version: None,
        method: crate::agent::mcp::McpMethod::Call {
            name: "teams_wait_for_messages".into(),
            arguments,
        },
        response,
    });
    received
}

fn tool_answer(
    received: &std::sync::mpsc::Receiver<crate::agent::mcp::McpResponse>,
) -> Option<serde_json::Value> {
    match received.try_recv().ok()? {
        crate::agent::mcp::McpResponse::Result(value) => Some(value),
        crate::agent::mcp::McpResponse::Error { code, message } => {
            panic!("unexpected MCP error {code}: {message}")
        }
    }
}

/// A message that arrives in `chat` from `from`, `seconds` after the newest one already there.
fn arrives(app: &mut App, chat: &str, id: &str, from: &str, seconds: i64) {
    let me = app.me_id().to_owned();
    let state = app.states.get_mut(chat).unwrap();
    let mut message = state.messages().last().unwrap().clone();
    message.id = id.into();
    message.created += chrono::Duration::seconds(seconds);
    message.modified = message.created;
    message.from_id = Some(from.into());
    message.from_name = "Someone".into();
    message.system = false;
    message.deleted = false;
    message.body = format!("text of {id}");
    message.html = false;
    message.attachments.clear();
    message.reactions.clear();
    message.delivery = teams_client::Delivery::Sent;
    state.receive_page(
        super::chat::Fetch::Newest { quiet: true },
        teams_client::Page {
            messages: vec![message],
            older: None,
        },
        &me,
    );
}

#[test]
fn a_watch_waits_for_another_person_and_answers_with_what_arrived() {
    let (mut app, chat) = watch_app();
    let me = app.me_id().to_owned();
    let received = watch_call(&mut app, serde_json::json!({ "conversation_id": chat }));
    app.on_tick();
    assert!(
        tool_answer(&received).is_none(),
        "nothing new yet: it waits"
    );

    // The person's own message is not news to the agent.
    arrives(&mut app, &chat, "mine", &me, 5);
    app.on_tick();
    assert!(
        tool_answer(&received).is_none(),
        "their own message does not end the wait"
    );

    arrives(&mut app, &chat, "theirs", "someone-else", 9);
    app.on_tick();
    let answer = tool_answer(&received).expect("another person posted");
    assert_eq!(answer["isError"], false);
    let result = &answer["structuredContent"];
    assert_eq!(result["timed_out"], false);
    let ids = result["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["theirs"]);
    let cursor = result["cursor"].as_str().unwrap().to_owned();

    // Called again with the cursor, it does not hand the same message over twice, and waits for the next.
    let next = watch_call(
        &mut app,
        serde_json::json!({ "conversation_id": chat, "since": cursor }),
    );
    app.on_tick();
    assert!(tool_answer(&next).is_none());
    arrives(&mut app, &chat, "later", "someone-else", 12);
    app.on_tick();
    let answer = tool_answer(&next).unwrap();
    assert_eq!(answer["structuredContent"]["messages"][0]["id"], "later");
}

#[test]
fn a_watch_that_finds_nothing_says_so_with_a_cursor_that_keeps_the_place() {
    let (mut app, chat) = watch_app();
    let received = watch_call(
        &mut app,
        serde_json::json!({ "conversation_id": chat, "timeout_seconds": 5 }),
    );
    app.on_tick();
    assert!(tool_answer(&received).is_none());
    app.watches[0].started = Instant::now() - Duration::from_secs(6);
    app.on_tick();
    let answer = tool_answer(&received).expect("the time is up");
    assert_eq!(answer["isError"], false);
    assert_eq!(answer["structuredContent"]["timed_out"], true);
    assert_eq!(
        answer["structuredContent"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let cursor = answer["structuredContent"]["cursor"]
        .as_str()
        .unwrap()
        .to_owned();

    // The place is kept: a message that arrived after the baseline is found by the next call, not lost.
    arrives(&mut app, &chat, "between", "someone-else", 30);
    let next = watch_call(
        &mut app,
        serde_json::json!({ "conversation_id": chat, "since": cursor }),
    );
    app.on_tick();
    let answer = tool_answer(&next).expect("it was already there");
    assert_eq!(answer["structuredContent"]["messages"][0]["id"], "between");
}

#[test]
fn a_watch_on_a_conversation_nobody_has_open_is_still_read() {
    let (mut app, watched) = watch_app();
    // Open a different chat, so the watched one is not the one being polled.
    let other = app
        .chats
        .items()
        .iter()
        .map(|chat| chat.id.clone())
        .find(|id| *id != watched)
        .expect("the demo has more than one chat");
    app.show_teams_tab();
    app.select_chat(&other);
    let _received = watch_call(&mut app, serde_json::json!({ "conversation_id": watched }));
    let old = Instant::now() - Duration::from_secs(3_600);
    app.states.get_mut(&watched).unwrap().sched.set_last(old);
    app.on_tick();
    assert!(
        app.states[&watched].sched.last() > old,
        "the watched conversation was read though it is not open"
    );
}

#[test]
fn a_watch_ends_when_its_turn_does_and_bad_calls_are_refused() {
    let (mut app, chat) = watch_app();
    let received = watch_call(&mut app, serde_json::json!({ "conversation_id": chat }));
    app.on_tick();
    assert!(tool_answer(&received).is_none());
    let session = app.main_agent_session_id().unwrap();
    app.on_agent_event(crate::agent::Inbound::PromptFinished {
        session,
        stop: crate::agent::PromptStop::Cancelled,
    });
    let answer = tool_answer(&received).expect("told that the turn ended");
    assert_eq!(answer["isError"], true);
    assert!(app.watches.is_empty());

    for arguments in [
        serde_json::json!({}),
        serde_json::json!({ "conversation_id": chat, "timeout_seconds": 100_000 }),
        serde_json::json!({ "conversation_id": chat, "since": "soon" }),
    ] {
        let refused = watch_call(&mut app, arguments);
        assert_eq!(tool_answer(&refused).unwrap()["isError"], true);
    }
    assert!(
        app.watches.is_empty(),
        "a refused call leaves nothing waiting"
    );
}

#[test]
fn watch_created_chat_states_are_capped_and_removed_when_their_watches_end() {
    let (mut app, _) = watch_app();
    let original_states = app.states.len();
    let mut responses = Vec::new();
    for index in 0..super::MAX_WATCHES {
        let conversation = format!("watch-only-{index}");
        responses.push(watch_call(
            &mut app,
            serde_json::json!({ "conversation_id": conversation }),
        ));
    }
    assert_eq!(app.watches.len(), super::MAX_WATCHES);
    assert_eq!(app.watch_states.len(), super::MAX_WATCHES);
    assert_eq!(app.states.len(), original_states + super::MAX_WATCHES);

    let rejected = watch_call(
        &mut app,
        serde_json::json!({ "conversation_id": "watch-over-capacity" }),
    );
    assert_eq!(tool_answer(&rejected).unwrap()["isError"], true);
    assert!(!app.states.contains_key("watch-over-capacity"));
    assert_eq!(app.watch_states.len(), super::MAX_WATCHES);

    app.end_watches(None, "test cleanup");
    assert!(app.watches.is_empty());
    assert!(app.watch_states.is_empty());
    assert_eq!(app.states.len(), original_states);
    assert!(
        responses
            .iter()
            .all(|response| tool_answer(response).is_some())
    );
}

#[test]
fn a_watch_state_adopted_as_the_open_chat_survives_watch_cleanup() {
    let (mut app, _) = watch_app();
    let conversation = "adopted-watch".to_owned();
    let response = watch_call(
        &mut app,
        serde_json::json!({ "conversation_id": conversation }),
    );
    assert!(app.watch_states.contains(&conversation));

    app.select_chat(&conversation);
    assert!(!app.watch_states.contains(&conversation));
    app.end_watches(None, "test cleanup");
    assert!(tool_answer(&response).is_some());
    assert!(app.states.contains_key(&conversation));
    assert_eq!(app.current.as_deref(), Some(conversation.as_str()));
}

#[test]
fn a_watch_state_adopted_by_a_bound_assistant_session_survives_cleanup() {
    let (mut app, _) = watch_app();
    let conversation = "bound-watch".to_owned();
    let response = watch_call(
        &mut app,
        serde_json::json!({ "conversation_id": conversation }),
    );
    assert!(app.watch_states.contains(&conversation));
    assert!(
        app.add_agent_session(crate::agent::SessionKind::Chat(conversation.clone()))
            .is_some()
    );
    assert!(
        app.bound_agent_conversations()
            .iter()
            .any(|id| id == &conversation)
    );

    app.end_watches(None, "test cleanup");
    assert!(tool_answer(&response).is_some());
    assert!(app.states.contains_key(&conversation));
    assert!(!app.watch_states.contains(&conversation));
}

/// Log lines of the vtteams crate, kept for tests that read them. The `log` facade takes one logger per process, so this
/// is installed once; a test looks for lines that only it could have produced.
static LOGGED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        if record.target().starts_with("vtteams") {
            LOGGED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

fn capture_logs() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = log::set_logger(&Capture);
        log::set_max_level(log::LevelFilter::Debug);
    });
}

fn logged() -> String {
    LOGGED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .join("\n")
}

#[test]
fn the_watch_trace_follows_a_call_from_start_to_end_and_holds_no_content() {
    capture_logs();
    let (mut app, chat) = watch_app();
    // Watch a chat that is not the open one, so the reads come from the watch.
    let other = app
        .chats
        .items()
        .iter()
        .map(|chat| chat.id.clone())
        .find(|id| *id != chat)
        .expect("the demo has more than one chat");
    app.show_teams_tab();
    app.select_chat(&other);
    // 29 seconds: a wait no other test makes, so these lines are this test's.
    let received = watch_call(
        &mut app,
        serde_json::json!({ "conversation_id": chat, "timeout_seconds": 29 }),
    );
    app.on_tick();
    // Long enough waiting for the log to say it is still waiting.
    app.watches[0].last_beat = Instant::now() - Duration::from_secs(40);
    app.on_tick();
    arrives(&mut app, &chat, "planted-id-9", "someone-else", 9);
    app.on_tick();
    assert!(tool_answer(&received).is_some());

    // A second call whose agent goes away before the answer.
    let abandoned = watch_call(
        &mut app,
        serde_json::json!({ "conversation_id": chat, "timeout_seconds": 29 }),
    );
    drop(abandoned);
    app.watches[0].started = Instant::now() - Duration::from_secs(30);
    app.on_tick();

    let log = logged();
    for expected in [
        "started: up to 29 s",
        "from now on",
        "own messages ignored",
        "conversation loaded (",
        "reading ",
        "watched by 1 call(s)",
        "baseline set from",
        "still waiting after",
        "ended after",
        "1 new message(s) of",
        "timed out with nothing new",
        "the agent had stopped listening",
    ] {
        assert!(
            log.contains(expected),
            "{expected:?} is missing from:\n{log}"
        );
    }
    // No content: neither the message, who sent it, nor the whole conversation id.
    for secret in [
        "text of planted-id-9",
        "planted-id-9",
        "Someone",
        chat.as_str(),
    ] {
        assert!(!log.contains(secret), "{secret:?} is in the log:\n{log}");
    }
}

/// Whether Enter with `modifiers` sent what had been typed (the box is empty afterwards) rather than adding a line, in a
/// Teams message box or in an assistant prompt, under a keymap and `enter` setting.
fn enter_sends(assistant: bool, keymap: Keymap, sends: bool, modifiers: KeyModifiers) -> bool {
    let mut app = if assistant {
        let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
        app.set_keymap(keymap);
        app.set_enter_sends(sends);
        app.start();
        pump(&mut app, |app| app.chats.loaded() && app.me.is_some());
        let chat = app.chats.items()[0].id.clone();
        app.select_chat(&chat);
        ready_agent(&mut app);
        app
    } else {
        let (mut app, _) = standard_app();
        app.set_keymap(keymap);
        app.set_enter_sends(sends);
        app.focus = Focus::Editor;
        app.editor.set_mode(crate::editor::Mode::Insert);
        app
    };
    type_text(&mut app, "one");
    press(&mut app, KeyCode::Enter, modifiers);
    app.editor.is_empty()
}

#[test]
fn enter_in_an_assistant_prompt_does_what_it_does_in_a_teams_message_box() {
    for (keymap, sends) in [
        (Keymap::Standard, true),
        (Keymap::Standard, false),
        (Keymap::Vim, true),
        (Keymap::Vim, false),
    ] {
        for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
            assert_eq!(
                enter_sends(true, keymap, sends, modifiers),
                enter_sends(false, keymap, sends, modifiers),
                "{keymap:?}, enter sends: {sends}, {modifiers:?}"
            );
        }
    }
    // And the rule itself, so agreeing with the box cannot mean both are wrong.
    assert!(enter_sends(
        true,
        Keymap::Standard,
        true,
        KeyModifiers::NONE
    ));
    assert!(!enter_sends(
        true,
        Keymap::Standard,
        true,
        KeyModifiers::SHIFT
    ));
    assert!(!enter_sends(
        true,
        Keymap::Standard,
        false,
        KeyModifiers::NONE
    ));
    assert!(enter_sends(
        true,
        Keymap::Standard,
        false,
        KeyModifiers::SHIFT
    ));
    assert!(!enter_sends(true, Keymap::Vim, true, KeyModifiers::NONE));
    assert!(enter_sends(true, Keymap::Vim, true, KeyModifiers::SHIFT));
}

#[test]
fn an_empty_assistant_prompt_names_the_keys_that_really_send_it() {
    let hint = |keymap: Keymap, sends: bool, mode: crate::editor::Mode| {
        let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
        app.set_keymap(keymap);
        app.set_enter_sends(sends);
        app.start();
        pump(&mut app, |app| app.chats.loaded() && app.me.is_some());
        let chat = app.chats.items()[0].id.clone();
        app.select_chat(&chat);
        ready_agent(&mut app);
        app.editor.set_mode(mode);
        crate::ui::render_to_string(&mut app, 120, 30)
    };
    use crate::editor::Mode;
    let screen = hint(Keymap::Standard, true, Mode::Insert);
    assert!(
        screen.contains("⏎ sends it, shift+⏎ adds a line"),
        "{screen}"
    );
    let screen = hint(Keymap::Standard, false, Mode::Insert);
    assert!(
        screen.contains("⏎ adds a line, ^s or shift+⏎ sends it"),
        "{screen}"
    );
    let screen = hint(Keymap::Vim, true, Mode::Insert);
    assert!(
        screen.contains("shift+⏎ or ^s sends it, ⏎ adds a line"),
        "{screen}"
    );
    let screen = hint(Keymap::Vim, true, Mode::Normal);
    assert!(
        screen.contains("Press i to type a prompt; ⏎ sends it"),
        "{screen}"
    );
    for screen in [
        hint(Keymap::Standard, true, Mode::Insert),
        hint(Keymap::Vim, true, Mode::Insert),
    ] {
        assert!(
            !screen.contains("Enter sends it to the assistant"),
            "{screen}"
        );
    }
}

/// What an agent replays for one earlier exchange: the prompt as sent (with vtteams's briefing in front), a tool, a reply.
fn earlier_exchange() -> Vec<crate::agent::SessionUpdate> {
    use crate::agent::{SessionKind, SessionUpdate, ToolStatus};
    vec![
        SessionUpdate::UserMessageChunk {
            message_id: None,
            text: format!(
                "{}what was the last build?",
                crate::agent::briefing::briefing(&SessionKind::Main, "", false)
            ),
        },
        SessionUpdate::ToolCall {
            id: "t1".into(),
            title: Some("Read Teams messages".into()),
            status: Some(ToolStatus::Completed),
            kind: None,
            announced: false,
        },
        SessionUpdate::AgentMessageChunk {
            message_id: Some("m1".into()),
            text: "The last build was **111.0**.".into(),
        },
    ]
}

fn session_requests(
    outbound: &Arc<std::sync::Mutex<Vec<crate::agent::Outbound>>>,
) -> Vec<Option<String>> {
    outbound
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| match request {
            crate::agent::Outbound::NewSession(session) => Some(session.restore.clone()),
            _ => None,
        })
        .collect()
}

/// Say something in the assistant tab that is showing and let the agent finish answering: this is what makes a session
/// one the agent keeps, and so one that a later run can load.
fn say(app: &mut App, text: &str) {
    app.editor.set_text(text);
    app.submit_agent_prompt();
    for _ in 0..20 {
        if !app.agent_prompt_open() {
            return;
        }
        app.on_tick();
    }
    panic!("the agent did not finish answering");
}

fn agent_rows(app: &App) -> Vec<(crate::agent::transcript::RowKind, String)> {
    app.agent_transcript()
        .unwrap()
        .rows()
        .iter()
        .map(|row| (row.kind, row.text.clone()))
        .collect()
}

#[test]
fn a_run_saves_its_sessions_and_the_next_run_loads_them_back_into_the_tabs() {
    use crate::agent::transcript::RowKind;
    let store = Arc::new(teams_client::MemoryStore::new());

    // The first run: a main session and a workspace tab, each with an id the agent chose.
    let (mut first, first_outbound) =
        app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    first.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut first);
    say(&mut first, "what was the last build?");
    bind_a_chat(&mut first);
    say(&mut first, "and the one before?");
    assert_eq!(session_requests(&first_outbound), [None, None], "both new");
    let saved = teams_client::CredentialStore::load(store.as_ref())
        .unwrap()
        .unwrap();
    let saved = String::from_utf8(saved).unwrap();
    assert!(
        saved.contains("scripted-1") && saved.contains("scripted-2"),
        "{saved}"
    );
    assert!(saved.contains("chat"), "{saved}");
    assert!(!saved.contains("last build"), "no text is kept: {saved}");

    // The next run: the main session is loaded at once; the agent replays what was said.
    let (mut next, outbound) = app_with_agent(
        crate::agent::scripted::ScriptedLink::new().with_history(earlier_exchange()),
        false,
    );
    next.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut next);
    assert_eq!(
        session_requests(&outbound),
        [Some("scripted-1".to_owned())],
        "only the main session is loaded at start"
    );
    assert_eq!(
        agent_rows(&next),
        [
            (RowKind::User, "what was the last build?".to_owned()),
            (RowKind::Tool, "Read Teams messages".to_owned()),
            (
                RowKind::Assistant,
                "The last build was **111.0**.".to_owned()
            ),
        ],
        "the briefing is not shown"
    );
    // The chat's assistant is there, unloaded, and loads when it is first shown.
    assert_eq!(
        next.bound_agent_conversations().len(),
        1,
        "the bound chat is remembered"
    );
    bind_a_chat(&mut next);
    assert_eq!(
        session_requests(&outbound),
        [Some("scripted-1".to_owned()), Some("scripted-2".to_owned())]
    );
    next.on_tick();
    assert_eq!(agent_rows(&next).len(), 3, "its history came back too");
    let screen = crate::ui::render_to_string(&mut next, 140, 40);
    assert!(
        screen.contains("111.0") && !screen.contains("**"),
        "the replayed turn is among the chat's messages, as Markdown: {screen}"
    );
    assert!(!screen.contains("vtteams-briefing"), "{screen}");

    // Restored sessions have had their briefing already, so a new prompt does not repeat it.
    next.editor.set_text("and before that?");
    next.submit_agent_prompt();
    let last_prompt = outbound
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|request| match request {
            crate::agent::Outbound::Prompt { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(last_prompt, "and before that?");
}

#[test]
fn opening_a_chat_that_had_an_assistant_brings_its_turns_back_without_a_key_press() {
    let store = Arc::new(teams_client::MemoryStore::new());
    let (mut first, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    first.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut first);
    let chat = bind_a_chat(&mut first);
    say(&mut first, "what was the last build?");

    let (mut next, _outbound) = app_with_agent(
        crate::agent::scripted::ScriptedLink::new().with_history(earlier_exchange()),
        false,
    );
    next.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut next);
    next.start();
    pump(&mut next, |app| app.chats.loaded() && app.me.is_some());
    // Opening the chat (the first one is open once the list loads) is what loads its assistant.
    next.select_chat(&chat);
    pump(&mut next, |app| {
        app.state().is_some_and(|state| state.loaded) && app.agent_on_here()
    });
    next.on_tick();
    let screen = crate::ui::render_to_string(&mut next, 140, 40);
    assert!(screen.contains("111.0"), "{screen}");
    assert!(
        !next.assistant_tab_active(),
        "still a message box: {screen}"
    );
}

#[test]
fn a_session_nobody_used_is_not_loaded_and_nobody_is_told_it_could_not_be() {
    let store = Arc::new(teams_client::MemoryStore::new());
    // A run in which nothing was said: the agent keeps nothing, and the tabs are just tabs.
    let (mut first, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    first.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut first);
    bind_a_chat(&mut first);

    // An agent that refuses every load, as the real one does for a session it never kept.
    let (mut next, outbound) = app_with_agent(
        crate::agent::scripted::ScriptedLink::new().with_load_failure(),
        false,
    );
    next.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut next);
    assert_eq!(
        session_requests(&outbound),
        [None],
        "nothing is asked for that the agent never had"
    );
    let status = next
        .status
        .as_ref()
        .map_or("", |(message, ..)| message.as_str());
    assert!(!status.contains("could not be loaded"), "{status}");
    assert!(next.agent_ready());

    // The chat's assistant is still there; showing it starts a new session, again without a word about a failure.
    assert_eq!(next.bound_agent_conversations().len(), 1);
    bind_a_chat(&mut next);
    next.on_tick();
    assert_eq!(session_requests(&outbound), [None, None]);
    let status = next
        .status
        .as_ref()
        .map_or("", |(message, ..)| message.as_str());
    assert!(!status.contains("could not be loaded"), "{status}");

    // Saying something makes a session worth loading, and it is recorded as used.
    say(&mut next, "hello");
    let saved = teams_client::CredentialStore::load(store.as_ref())
        .unwrap()
        .unwrap();
    let saved = String::from_utf8(saved).unwrap();
    assert!(saved.contains("\"used\":true"), "{saved}");
    assert!(
        saved.contains("\"used\":false"),
        "the other stays unused: {saved}"
    );
}

#[test]
fn a_session_the_agent_no_longer_has_is_replaced_by_a_new_one_and_the_person_is_told() {
    let store = Arc::new(teams_client::MemoryStore::new());
    let (mut first, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    first.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut first);
    // Used, so the agent kept it and a later run asks for it.
    say(&mut first, "hello");

    let (mut next, outbound) = app_with_agent(
        crate::agent::scripted::ScriptedLink::new().with_load_failure(),
        false,
    );
    next.set_assistant_state(store.clone(), "claude".into());
    next.start_agent();
    next.show_agent_tab();
    // The refusal comes first, then the replacement session opens: two rounds with the agent.
    for _ in 0..5 {
        next.on_tick();
    }
    assert!(next.agent_ready(), "the replacement session opened");
    assert_eq!(
        session_requests(&outbound),
        [Some("scripted-1".to_owned()), None],
        "the load was refused, so a new session was asked for"
    );
    assert!(agent_rows(&next).is_empty());
    assert!(
        next.status
            .as_ref()
            .map_or("", |(message, ..)| message.as_str())
            .contains("could not be loaded"),
        "{}",
        next.status
            .as_ref()
            .map_or("", |(message, ..)| message.as_str())
    );
    // The next prompt is the first of a new session, so it carries the briefing again.
    next.editor.set_text("hello");
    next.submit_agent_prompt();
    let prompt = outbound
        .lock()
        .unwrap()
        .iter()
        .find_map(|request| match request {
            crate::agent::Outbound::Prompt { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    assert!(prompt.contains("teams_read_messages"), "{prompt}");
    // And what is saved is the new session's id.
    let saved = teams_client::CredentialStore::load(store.as_ref())
        .unwrap()
        .unwrap();
    assert!(String::from_utf8(saved).unwrap().contains("scripted-1"));
}

#[test]
fn each_agent_profile_keeps_its_own_saved_sessions_and_stopping_forgets_only_its_own() {
    let store = Arc::new(teams_client::MemoryStore::new());
    let (mut first, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    first.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut first);
    say(&mut first, "what was the last build?");

    // Another agent does not get the first one's sessions, and does not take them away.
    let (mut other, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    other.set_assistant_state(store.clone(), "codex".into());
    ready_agent(&mut other);
    assert_eq!(
        session_requests(&outbound),
        [None],
        "a different agent's sessions are not its own"
    );

    // Going back to the first agent finds its session.
    let (mut back, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    back.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut back);
    assert_eq!(
        session_requests(&outbound),
        [Some("scripted-1".to_owned())],
        "the first agent's session is still there after another agent was used"
    );

    // Stopping the assistant ends that agent's conversations and leaves the other agent's.
    back.stop_agent();
    let saved = teams_client::CredentialStore::load(store.as_ref())
        .unwrap()
        .map(|bytes| String::from_utf8(bytes).unwrap())
        .unwrap_or_default();
    assert!(
        saved.contains("codex") && !saved.contains("claude"),
        "{saved}"
    );
    let (mut again, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    again.set_assistant_state(store.clone(), "claude".into());
    ready_agent(&mut again);
    assert_eq!(session_requests(&outbound), [None], "stopped, so fresh");
}
#[test]
fn the_first_prompt_of_a_session_carries_the_briefing_and_later_ones_do_not() {
    let (mut app, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    ready_agent(&mut app);
    app.show_agent_tab();
    app.editor.set_text("what was the last build?");
    app.submit_agent_prompt();
    for _ in 0..20 {
        if !app.agent_prompt_open() {
            break;
        }
        app.on_tick();
    }
    assert!(!app.agent_prompt_open(), "the first turn finished");
    app.editor.set_text("and the one before?");
    app.submit_agent_prompt();

    let prompts = outbound
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| match request {
            crate::agent::Outbound::Prompt { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[0].contains("teams_read_messages"), "{}", prompts[0]);
    assert!(
        prompts[0].ends_with("\n\nwhat was the last build?"),
        "{}",
        prompts[0]
    );
    assert_eq!(prompts[1], "and the one before?");

    let shown = app
        .agent_transcript()
        .unwrap()
        .rows()
        .iter()
        .filter(|row| row.kind == crate::agent::transcript::RowKind::User)
        .map(|row| row.text.clone())
        .collect::<Vec<_>>();
    assert_eq!(shown, ["what was the last build?", "and the one before?"]);
}

#[test]
fn assistant_enter_prompts_and_permission_returns_the_advertised_option() {
    let mut permission = crate::agent::scripted::allow_or_reject_permission("Read source?");
    permission.details = vec![
        "Kind: read".into(),
        "Location 1: /workspace/src/main.rs (line 7)".into(),
        "Input: {\"path\":\"src/main.rs\"}".into(),
    ];
    let (mut app, outbound) = app_with_agent(
        crate::agent::scripted::ScriptedLink::new().with_permission(permission),
        false,
    );
    ready_agent(&mut app);
    app.show_agent_tab();
    app.editor.set_text("inspect this");
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.editor.is_empty(), "accepted prompt clears the composer");
    assert!(app.agent_prompt_open());
    assert_eq!(
        app.agent_transcript()
            .unwrap()
            .rows()
            .iter()
            .filter(|row| row.kind == crate::agent::transcript::RowKind::User)
            .count(),
        1
    );
    let sends = app.sending;
    app.send();
    assert_eq!(
        app.sending, sends,
        "assistant input cannot dispatch a Teams send"
    );
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(message, _, _)| message.contains("prompt to the assistant"))
    );

    app.on_tick();
    assert!(matches!(app.overlay, Overlay::AgentPermission(_)));
    let screen = crate::ui::render_to_string(&mut app, 100, 40);
    assert!(
        screen.contains("Read source?") && screen.contains("Kind: read"),
        "{screen}"
    );
    assert!(
        screen.contains("/workspace/src/main.rs (line 7)") && screen.contains("[allow once]"),
        "{screen}"
    );
    let mut display = crate::output::Display::fixed(Vec::new(), 100, 40).unwrap();
    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();
    app.select_agent_permission(0);
    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();
    app.answer_agent_permission(false);
    assert!(outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Selected { option_id },
            ..
        } if option_id == "allow-once"
    )));
    app.on_tick();
    assert!(!app.agent_prompt_open());
    assert_eq!(
        app.agent_transcript()
            .unwrap()
            .rows()
            .iter()
            .filter(|row| row.kind == crate::agent::transcript::RowKind::User)
            .count(),
        1
    );
}

#[test]
fn assistant_permission_does_not_allow_incomplete_or_clipped_reviews_but_can_cancel() {
    for (reviewable, title, details, width, height) in [
        (
            false,
            "Run the requested operation?".to_owned(),
            vec!["Input: {\"path\":\"partial\"}".to_owned()],
            100,
            40,
        ),
        (
            true,
            "Run the requested operation? ".repeat(20),
            Vec::new(),
            32,
            8,
        ),
        (
            true,
            "Run the requested operation?".to_owned(),
            vec![format!("Location: {}", "workspace/path/".repeat(40))],
            32,
            8,
        ),
    ] {
        let mut permission = crate::agent::scripted::allow_or_reject_permission(title);
        permission.details = details;
        permission.reviewable = reviewable;
        let (mut app, outbound) = app_with_agent(
            crate::agent::scripted::ScriptedLink::new().with_permission(permission),
            false,
        );
        ready_agent(&mut app);
        app.show_agent_tab();
        app.editor.set_text("inspect this");
        app.submit_agent_prompt();
        app.on_tick();
        assert!(matches!(app.overlay, Overlay::AgentPermission(_)));
        let rendered = crate::ui::render_to_string(&mut app, width, height);
        assert!(rendered.contains("Blocked"), "{rendered}");
        let mut display = crate::output::Display::fixed(Vec::new(), width, height).unwrap();
        display
            .frame(&mut app, crate::output::CursorShape::Block)
            .unwrap();

        app.select_agent_permission(0);
        app.answer_agent_permission(false);
        assert!(
            !outbound.lock().unwrap().iter().any(|request| matches!(
                request,
                crate::agent::Outbound::Reply {
                    result: crate::agent::PermissionResult::Selected { .. },
                    ..
                }
            )),
            "an incomplete review must not return an allow choice"
        );
        assert!(matches!(app.overlay, Overlay::AgentPermission(_)));

        app.answer_agent_permission(true);
        assert!(outbound.lock().unwrap().iter().any(|request| matches!(
            request,
            crate::agent::Outbound::Reply {
                result: crate::agent::PermissionResult::Cancelled,
                ..
            }
        )));
    }
}

#[test]
fn assistant_permission_approval_requires_the_exact_request_from_the_last_frame() {
    let (mut app, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    let first = crate::agent::scripted::allow_or_reject_permission("First operation?");
    app.overlay = Overlay::AgentPermission(crate::agent::permit::PendingPermission::new(
        crate::agent::SessionId::new(1),
        crate::agent::RequestHandle::new(1, 1),
        first,
    ));
    let mut display = crate::output::Display::fixed(Vec::new(), 100, 40).unwrap();
    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();

    let replacement = crate::agent::scripted::allow_or_reject_permission("Replacement operation?");
    app.overlay = Overlay::AgentPermission(crate::agent::permit::PendingPermission::new(
        crate::agent::SessionId::new(1),
        crate::agent::RequestHandle::new(1, 2),
        replacement,
    ));
    app.select_agent_permission(0);
    app.answer_agent_permission(false);
    assert!(
        !outbound.lock().unwrap().iter().any(|request| matches!(
            request,
            crate::agent::Outbound::Reply {
                result: crate::agent::PermissionResult::Selected { option_id },
                ..
            } if option_id == "allow-once"
        )),
        "a replacement request cannot inherit approval from the previous frame"
    );
    assert!(matches!(app.overlay, Overlay::AgentPermission(_)));

    display.make_size_fail(true);
    assert!(
        display
            .frame(&mut app, crate::output::CursorShape::Block)
            .is_err(),
        "a failed frame cannot refresh the approval proof"
    );
    app.answer_agent_permission(false);
    assert!(!outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Selected { .. },
            ..
        }
    )));

    display.make_size_fail(false);
    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();
    app.answer_agent_permission(false);
    assert!(outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Selected { option_id },
            ..
        } if option_id == "allow-once"
    )));
}

#[test]
fn assistant_permission_keyboard_approval_requires_the_visible_selection() {
    let (mut app, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    app.overlay = Overlay::AgentPermission(crate::agent::permit::PendingPermission::new(
        crate::agent::SessionId::new(1),
        crate::agent::RequestHandle::new(1, 1),
        crate::agent::scripted::allow_or_reject_permission("Run this operation?"),
    ));
    let mut display = crate::output::Display::fixed(Vec::new(), 100, 40).unwrap();
    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();

    app.select_agent_permission(0);
    app.answer_agent_permission(false);
    assert!(
        !outbound.lock().unwrap().iter().any(|request| matches!(
            request,
            crate::agent::Outbound::Reply {
                result: crate::agent::PermissionResult::Selected { .. },
                ..
            }
        )),
        "keyboard confirmation cannot approve a selection that was never drawn"
    );
    assert!(matches!(app.overlay, Overlay::AgentPermission(_)));

    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();
    app.answer_agent_permission(false);
    assert!(outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Selected { option_id },
            ..
        } if option_id == "allow-once"
    )));
}

#[test]
fn assistant_permission_mouse_click_can_confirm_a_visible_option_directly() {
    let (mut app, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    app.overlay = Overlay::AgentPermission(crate::agent::permit::PendingPermission::new(
        crate::agent::SessionId::new(1),
        crate::agent::RequestHandle::new(1, 1),
        crate::agent::scripted::allow_or_reject_permission("Run this operation?"),
    ));
    let mut display = crate::output::Display::fixed(Vec::new(), 100, 40).unwrap();
    display
        .frame(&mut app, crate::output::CursorShape::Block)
        .unwrap();
    let allow = app
        .view
        .geometry
        .agent_permission_plan
        .as_ref()
        .unwrap()
        .options[0];
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: allow.x,
        row: allow.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Selected { option_id },
            ..
        } if option_id == "allow-once"
    )));
}

#[test]
fn escape_requests_cancellation_of_an_active_assistant_turn() {
    let (mut app, outbound) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    ready_agent(&mut app);
    app.show_agent_tab();
    app.editor.set_text("cancel this");
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    assert!(
        outbound
            .lock()
            .unwrap()
            .iter()
            .any(|request| matches!(request, crate::agent::Outbound::Cancel { .. }))
    );
    app.on_tick();
    assert!(!app.agent_prompt_open());
}

#[test]
fn escape_on_assistant_permission_returns_a_cancelled_outcome() {
    let permission = crate::agent::scripted::allow_or_reject_permission("Run action?");
    let (mut app, outbound) = app_with_agent(
        crate::agent::scripted::ScriptedLink::new().with_permission(permission),
        false,
    );
    ready_agent(&mut app);
    app.show_agent_tab();
    app.editor.set_text("inspect this");
    app.submit_agent_prompt();
    app.on_tick();
    assert!(matches!(app.overlay, Overlay::AgentPermission(_)));
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    assert!(outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Cancelled,
            ..
        }
    )));
    app.on_tick();
    assert!(!app.agent_prompt_open());
}

fn permission_with_three_options() -> crate::agent::PermissionRequest {
    crate::agent::PermissionRequest {
        title: "Run action?".into(),
        details: Vec::new(),
        reviewable: true,
        options: vec![
            crate::agent::PermissionOption {
                id: "visible-allow".into(),
                name: "Allow once".into(),
                kind: crate::agent::PermissionOptionKind::AllowOnce,
            },
            crate::agent::PermissionOption {
                id: "visible-reject".into(),
                name: "Reject once".into(),
                kind: crate::agent::PermissionOptionKind::RejectOnce,
            },
            crate::agent::PermissionOption {
                id: "hidden-allow".into(),
                name: "Allow always".into(),
                kind: crate::agent::PermissionOptionKind::AllowAlways,
            },
        ],
    }
}

fn permission_app() -> (App, Arc<std::sync::Mutex<Vec<crate::agent::Outbound>>>) {
    let (mut app, outbound) = app_with_agent(
        crate::agent::scripted::ScriptedLink::new()
            .with_permission(permission_with_three_options()),
        false,
    );
    ready_agent(&mut app);
    app.editor.set_text("inspect this");
    app.submit_agent_prompt();
    app.on_tick();
    assert!(matches!(app.overlay, Overlay::AgentPermission(_)));
    (app, outbound)
}

#[test]
fn clicking_cancel_on_a_short_permission_dialog_cancels() {
    let (mut app, outbound) = permission_app();
    crate::ui::render_to_string(&mut app, 40, 6);
    let plan = app
        .view
        .geometry
        .agent_permission_plan
        .clone()
        .expect("permission plan was prepared");
    assert_eq!(plan.options.len(), 2);
    assert_eq!(plan.cancel.y, plan.options[1].bottom());
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: plan.cancel.x,
        row: plan.cancel.y,
        modifiers: KeyModifiers::NONE,
    });

    assert!(outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Cancelled,
            ..
        }
    )));
    assert!(!outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Selected { .. },
            ..
        }
    )));
}

#[test]
fn permission_keyboard_cannot_answer_with_an_invisible_option() {
    let (mut app, outbound) = permission_app();
    crate::ui::render_to_string(&mut app, 40, 6);
    assert_eq!(
        app.view
            .geometry
            .agent_permission_plan
            .as_ref()
            .unwrap()
            .options
            .len(),
        2
    );

    app.on_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        !outbound.lock().unwrap().iter().any(|request| matches!(
            request,
            crate::agent::Outbound::Reply {
                result: crate::agent::PermissionResult::Selected { option_id },
                ..
            } if option_id == "hidden-allow"
        )),
        "the hidden option must not be returned"
    );

    app.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Selected { option_id },
            ..
        } if option_id == "visible-reject"
    )));
    assert!(!outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Selected { option_id },
            ..
        } if option_id == "hidden-allow"
    )));
}

#[test]
fn a_tiny_permission_dialog_cannot_answer_a_hidden_option_but_can_cancel() {
    let (mut app, outbound) = permission_app();
    crate::ui::render_to_string(&mut app, 40, 3);
    assert!(
        app.view
            .geometry
            .agent_permission_plan
            .as_ref()
            .unwrap()
            .options
            .is_empty()
    );

    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        !outbound.lock().unwrap().iter().any(|request| matches!(
            request,
            crate::agent::Outbound::Reply {
                result: crate::agent::PermissionResult::Selected { .. },
                ..
            }
        )),
        "an option cannot be approved when none is visible"
    );

    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(outbound.lock().unwrap().iter().any(|request| matches!(
        request,
        crate::agent::Outbound::Reply {
            result: crate::agent::PermissionResult::Cancelled,
            ..
        }
    )));
}

#[test]
fn switching_assistant_tabs_preserves_the_teams_draft_and_assistant_composer() {
    let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    app.current = Some("teams-chat-one".into());
    let chat = app.current.clone();
    app.editor.set_text("Teams draft");
    // Text in the box goes with it into the prompt, and a later empty box gets back what was parked.
    app.show_agent_tab();
    assert_eq!(app.editor.text(), "Teams draft");
    app.editor.set_text("assistant draft");
    app.show_teams_tab();
    assert!(app.editor.is_empty(), "the message moved into the prompt");
    app.show_agent_tab();
    assert_eq!(
        app.editor.text(),
        "assistant draft",
        "an empty box gets the waiting prompt back"
    );
    app.show_teams_tab();
    assert!(app.editor.is_empty());
    assert_eq!(
        chat.as_ref()
            .and_then(|chat| app.boxes.get(chat))
            .map(|state| state.text.as_str()),
        None,
        "the active Teams box is loaded out of boxes"
    );
    assert!(
        app.drafts.is_empty(),
        "the assistant path does not use drafts"
    );
}

#[test]
fn selecting_a_chat_on_the_assistant_tab_does_not_overwrite_its_composer() {
    let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    app.current = Some("teams-chat-one".into());
    app.editor.set_text("Teams draft");
    app.show_agent_tab();
    app.editor.set_text("assistant draft");
    app.select_chat("teams-chat-two");

    // Another chat has no prompt: the box is a message again, and the prompt is kept where it was.
    assert!(!app.assistant_tab_active());
    assert!(app.editor.is_empty(), "the new chat has no parked draft");
    assert_eq!(app.agent.as_ref().unwrap().composer, "assistant draft");
    assert!(
        !app.boxes.contains_key("teams-chat-one"),
        "the draft went into the prompt and left nothing behind"
    );
    assert!(
        app.drafts.is_empty(),
        "the assistant path does not use drafts"
    );
}

#[test]
fn the_turns_of_a_bound_chat_are_shown_among_its_messages_and_set_apart() {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let bound_chat = app.chats.items()[0].id.clone();
    app.select_chat(&bound_chat);
    app.show_bound_agent_tab();
    pump(&mut app, |app| {
        app.agent_ready()
            && app
                .states
                .get(&bound_chat)
                .is_some_and(|state| state.loaded)
    });
    say(&mut app, "what was the last build?");

    // Back on the chat itself, the exchange is there after the messages that were already in it.
    app.show_teams_tab();
    app.select_chat(&bound_chat);
    let screen = crate::ui::render_to_string(&mut app, 140, 60);
    let lines: Vec<&str> = screen.lines().collect();
    let prompt = lines
        .iter()
        .position(|line| line.contains("what was the last build?"))
        .unwrap_or_else(|| panic!("the prompt is in the chat: {screen}"));
    assert!(lines[prompt].contains("Prompt"), "{}", lines[prompt]);
    assert!(
        lines[prompt].contains('┆'),
        "set apart by its own bar: {}",
        lines[prompt]
    );
    let transcript = &app.states[&bound_chat].transcript;
    assert!(
        transcript.starts.len() == app.states[&bound_chat].messages().len(),
        "only messages are indexed"
    );

    // A chat nobody bound shows nothing of it.
    let other = app.chats.items()[1].id.clone();
    app.select_chat(&other);
    let screen = crate::ui::render_to_string(&mut app, 140, 60);
    assert!(!screen.contains("what was the last build?"), "{screen}");
}
#[test]
fn the_prompt_and_the_message_are_two_boxes_and_another_chat_gets_a_message_again() {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let bound_chat = app
        .chats
        .items()
        .iter()
        .find(|chat| app.is_unread(chat))
        .expect("demo has an unread chat")
        .id
        .clone();
    let other_chat = app
        .chats
        .items()
        .iter()
        .find(|chat| chat.id != bound_chat)
        .unwrap()
        .id
        .clone();
    app.show_teams_tab();
    app.select_chat(&bound_chat);
    app.editor.set_text("typed before deciding");

    // The box becomes a prompt, and what was typed in it goes along: nothing is discarded.
    app.agent_on();
    assert!(app.assistant_tab_active() && app.agent_on_here());
    pump(&mut app, |app| {
        app.agent_ready()
            && app
                .states
                .get(&bound_chat)
                .is_some_and(|state| state.loaded)
    });
    assert_eq!(app.editor.text(), "typed before deciding");
    app.editor.set_text("a prompt in progress");
    // And back: the text stays whichever way the box is turned, in both directions.
    app.toggle_prompt_mode();
    assert!(!app.assistant_tab_active());
    assert_eq!(app.editor.text(), "a prompt in progress");
    app.toggle_prompt_mode();
    assert!(app.assistant_tab_active());
    assert_eq!(app.editor.text(), "a prompt in progress");

    // Another chat has no assistant: the box is a message again. The prompt is kept for this chat, not carried into
    // another one, and nothing was left behind as a message draft.
    app.select_chat(&other_chat);
    assert!(!app.assistant_tab_active());
    assert!(!app.agent_on_here());
    assert!(app.editor.is_empty());
    assert!(!app.boxes.contains_key(&bound_chat));
    let old_fetch = Instant::now() - Duration::from_secs(600);
    app.states
        .get_mut(&bound_chat)
        .unwrap()
        .sched
        .set_last(old_fetch);
    app.on_tick();
    assert_eq!(app.current.as_deref(), Some(other_chat.as_str()));
    assert!(
        app.states[&bound_chat].sched.last() > old_fetch,
        "a chat with an assistant is quietly polled while another is open"
    );

    // Back in the chat with an empty box, Ctrl-G brings the prompt that was waiting back.
    app.select_chat(&bound_chat);
    assert!(app.editor.is_empty());
    app.toggle_prompt_mode();
    assert_eq!(app.editor.text(), "a prompt in progress");
    app.shutdown_agent(Duration::from_millis(50));
}

#[test]
fn a_chat_with_an_assistant_that_is_not_open_is_read_when_the_list_has_news_and_otherwise_rarely() {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let bound = app
        .chats
        .items()
        .iter()
        .find(|chat| app.is_unread(chat))
        .expect("demo has an unread chat")
        .id
        .clone();
    let other = app
        .chats
        .items()
        .iter()
        .find(|chat| chat.id != bound)
        .unwrap()
        .id
        .clone();
    app.show_teams_tab();
    app.select_chat(&bound);
    app.agent_on();
    pump(&mut app, |app| {
        app.states
            .get(&bound)
            .is_some_and(|state| state.loaded && !state.is_fetching())
    });
    app.select_chat(&other);
    let held = app.states[&bound]
        .messages()
        .iter()
        .map(|message| message.created)
        .max()
        .expect("the chat was read");
    // What the chat list says is the newest message of the chat with the assistant.
    let say_newest = |app: &mut App, at: chrono::DateTime<chrono::Utc>| {
        let mut chats = app.chats.items().to_vec();
        for chat in chats.iter_mut().filter(|chat| chat.id == bound) {
            chat.preview.as_mut().expect("a newest message").created = at;
        }
        app.chats.receive(chats);
    };
    let read_a_minute_ago = |app: &mut App| {
        let then = Instant::now() - Duration::from_secs(60);
        app.states.get_mut(&bound).unwrap().sched.set_last(then);
        then
    };

    // Nothing newer in the list: a minute is not long enough to read it again, though an open chat would be.
    say_newest(&mut app, held);
    let then = read_a_minute_ago(&mut app);
    app.on_tick();
    assert_eq!(app.current.as_deref(), Some(other.as_str()));
    assert_eq!(app.states[&bound].sched.last(), then, "not read: no news");

    // The list has a newer message: it is read at once.
    say_newest(&mut app, held + chrono::Duration::minutes(1));
    let then = read_a_minute_ago(&mut app);
    app.on_tick();
    assert!(
        app.states[&bound].sched.last() > then,
        "read: the list has news"
    );

    // And with no news for a long time, still now and then, which is how an edit or a deletion is found.
    say_newest(&mut app, held);
    let then = Instant::now() - cadence::BACKGROUND_FLOOR - Duration::from_secs(1);
    app.states.get_mut(&bound).unwrap().sched.set_last(then);
    app.on_tick();
    assert!(app.states[&bound].sched.last() > then, "read: the floor");
}

#[test]
fn off_hides_the_assistant_and_keeps_it_and_only_unbind_removes_it() {
    let (mut app, _) = app_with_agent(crate::agent::scripted::ScriptedLink::new(), false);
    ready_agent(&mut app);
    let chat = bind_a_chat(&mut app);
    say(&mut app, "what was the last build?");
    let shown = |app: &mut App| {
        app.show_teams_tab();
        crate::ui::render_to_string(app, 140, 60).contains("what was the last build?")
    };
    assert!(shown(&mut app));

    // Off: nothing of it is shown and the box is a message, but its conversation is kept.
    app.agent_off();
    assert!(!app.assistant_tab_active());
    assert!(!app.agent_on_here());
    assert!(!shown(&mut app));
    assert_eq!(app.bound_agent_conversations(), std::slice::from_ref(&chat));
    // On again: the same conversation is back, and nothing was lost.
    app.agent_on();
    assert!(app.agent_on_here());
    assert!(shown(&mut app));

    // Unbinding is the one thing that removes it.
    app.agent_unbind();
    assert!(!app.agent_on_here());
    assert!(app.bound_agent_conversations().is_empty());
    assert!(!shown(&mut app));
}
#[test]
fn an_additional_bound_session_routes_confirmed_writes_and_replacement_cancels_its_pending_write() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    app.show_bound_agent_tab();
    let session = app.active_agent_session_id().unwrap();
    app.on_tick();
    assert!(app.agent_ready());

    let prepared = prepared_agent_send(&app, "demo-platform", "write from a bound session");
    let (response, result) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, prepared, response);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    let _ = age_agent_write_modal(&mut app);
    crate::ui::render_to_string(&mut app, 100, 30);
    let write = age_agent_write_modal(&mut app);
    app.confirm_agent_write(write, true);
    app.on_tick();
    assert!(!mcp_tool_result_is_error(result.try_recv().unwrap()));
    assert_eq!(sent.lock().unwrap().len(), 1);

    let pending = prepared_agent_send(&app, "demo-platform", "cancel when replaced");
    let (response, cancelled) = std::sync::mpsc::sync_channel(1);
    app.queue_agent_write(session, pending, response);
    assert!(matches!(app.overlay, Overlay::AgentWrite(_)));
    let cwd = if cfg!(windows) {
        std::path::PathBuf::from("C:/agent-write-extra-replacement")
    } else {
        std::path::PathBuf::from("/agent-write-extra-replacement")
    };
    app.set_agent_link(
        Box::new(crate::agent::scripted::ScriptedLink::new()),
        crate::agent::Launch {
            program: cwd.join("agent"),
            args: Vec::new(),
            cwd: cwd.clone(),
        },
        cwd,
        None,
    );
    assert!(mcp_tool_result_is_error(cancelled.try_recv().unwrap()));
    assert!(matches!(app.overlay, Overlay::None));
    assert_eq!(sent.lock().unwrap().len(), 1);
    app.shutdown_agent(Duration::from_millis(50));
}

#[test]
fn subject_commands_on_an_assistant_tab_update_the_parked_channel_box() {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    app.show_teams_tab();
    app.show_tab(crate::view::Tab::Teams);
    pump(&mut app, |app| app.teams.loaded());
    app.open_channel("demo-chan-releases", false);
    pump(&mut app, |app| {
        app.state().is_some_and(|state| state.loaded)
    });
    app.show_bound_agent_tab();
    pump(&mut app, |app| app.agent_ready());
    app.editor.set_text("an assistant prompt, not a post");

    app.run_command(":subject 4.4 launch");
    assert_eq!(
        app.boxes["demo-chan-releases"].subject.as_deref(),
        Some("4.4 launch")
    );
    assert_eq!(app.editor.text(), "an assistant prompt, not a post");
    assert_eq!(app.subject, None, "the live subject is not the Teams box");
    assert_eq!(
        app.pending_subject(),
        None,
        "the pill is not shown on the agent"
    );
    app.run_command(":subject");
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(message, _, _)| message.contains("4.4 launch"))
    );
    app.run_command(":subject -");
    assert!(
        !app.boxes.contains_key("demo-chan-releases"),
        "clearing the only parked box state removes its empty entry"
    );
    assert_eq!(app.editor.text(), "an assistant prompt, not a post");
    app.run_command(":subject Quarterly update");
    app.show_teams_tab();
    assert_eq!(app.editor.text(), "");
    assert_eq!(app.pending_subject(), Some("Quarterly update"));
    app.shutdown_agent(Duration::from_millis(50));
}

#[test]
fn assistant_tabs_preserve_parked_edits_and_replies_and_route_the_delayed_edit_result() {
    let (mut app, sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let chat_id = app.chats.items()[0].id.clone();
    app.show_teams_tab();
    app.select_chat(&chat_id);
    pump(&mut app, |app| {
        app.state().is_some_and(|state| state.loaded)
    });

    app.editor.set_text("original message");
    app.send();
    pump(&mut app, |app| app.sending == 0);
    app.editor.set_text("draft to keep");
    select_last_message(&mut app);
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    assert!(app.is_editing());
    app.editor.set_text("edited copy");
    app.finish_edit();
    assert!(
        app.is_editing(),
        "the edit stays active while its result is pending"
    );

    app.show_agent_tab();
    app.editor.set_text("assistant prompt");
    assert!(app.boxes[&chat_id].editing.is_some());
    app.on_tick();
    assert_eq!(app.editor.text(), "assistant prompt");
    assert!(app.boxes[&chat_id].editing.is_none());
    assert_eq!(app.boxes[&chat_id].text, "draft to keep");

    app.show_teams_tab();
    assert_eq!(app.editor.text(), "draft to keep");
    assert!(!app.is_editing());
    assert!(last_message(&app).body.contains("edited copy"));

    select_last_message(&mut app);
    app.reply_to_selected();
    let reply_target = app.reply_target_id().unwrap().to_owned();
    app.editor.set_text("reply draft");
    app.show_agent_tab();
    assert_eq!(
        app.editor.text(),
        "reply draft",
        "it goes with the person into the prompt"
    );
    assert_eq!(
        app.boxes[&chat_id].text, "",
        "and does not stay behind as a second copy"
    );
    assert_eq!(
        app.boxes[&chat_id]
            .replying
            .as_ref()
            .map(|reply| reply.target.id.as_str()),
        Some(reply_target.as_str())
    );
    app.editor.set_text("assistant prompt remains");

    let other_chat = app
        .chats
        .items()
        .iter()
        .find(|chat| chat.id != chat_id)
        .unwrap()
        .id
        .clone();
    app.select_chat(&other_chat);
    assert!(
        !app.assistant_tab_active(),
        "another chat gets a message box"
    );
    assert!(app.editor.is_empty());
    app.select_chat(&chat_id);
    assert!(
        app.editor.is_empty(),
        "the reply's text went into the prompt; the reply itself waits"
    );
    assert!(app.is_replying());
    assert_eq!(app.reply_target_id(), Some(reply_target.as_str()));

    app.show_agent_tab();
    app.editor.set_text("not a Teams message");
    let sent_before = sent.lock().unwrap().len();
    app.send();
    assert_eq!(app.editor.text(), "not a Teams message");
    assert_eq!(sent.lock().unwrap().len(), sent_before);
    app.shutdown_agent(Duration::from_millis(50));
}

#[test]
fn the_assistants_prompts_and_replies_can_be_selected_copied_and_a_prompt_put_back_but_not_replied_to()
 {
    let (mut app, _) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let chat = app.chats.items()[0].id.clone();
    app.show_teams_tab();
    app.select_chat(&chat);
    pump(&mut app, |app| {
        app.state().is_some_and(|state| state.loaded)
    });
    app.agent_on();
    pump(&mut app, |app| app.agent_ready());
    say(&mut app, "what was the last build?");
    app.show_teams_tab();
    crate::ui::render_to_string(&mut app, 140, 60);
    app.focus = Focus::Messages;

    // From the end, going up: the reply, then the prompt, then the messages that came before.
    app.goto_msg(true);
    let selected = |app: &App| app.state().unwrap().selected_item().cloned();
    let reply = selected(&app).expect("the last place is the assistant's reply");
    assert!(!reply.prompt, "{reply:?}");
    app.move_msg(-1);
    let prompt = selected(&app).expect("then its prompt");
    assert!(
        prompt.prompt && prompt.text == "what was the last build?",
        "{prompt:?}"
    );
    assert!(prompt.end < reply.start);
    app.move_msg(-1);
    assert!(
        selected(&app).is_none(),
        "then the last message of the chat"
    );
    assert!(app.selected_msg().is_some());
    app.move_msg(1);
    assert_eq!(selected(&app), Some(prompt.clone()), "and back down again");

    // Copying gives what it said; a message action does not apply to it.
    app.yank_selected();
    assert_eq!(app.last_yank.as_deref(), Some("what was the last build?"));
    assert!(app.selected_msg().is_none());
    app.reply_to_selected();
    assert!(!app.is_replying());
    app.move_msg(1);
    app.edit_selected();
    let status = app.status.as_ref().map_or("", |(text, ..)| text.as_str());
    assert!(status.contains("cannot be edited"), "{status}");

    // A prompt goes back in the prompt box to be changed and sent again.
    app.move_msg(-1);
    assert!(selected(&app).is_some_and(|item| item.prompt));
    app.edit_selected();
    assert!(app.assistant_tab_active(), "the box is a prompt");
    assert_eq!(app.editor.text(), "what was the last build?");
    assert_eq!(app.focus, Focus::Editor);
    app.shutdown_agent(Duration::from_millis(50));
}

#[test]
fn editing_or_replying_to_a_sent_message_always_makes_the_box_a_message_never_a_prompt() {
    let (mut app, _sent) = agent_write_app(crate::settings::AssistantConfirm::Always, false);
    let chat_id = app.chats.items()[0].id.clone();
    app.show_teams_tab();
    app.select_chat(&chat_id);
    pump(&mut app, |app| {
        app.state().is_some_and(|state| state.loaded)
    });
    app.editor.set_text("original message");
    app.send();
    pump(&mut app, |app| app.sending == 0);

    // In a chat being prompted, F4 on the sent message turns the box into an edit of it, a message.
    app.agent_on();
    pump(&mut app, |app| app.agent_ready());
    assert!(app.assistant_tab_active());
    select_last_message(&mut app);
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    assert!(!app.assistant_tab_active(), "an edit is never a prompt");
    assert!(app.is_editing());
    app.editor.set_text("edited copy");
    // Ctrl-S sends from any box: here it must save the edit, and the assistant must hear nothing.
    press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let session = app.bound_session_of(&chat_id).unwrap();
    assert!(
        app.agent.as_ref().unwrap().additional_sessions[&session]
            .transcript
            .rows()
            .is_empty(),
        "nothing went to the assistant"
    );
    pump(&mut app, |app| !app.is_editing());
    assert!(last_message(&app).body.contains("edited copy"));

    // The same for a reply.
    app.agent_on();
    assert!(app.assistant_tab_active());
    select_last_message(&mut app);
    app.reply_to_selected();
    assert!(!app.assistant_tab_active(), "a reply is never a prompt");
    assert!(app.is_replying());
    app.shutdown_agent(Duration::from_millis(50));
}

#[test]
fn delayed_refused_send_restores_the_parked_teams_box_not_the_agent_composer() {
    let (mut app, sent) =
        agent_write_app_with_send_failure(crate::settings::AssistantConfirm::Always, Some(403));
    let chat_id = app.chats.items()[0].id.clone();
    app.show_teams_tab();
    app.select_chat(&chat_id);
    app.editor.set_text("restore this refused message");
    app.send();
    assert_eq!(app.sending, 1);

    app.show_agent_tab();
    app.editor.set_text("keep this assistant prompt");
    app.send();
    assert_eq!(sent.lock().unwrap().len(), 1);
    app.on_tick();

    assert_eq!(app.sending, 0);
    assert_eq!(app.editor.text(), "keep this assistant prompt");
    assert_eq!(app.boxes[&chat_id].text, "restore this refused message");
    assert!(
        app.states[&chat_id]
            .messages()
            .iter()
            .all(|message| !message.id.starts_with("local-")),
        "a refused send is removed from the transcript when its parked box can receive it"
    );
    app.shutdown_agent(Duration::from_millis(50));
}

/// Tick until `until` holds. Background work runs on the calling thread in tests, so a handful of ticks is enough
/// and nothing waits for the clock.
fn pump(app: &mut App, until: impl Fn(&App) -> bool) {
    for _ in 0..50 {
        app.on_tick();
        if until(app) {
            return;
        }
    }
    panic!("condition not reached");
}

fn app() -> App {
    app_with(Arc::new(DemoBackend::instant()))
}

/// An app together with its stand-in clipboard and opener, which the test can read and fill.
fn app_and_fakes() -> (App, Fakes) {
    let (mut app, fakes) = App::for_test(Arc::new(DemoBackend::instant()));
    // Most of these tests exercise the vim keys; the standard keymap has its own (`standard_app`).
    app.set_keymap(Keymap::Vim);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    (app, fakes)
}

fn msg(id: &str, mins: i64) -> Msg {
    let t = Utc::now() - chrono::Duration::minutes(mins);
    Msg {
        root_id: None,
        id: id.into(),
        created: t,
        modified: t,
        edited: None,
        from_id: Some("u".into()),
        from_name: "U".into(),
        system: false,
        deleted: false,
        html: true,
        body: id.into(),
        subject: None,
        attachments: vec![],
        reactions: vec![],
        mentions: vec![],
        delivery: Delivery::Sent,
    }
}

#[test]
fn merge_upserts_sorts_and_keeps_local_messages_last() {
    let mut v = vec![msg("b", 5), msg("local-1", 0)];
    let fresh = merge_messages(&mut v, vec![msg("a", 10), msg("b", 5), msg("c", 1)], "me").fresh;
    assert_eq!(fresh, 2);
    assert_eq!(
        v.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["a", "b", "c", "local-1"]
    );
}

#[test]
fn loads_chats_and_selects_the_newest() {
    let app = app();
    assert!(!app.chats.items().is_empty());
    assert_eq!(
        app.current.as_deref(),
        Some(app.chats.items()[0].id.as_str())
    );
}

#[test]
fn navigation_moves_between_chats_and_panes() {
    let mut app = app();
    let first = app.current.clone();
    app.on_key(key('j'));
    assert_ne!(app.current, first);
    app.on_key(key('k'));
    assert_eq!(app.current, first);
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.focus, Focus::Messages);
    app.on_key(key('h'));
    assert_eq!(app.focus, Focus::Chats);
}

#[test]
fn images_drawn_as_art_are_click_targets() {
    let mut app = app();
    let ada = app
        .chats
        .items()
        .iter()
        .find(|c| c.id == "demo-ada")
        .map(|c| c.id.clone())
        .expect("demo chat with an image");
    app.select_chat(&ada);
    // Draw until the demo image has arrived and been laid out.
    for _ in 0..50 {
        crate::ui::render_to_string(&mut app, 120, 40);
        app.on_tick();
        let arrived = app
            .images
            .store()
            .map
            .values()
            .any(|s| matches!(s, ImgState::Ready(_)));
        if arrived
            && app
                .state()
                .is_some_and(|s| !s.transcript.image_rows.is_empty())
        {
            break;
        }
    }
    crate::ui::render_to_string(&mut app, 120, 40);
    let st = app.state().unwrap();
    let (rows, url) = st.transcript.image_rows[0].clone();
    assert_eq!(url, "https://demo.invalid/plasma/1");
    assert!(rows.len() > 1, "art spans several rows");
    let screen_row = |line: usize| app.view.geometry.transcript.y + (line - st.scroll) as u16;
    assert_eq!(
        app.image_at(screen_row(rows.start)).as_deref(),
        Some(url.as_str())
    );
    assert_eq!(
        app.image_at(screen_row(rows.end - 1)).as_deref(),
        Some(url.as_str())
    );
    // The row above the art belongs to the message text, not the image.
    if rows.start > st.scroll {
        assert_eq!(app.image_at(screen_row(rows.start - 1)), None);
    }
    // Wheel events over the transcript are handled without opening anything.
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: app.view.geometry.transcript.x,
        row: app.view.geometry.transcript.y,
        modifiers: KeyModifiers::NONE,
    };
    app.on_mouse(wheel);
}

fn wheel(app: &mut App, kind: MouseEventKind, area: ratatui::layout::Rect) {
    app.on_mouse(MouseEvent {
        kind,
        column: area.x + 2,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    });
}

#[test]
fn the_wheel_scrolls_the_chat_list_without_opening_another_chat_until_the_selection_moves() {
    let (mut app, _) = app_and_fakes();
    // A short screen, so the list is longer than it.
    crate::ui::render_to_string(&mut app, 120, 14);
    let open = app.current.clone();
    let list = app.view.geometry.list_body;
    let top = app.view.list_offset;
    for _ in 0..3 {
        wheel(&mut app, MouseEventKind::ScrollDown, list);
        crate::ui::render_to_string(&mut app, 120, 14);
    }
    assert_eq!(app.current, open, "no other chat was opened");
    let open_at = app
        .visible_chats()
        .iter()
        .position(|&i| Some(&app.chats.items()[i].id) == open.as_ref())
        .unwrap();
    assert!(
        app.view.list_offset > open_at.max(top),
        "the list scrolled past the open chat, which it would otherwise keep on screen: {top} -> {}, open at {open_at}",
        app.view.list_offset
    );
    let scrolled = app.view.list_offset;
    // Frames go by and polls come in: it stays where it was put.
    for _ in 0..3 {
        app.on_tick();
        crate::ui::render_to_string(&mut app, 120, 14);
    }
    assert_eq!(app.view.list_offset, scrolled);
    wheel(&mut app, MouseEventKind::ScrollUp, list);
    crate::ui::render_to_string(&mut app, 120, 14);
    assert_eq!(app.view.list_offset, scrolled - 1, "and back up");
    // Choosing a chat with the keys shows it again.
    app.focus = Focus::Chats;
    app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    crate::ui::render_to_string(&mut app, 120, 14);
    assert_ne!(app.current, open);
    let vis = app.visible_chats();
    let at = vis
        .iter()
        .position(|&i| Some(&app.chats.items()[i].id) == app.current.as_ref())
        .unwrap();
    assert!(
        at >= app.view.list_offset,
        "the newly selected chat is on screen: {at} vs {}",
        app.view.list_offset
    );
}

#[test]
fn the_wheel_scrolls_the_conversation_and_leaves_the_selected_message_alone() {
    let (mut app, _) = app_and_fakes();
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    crate::ui::render_to_string(&mut app, 120, 20);
    let transcript = app.view.geometry.transcript;
    let (scroll, sel) = {
        let st = app.state().unwrap();
        (st.scroll, st.sel)
    };
    assert!(scroll > 0, "the conversation is longer than the screen");
    // An earlier message is the selected one (the layout itself follows when the last one is).
    app.state_mut().unwrap().sel = sel.saturating_sub(1);
    let sel = sel.saturating_sub(1);
    wheel(&mut app, MouseEventKind::ScrollUp, transcript);
    crate::ui::render_to_string(&mut app, 120, 20);
    let st = app.state().unwrap();
    assert!(st.scroll < scroll, "the view moved up");
    assert_eq!(st.sel, sel, "the selected message did not change");
    assert!(!st.follow);
    // Back to the bottom: following new messages again.
    for _ in 0..20 {
        wheel(&mut app, MouseEventKind::ScrollDown, transcript);
    }
    crate::ui::render_to_string(&mut app, 120, 20);
    let st = app.state().unwrap();
    assert!(st.follow);
    assert_eq!(st.sel, sel);
}

#[test]
fn a_reply_is_joined_to_the_message_it_answers_by_a_line_down_to_the_message_box() {
    let (mut app, _) = app_and_fakes();
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    crate::ui::render_to_string(&mut app, 120, 40);
    // Reply to the message two before the last.
    let target = app.state().unwrap().messages().len() - 3;
    app.state_mut().unwrap().sel = target;
    app.reply_to_selected();
    assert!(app.is_replying());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    let draw = |app: &mut App, terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>| {
        terminal
            .draw(|f| crate::ui::render(f, app))
            .unwrap()
            .buffer
            .clone()
    };
    let buffer = draw(&mut app, &mut terminal);

    let (t, editor) = (app.view.geometry.transcript, app.view.geometry.editor);
    let (x, right) = (t.x + 1, t.right() - 1);
    let st = app.state().unwrap();
    let first = t.y + (st.transcript.starts[target] - st.scroll) as u16;
    // The row above the message is its top edge.
    let top = first - 1;
    let edge: String = (x..=right)
        .map(|c| buffer[(c, top)].symbol().to_string())
        .collect();
    assert!(
        edge.starts_with('╭')
            && edge.ends_with('╮')
            && edge.chars().filter(|&c| c == '─').count() == edge.chars().count() - 2,
        "a top edge over the message: {edge:?}"
    );
    let column = |side: u16| -> Vec<String> {
        (first..=editor.y)
            .map(|y| buffer[(side, y)].symbol().to_string())
            .collect()
    };
    let left_side = column(x);
    assert_eq!(
        left_side.last().unwrap(),
        "┴",
        "joined to the box's top border: {left_side:?}"
    );
    assert!(
        left_side[..left_side.len() - 1]
            .iter()
            .all(|s| ["│", "┼", "├"].contains(&s.as_str())),
        "the left side goes all the way down: {left_side:?}"
    );
    // The blank row after the message closes the frame under it, and the right side ends there.
    let under = t.y + (st.transcript.ends[target] + 1 - st.scroll) as u16;
    let edge: String = (x..=right)
        .map(|c| buffer[(c, under)].symbol().to_string())
        .collect();
    assert!(
        edge.starts_with('├')
            && edge.ends_with('╯')
            && edge[3..edge.len() - 3].chars().all(|c| c == '─'),
        "an edge under the message: {edge:?}"
    );
    let right_side = column(right);
    let at_under = usize::from(under - first);
    assert!(
        right_side[..at_under].iter().all(|s| s == "│"),
        "the right side runs along the message: {right_side:?}"
    );
    assert!(
        right_side[at_under + 1..]
            .iter()
            .all(|s| !["│", "┼", "┴"].contains(&s.as_str())),
        "and no further: {right_side:?}"
    );
    let border = buffer[(editor.x, editor.y)].fg;
    assert!(
        (top..=editor.y).all(|y| buffer[(x, y)].fg == border)
            && (top..=under).all(|y| buffer[(right, y)].fg == border),
        "in the box's border colour"
    );
    assert!(
        (t.y..top).all(|y| buffer[(x, y)].symbol() == " " || buffer[(x, y)].symbol() == "─"),
        "nothing above the message"
    );
    // Answering the first message, scrolled so that it is above the screen: the line comes in from the top.
    app.cancel_reply();
    app.state_mut().unwrap().sel = 0;
    app.reply_to_selected();
    let past = app.state().unwrap().transcript.ends[0] + 1;
    app.state_mut().unwrap().scroll = past;
    app.state_mut().unwrap().follow = false;
    draw(&mut app, &mut terminal);
    assert!(
        app.state().unwrap().scroll >= past,
        "the first message is off the screen"
    );
    let buffer = draw(&mut app, &mut terminal);
    let top = (t.y..t.bottom())
        .find(|&y| buffer[(x, y)].symbol() != " ")
        .unwrap();
    assert_eq!(buffer[(x, top)].symbol(), "↑");

    // No reply, no line.
    app.cancel_reply();
    let buffer = draw(&mut app, &mut terminal);
    assert!((t.y..=editor.y).all(|y| !["╭", "│", "┴", "↑"].contains(&buffer[(x, y)].symbol())));
}

fn type_command(app: &mut App, text: &str) {
    app.on_key(key(':'));
    for c in text.chars() {
        app.on_key(key(c));
    }
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
}

#[test]
fn new_chat_with_one_match_opens_it_ready_to_compose() {
    let mut app = app();
    let before = app.chats.items().len();
    type_command(&mut app, "new knuth");
    pump(&mut app, |a| a.chats.items().len() > before);
    let chat = app
        .current_chat()
        .expect("the new chat is selected")
        .clone();
    assert_eq!(chat.title(app.me_id()), "Donald Knuth");
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.mode(), Mode::Insert);
    // It has no messages yet but loads (as empty) rather than erroring.
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    assert!(app.state().unwrap().messages().is_empty());
}

#[test]
fn the_new_chat_picker_shows_each_person_s_availability_phone_and_office_readably() {
    let mut app = app();
    type_command(&mut app, "new a");
    pump(&mut app, |a| matches!(a.overlay, Overlay::People { .. }));
    let Overlay::People { people, .. } = app.overlay.clone() else {
        unreachable!()
    };
    // The picker's people are asked about: their availability comes in while it is open.
    pump(&mut app, |a| a.presence_of_id(&people[0].id).is_some());
    let screen = crate::ui::render_to_string(&mut app, 140, 50);
    let first = &people[0];
    let line_with = |text: &str| {
        screen
            .lines()
            .find(|l| l.contains(text))
            .unwrap_or_else(|| panic!("{text:?} is not drawn:\n{screen}"))
            .to_string()
    };
    let availability = crate::presence::describe(app.presence_of_id(&first.id).unwrap());
    assert!(line_with(&first.name).contains(&availability), "{screen}");
    assert!(line_with(&first.email).contains(&first.phone), "{screen}");
    assert!(line_with(&first.detail).contains(&first.office), "{screen}");

    // The selected person's details are drawn in a colour that reads on the highlight.
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
    let buffer = terminal
        .draw(|f| crate::ui::render(f, &mut app))
        .unwrap()
        .buffer
        .clone();
    let (x, y) = (0..buffer.area.height)
        .find_map(|y| {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect();
            row.find(&first.email)
                .map(|at| (row[..at].chars().count() as u16, y))
        })
        .expect("the email is drawn");
    let cell = &buffer[(x, y)];
    assert_eq!(
        (cell.fg, cell.bg),
        (crate::theme::TEXT, crate::theme::POPUP_SEL_BG),
        "the selected person's email"
    );
}

#[test]
fn new_chat_with_several_matches_offers_a_picker() {
    let mut app = app();
    type_command(&mut app, "new a");
    pump(&mut app, |a| matches!(a.overlay, Overlay::People { .. }));
    let Overlay::People { people, sel } = app.overlay.clone() else {
        unreachable!()
    };
    assert!(people.len() > 1 && sel == 0);
    app.on_key(key('j'));
    assert!(matches!(app.overlay, Overlay::People { sel: 1, .. }));
    let chosen = match &app.overlay {
        Overlay::People { people, sel } => people[*sel].clone(),
        _ => unreachable!(),
    };
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.overlay, Overlay::None);
    pump(&mut app, |a| {
        a.current_chat()
            .is_some_and(|c| c.members.iter().any(|m| m.id == chosen.id))
    });
}

#[test]
fn the_picker_offers_only_the_nine_it_can_show_and_jump_to() {
    let mut app = app();
    let people: Vec<teams_client::Contact> = (0..10)
        .map(|n| teams_client::Contact {
            id: format!("id{n}"),
            name: format!("Person {n}"),
            email: String::new(),
            detail: String::new(),
            ..Default::default()
        })
        .collect();
    app.on_event(Ev::People {
        query: "p".into(),
        result: Ok(people),
    });
    let Overlay::People { people, .. } = app.overlay.clone() else {
        panic!("a picker opens: {:?}", app.overlay)
    };
    assert_eq!(
        people.len(),
        9,
        "the tenth would be selectable but never drawn"
    );
}

#[test]
fn opening_a_chat_ends_a_filter_that_was_still_being_typed() {
    let mut app = app();
    pump(&mut app, |a| a.chats.loaded());
    app.filtering = true;
    app.filter = "zz".into();
    let chat = app.chats.items()[0].clone();
    app.show_chat(chat);
    assert!(app.filter.is_empty() && !app.filtering);
    // Typing goes to the message box, not a hidden filter.
    type_text(&mut app, "hello");
    assert_eq!(app.editor.text(), "hello");
    assert!(app.filter.is_empty());
}

#[test]
fn new_chat_nobody_found_says_so_and_empty_query_shows_usage() {
    let mut app = app();
    type_command(&mut app, "new zzzz");
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("no one found"))
    });
    type_command(&mut app, "new");
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, _)| m.contains("usage"))
    );
}

#[test]
fn a_chat_with_no_messages_survives_a_list_refresh() {
    let mut app = app();
    type_command(&mut app, "new knuth");
    pump(&mut app, |a| {
        a.current_chat()
            .is_some_and(|c| c.title(a.me_id()) == "Donald Knuth")
    });
    let id = app.current.clone().unwrap();
    // A server list that doesn't know the chat (as Teams/Graph wouldn't before the first message).
    app.on_event(Ev::Chats(Ok(app
        .chats
        .items()
        .iter()
        .filter(|c| c.id != id)
        .cloned()
        .collect())));
    assert!(
        app.chats.items().iter().any(|c| c.id == id),
        "pending chat dropped by refresh"
    );
    assert_eq!(app.current.as_deref(), Some(id.as_str()));
}

#[test]
fn a_pending_chat_keeps_its_sent_preview_until_it_becomes_an_ordinary_list_item() {
    let app = loaded_app();
    let mut chats = ChatList::new();
    let mut pending = app.chats.items()[0].clone();
    pending.id = "pending-chat".into();
    chats.remember(pending.clone());
    chats.remember(pending.clone());
    let sent = msg("sent preview", 0);
    chats.record_sent(&pending.id, &sent);
    chats.receive(vec![]);
    assert_eq!(chats.items().len(), 1);
    assert_eq!(
        chats.items()[0].preview.as_ref().unwrap().text,
        "sent preview"
    );
    chats.receive(vec![pending]);
    assert_eq!(
        chats.items().len(),
        1,
        "the service replaces the pending entry"
    );
    chats.receive(vec![]);
    assert!(
        chats.items().is_empty(),
        "an ordinary chat is no longer retained locally"
    );
}

#[test]
fn n_prefills_the_command_panel() {
    let mut app = app();
    app.on_key(key('n'));
    assert_eq!(app.cmdline.as_deref(), Some("new "));
}

#[test]
fn ctrl_w_in_the_command_panel_deletes_a_word_even_across_a_multi_byte_space() {
    let mut app = app();
    // A non-breaking space (U+00A0) is 2 bytes in UTF-8, and `char::is_whitespace` (which both `trim_end` and
    // `rfind` use) treats it as whitespace like any other. Stepping back by a fixed 1 byte, instead of by the
    // matched char's own length, would truncate the buffer on a byte that is not a char boundary and panic.
    app.cmdline = Some("new knuth\u{a0}ada".into());
    ctrl(&mut app, 'w');
    assert_eq!(app.cmdline.as_deref(), Some("new knuth\u{a0}"));
    // The trailing NBSP is itself whitespace, so `trim_end` eats it too and the next word back is "knuth".
    ctrl(&mut app, 'w');
    assert_eq!(app.cmdline.as_deref(), Some("new "));
    ctrl(&mut app, 'w');
    assert_eq!(app.cmdline.as_deref(), Some(""));
    // A three-byte space (U+3000, ideographic space) likewise does not panic.
    app.cmdline = Some("new\u{3000}ada".into());
    ctrl(&mut app, 'w');
    assert_eq!(app.cmdline.as_deref(), Some("new\u{3000}"));
}

/// A backend that fails in scripted ways, to test how the app copes.
struct Misbehaving {
    panic_on_chats: bool,
    /// Sends are refused outright (nothing was delivered) instead of failing in an unknown way.
    refuse_sends: bool,
    message_calls: std::sync::atomic::AtomicUsize,
}

impl Misbehaving {
    fn new(panic_on_chats: bool) -> Arc<Self> {
        Arc::new(Self {
            panic_on_chats,
            refuse_sends: false,
            message_calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn refusing_sends() -> Arc<Self> {
        Arc::new(Self {
            panic_on_chats: false,
            refuse_sends: true,
            message_calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }
}

fn scripted_failure() -> Error {
    Error::Unexpected {
        operation: "scripted",
        detail: "this backend always fails",
    }
}

impl Backend for Misbehaving {
    fn label(&self) -> String {
        "test".into()
    }
    fn me(&self) -> Result<Me, Error> {
        Ok(Me {
            id: "me".into(),
            name: "Me".into(),
        })
    }
    fn chats(&self) -> Result<Vec<Chat>, Error> {
        assert!(!self.panic_on_chats, "boom: a bug inside the backend");
        Ok(vec![Chat {
            id: "c1".into(),
            kind: teams_client::ChatKind::Group,
            topic: Some("Test".into()),
            members: vec![],
            updated: Utc::now(),
            preview: None,
            last_read: None,
            web_url: None,
            favorite: None,
        }])
    }
    fn find_people(&self, _: &str) -> Result<Vec<Contact>, Error> {
        Ok(vec![])
    }
    fn open_chat(&self, _: &Contact) -> Result<Chat, Error> {
        Err(scripted_failure())
    }
    fn messages(&self, _: &str, _: Option<&str>) -> Result<Page, Error> {
        self.message_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(scripted_failure())
    }
    fn send(
        &self,
        _: &str,
        _: &str,
        _: &[teams_client::OutMention],
        _: Option<&teams_client::ReplyTarget>,
    ) -> Result<Msg, Error> {
        Err(if self.refuse_sends {
            Error::Status {
                operation: "send message",
                status: 403,
                message: "not allowed".into(),
            }
        } else {
            scripted_failure()
        })
    }
    fn serves_image(&self, _: &str) -> bool {
        false
    }
    fn image(&self, _: &str) -> Result<RgbImage, Error> {
        Err(scripted_failure())
    }
}

fn app_with(backend: Arc<dyn Backend>) -> App {
    let (mut app, _) = App::for_test(backend);
    app.set_keymap(Keymap::Vim);
    app.start();
    pump(&mut app, |a| a.chats.loaded() || a.chats.error().is_some());
    app
}

#[test]
fn outstanding_mentions_counts_unread_mentions_in_loaded_chats_only() {
    let mut app = app();
    assert_eq!(
        app.outstanding_mentions(),
        0,
        "nothing is loaded yet, so nothing can be counted"
    );
    // Not focused, so the chat is not marked read the moment it loads: the mention stays outstanding to check.
    app.set_focused(false);
    app.select_chat("demo-platform");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    assert_eq!(
        app.outstanding_mentions(),
        1,
        "the demo seeds exactly one unread mention of the signed-in user in this chat"
    );
    // Focused again, the next tick marks it read, and the mention is no longer outstanding.
    app.set_focused(true);
    pump(&mut app, |a| a.outstanding_mentions() == 0);
}

#[test]
fn a_panic_in_a_backend_call_becomes_an_error_and_clears_the_in_flight_flag() {
    let (mut app, _) = App::for_test(Misbehaving::new(true));
    app.start();
    pump(&mut app, |a| a.chats.error().is_some());
    assert!(
        !app.chats.is_fetching(),
        "the request is no longer marked as in flight"
    );
    assert!(
        app.chats.error().is_some_and(|e| e.contains("panicked")),
        "{:?}",
        app.chats.error()
    );
    // The app keeps working: the next refresh is allowed to run.
    app.refresh_chats();
    pump(&mut app, |a| !a.chats.is_fetching());
}

#[test]
fn a_failing_message_load_is_not_retried_on_every_tick() {
    let backend = Misbehaving::new(false);
    let mut app = app_with(Arc::clone(&backend) as Arc<dyn Backend>);
    for _ in 0..40 {
        app.on_tick();
    }
    assert_eq!(
        backend
            .message_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one attempt, then back off"
    );
    assert_eq!(app.state().map(|s| s.sched.fails()), Some(1));
    assert!(app.state().is_some_and(|s| !s.loaded && s.error.is_some()));
}

#[test]
fn chat_list_refresh_failures_are_visible_after_the_first_load_and_recovery_resets_them() {
    let mut app = app();
    app.on_event(Ev::Chats(Err(scripted_failure())));
    assert_eq!(app.chats.sched.fails(), 1);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("cannot refresh chats")),
        "{:?}",
        app.status
    );
    assert!(app.chats.loaded(), "the old list stays on screen");
    app.on_event(Ev::Chats(Ok(app.chats.items().to_vec())));
    assert_eq!(app.chats.sched.fails(), 0);
}

#[test]
fn describe_adds_the_sign_in_hint_only_when_signing_in_again_is_the_cure() {
    let expired = Error::Auth(teams_client::AuthError::NotSignedIn);
    assert!(describe(&expired).contains("vtteams logout"));
    let throttled = Error::Throttled {
        operation: "list chats",
        retry_after: None,
    };
    assert!(!describe(&throttled).contains("logout") && describe(&throttled).contains("throttled"));
    assert!(!describe(&scripted_failure()).contains("logout"));
}

#[test]
fn ctrl_w_is_handled_in_one_place_and_never_left_armed() {
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    let mut app = app();
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.focus, Focus::Messages);
    // ^W j from the transcript goes to the editor; ^W h from the editor goes back to the chat list.
    app.on_key(ctrl('w'));
    app.on_key(key('j'));
    assert_eq!(app.focus, Focus::Editor);
    app.on_key(ctrl('w'));
    app.on_key(key('h'));
    assert_eq!(app.focus, Focus::Chats);
    // An unrecognised follow-up cancels it; the next key is an ordinary key.
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.on_key(ctrl('w'));
    app.on_key(key('x'));
    assert!(!app.ctrl_w, "the aborted ^W is not left armed");
    app.on_key(key('i'));
    assert_eq!(
        (app.focus, app.editor.mode()),
        (Focus::Editor, Mode::Insert),
        "the next key is an ordinary key"
    );
    app.on_key(key('z'));
    assert_eq!(
        app.editor.text(),
        "z",
        "and the editor did not swallow its first key"
    );
}

#[test]
fn pasted_text_goes_where_typing_would() {
    let mut app = app();
    app.on_key(key('i'));
    assert_eq!(app.focus, Focus::Editor);
    // The command panel wins over the editor while it is open.
    app.cmdline = Some(String::new());
    app.on_paste("new knuth\nignored second line");
    assert!(app.editor.is_empty());
    assert_eq!(app.cmdline.as_deref(), Some("new knuth"));
    app.cmdline = None;
    // A popup swallows it.
    app.overlay = Overlay::Help(0);
    app.on_paste("nope");
    assert!(app.editor.is_empty());
    app.overlay = Overlay::None;
    app.on_paste("hello");
    assert_eq!(app.editor.text(), "hello");
}

#[test]
fn command_and_filter_pastes_keep_only_a_bounded_utf8_first_line() {
    let oversized = format!(
        "{}é\nignored second line",
        "x".repeat(super::input::MAX_COMMAND_FILTER_BYTES - 1)
    );
    let expected = "x".repeat(super::input::MAX_COMMAND_FILTER_BYTES - 1);
    let mut app = app();

    app.cmdline = Some(String::new());
    app.on_paste(&oversized);
    assert_eq!(app.cmdline.as_deref(), Some(expected.as_str()));
    assert!(app.cmdline.as_ref().unwrap().len() <= super::input::MAX_COMMAND_FILTER_BYTES);

    app.cmdline = None;
    app.filtering = true;
    app.filter.clear();
    app.on_paste(&oversized);
    assert_eq!(app.filter, expected);
    assert!(app.filter.len() <= super::input::MAX_COMMAND_FILTER_BYTES);
}

fn image_message(n: usize) -> Msg {
    let mut m = msg(&format!("m{n}"), (100 - n) as i64);
    m.body = format!(r#"<p>picture {n}</p><img src="https://demo.invalid/plasma/{n}" alt="p">"#);
    m
}

#[test]
fn only_images_near_the_viewport_are_queued_for_download() {
    let mut app = app();
    let id = app.current.clone().unwrap();
    let st = app.states.get_mut(&id).unwrap();
    st.edit_messages(|msgs| *msgs = (0..40).map(image_message).collect());
    st.loaded = true;
    crate::ui::render_to_string(&mut app, 100, 30);
    let queued = |n: usize| {
        app.images
            .queued()
            .contains(&format!("https://demo.invalid/plasma/{n}"))
    };
    assert!(queued(39), "the newest message is on screen");
    assert!(
        !queued(0),
        "a message far above the viewport is not fetched yet"
    );
    assert!(
        app.images.queued().len() < 20,
        "a bounded window, not all 40: {}",
        app.images.queued().len()
    );
}

#[test]
fn decoded_images_far_from_the_screen_are_evicted_and_visible_ones_kept() {
    let mut store = ImageStore::default();
    let ready = || ImgState::Ready(Arc::new(RgbImage::new(2, 2)));
    for n in 0..6 {
        store.set(&format!("u{n}"), ready());
    }
    store.begin("loading");
    let keep: HashSet<&str> = ["u0"].into_iter().collect();
    let before = store.version;
    store.evict(3, &keep);
    let left: Vec<&str> = (0..6)
        .map(|n| format!("u{n}"))
        .filter(|u| store.map.contains_key(u))
        .map(|u| if u == "u0" { "u0" } else { "other" })
        .collect();
    assert_eq!(left.len(), 3, "trimmed to the limit");
    assert!(
        store.map.contains_key("u0"),
        "an image in the protected set survives, however old"
    );
    assert!(
        store.map.contains_key("loading"),
        "a download in progress is never evicted"
    );
    assert!(
        store.version > before,
        "the transcript is told to re-render"
    );
}

#[test]
fn ctrl_h_and_ctrl_l_move_between_panes_from_anywhere() {
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    let mut app = app();
    app.on_key(ctrl('l'));
    assert_eq!(app.focus, Focus::Messages);
    app.on_key(ctrl('l'));
    assert_eq!(app.focus, Focus::Editor);
    app.on_key(ctrl('l'));
    assert_eq!(app.focus, Focus::Editor);
    // From insert mode: leaves for the chat list and the editor is back in normal mode, not stuck in insert.
    app.on_key(key('i'));
    assert_eq!(app.editor.mode(), Mode::Insert);
    app.on_key(ctrl('h'));
    assert_eq!(app.focus, Focus::Chats);
    assert_eq!(app.editor.mode(), Mode::Normal);
    // Already at the left edge: stays put.
    app.on_key(ctrl('h'));
    assert_eq!(app.focus, Focus::Chats);
}

#[test]
fn filter_narrows_the_chat_list() {
    let mut app = app();
    app.on_key(key('/'));
    for c in "grace".chars() {
        app.on_key(key(c));
    }
    let vis = app.visible_chats();
    assert_eq!(vis.len(), 1);
    assert!(
        app.chats.items()[vis[0]]
            .title(app.me_id())
            .contains("Grace")
    );
    assert_eq!(
        app.current_chat().map(|c| c.title(app.me_id())).as_deref(),
        Some("Grace Hopper")
    );
}

#[test]
fn composing_and_sending_shows_the_message_and_clears_the_editor() {
    let mut app = app();
    let id = app.current.clone().unwrap();
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.on_key(key('i'));
    assert_eq!(app.focus, Focus::Editor);
    for c in "hello **there**".chars() {
        app.on_key(key(c));
    }
    app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(app.editor.is_empty());
    let st = app.states.get(&id).unwrap();
    assert_eq!(st.messages().last().unwrap().delivery, Delivery::Sending);
    pump(&mut app, |a| {
        a.states
            .get(&id)
            .unwrap()
            .messages()
            .iter()
            .all(|m| m.delivery == Delivery::Sent)
    });
    let last = app.states.get(&id).unwrap().messages().last().unwrap();
    assert!(
        last.body.contains("<strong>there</strong>"),
        "{}",
        last.body
    );
}

#[test]
fn drafts_follow_their_chat() {
    let mut app = app();
    app.on_key(key('i'));
    app.on_key(key('x'));
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)); // normal
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)); // leave editor
    assert_eq!(app.focus, Focus::Messages);
    app.on_key(key('h'));
    app.on_key(key('j'));
    assert!(app.editor.is_empty(), "other chat has its own draft");
    app.on_key(key('k'));
    assert_eq!(app.editor.text(), "x");
}

/// Type `text` into the open chat's editor and send it.
fn compose_and_send(app: &mut App, text: &str) {
    app.on_key(key('i'));
    for c in text.chars() {
        app.on_key(key(c));
    }
    app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
}

fn last_message(app: &App) -> &Msg {
    app.state().unwrap().messages().last().unwrap()
}

#[test]
fn a_refused_send_gives_the_text_back_and_removes_the_pending_message() {
    let mut app = app_with(Misbehaving::refusing_sends());
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    compose_and_send(&mut app, "hello");
    assert!(app.editor.is_empty() && last_message(&app).delivery == Delivery::Sending);
    app.on_tick();
    assert_eq!(
        app.editor.text(),
        "hello",
        "nothing was delivered, so the text is back to edit"
    );
    assert!(
        app.state().unwrap().messages().is_empty(),
        "the pending message is gone"
    );
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.starts_with("send failed")),
        "{:?}",
        app.status
    );
}

#[test]
fn a_send_with_an_unknown_outcome_is_not_offered_for_an_easy_resend() {
    let mut app = app_with(Misbehaving::new(false));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    compose_and_send(&mut app, "hello");
    app.on_tick();
    assert!(
        app.editor.is_empty(),
        "the text is not put back, so it cannot be sent twice by habit"
    );
    let delivery = &last_message(&app).delivery;
    assert!(
        matches!(delivery, Delivery::Failed(why) if why.contains("not confirmed") && why.contains("check the chat")),
        "{delivery:?}"
    );
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.starts_with("send not confirmed")),
        "{:?}",
        app.status
    );
}

#[test]
fn a_refused_send_keeps_the_message_in_the_transcript_when_the_editor_is_busy() {
    let mut app = app_with(Misbehaving::refusing_sends());
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    compose_and_send(&mut app, "first");
    // Typing the next message before the answer arrives (the editor is still in insert mode).
    app.on_key(key('n'));
    app.on_tick();
    assert_eq!(
        app.editor.text(),
        "n",
        "what is being typed is not overwritten"
    );
    assert!(
        matches!(&last_message(&app).delivery, Delivery::Failed(why) if why.contains("not allowed") && !why.contains("not confirmed")),
        "{:?}",
        last_message(&app).delivery
    );
}

#[test]
fn a_late_send_refusal_preserves_the_editor_of_another_chat() {
    for draft in ["", "another chat's draft"] {
        let mut app = app_with(Misbehaving::refusing_sends());
        let original = app.current.clone().unwrap();
        app.editor.set_text("first message");
        app.send();
        let mut other = app.chats.items()[0].clone();
        other.id = "other-chat".into();
        app.chats.remember(other);
        app.select_chat("other-chat");
        app.editor.set_text(draft);
        app.on_tick();
        assert_eq!(app.editor.text(), draft);
        assert_eq!(app.sending, 0);
        assert!(matches!(
            app.states[&original].messages().last().unwrap().delivery,
            Delivery::Failed(_)
        ));
        app.select_chat(&original);
        assert!(
            app.editor.is_empty(),
            "the refused send is retained in the original transcript"
        );
    }
}

#[test]
fn cached_rendering_tracks_message_edits_and_optimistic_reaction_rollback() {
    let (mut app, _) = standard_app();
    let chat_id = app.current.clone().unwrap();
    let mut edited = last_message(&app).clone();
    edited.body = "original render sentinel".into();
    edited.modified += chrono::Duration::days(1);
    edited.reactions.clear();
    let update = |message| Ev::Messages {
        chat_id: chat_id.clone(),
        fetch: Fetch::Newest { quiet: true },
        result: Ok(Page {
            messages: vec![message],
            older: None,
        }),
    };
    app.on_event(update(edited.clone()));
    let screen = crate::ui::render_to_string(&mut app, 130, 40);
    assert!(screen.contains("original render sentinel"));
    edited.body = "edited render sentinel".into();
    edited.modified += chrono::Duration::seconds(1);
    app.on_event(update(edited.clone()));
    let screen = crate::ui::render_to_string(&mut app, 130, 40);
    assert!(screen.contains("edited render sentinel"));
    assert!(!screen.contains("original render sentinel"));

    app.apply_reaction(&chat_id, &edited.id, "👍", true);
    crate::ui::render_to_string(&mut app, 130, 40);
    let message_id = edited.id.clone();
    let transcript = |app: &App| {
        let st = app.state().unwrap();
        let index = st
            .messages()
            .iter()
            .position(|m| m.id == message_id)
            .unwrap();
        st.transcript.lines[st.transcript.starts[index]..=st.transcript.ends[index]]
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(transcript(&app).contains("👍 1"));
    app.on_event(Ev::Reacted {
        chat_id,
        message_id: edited.id,
        emoji: "👍".into(),
        on: true,
        result: Err(scripted_failure()),
    });
    crate::ui::render_to_string(&mut app, 130, 40);
    assert!(!transcript(&app).contains("👍 1"));
    assert!(transcript(&app).contains("edited render sentinel"));
}

#[test]
fn yanking_copies_to_the_clipboard_and_p_pastes_what_another_program_copied() {
    let (mut app, fakes) = app_and_fakes();
    app.on_key(key('i'));
    for c in "mine".chars() {
        app.on_key(key(c));
    }
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    for c in "yiw".chars() {
        app.on_key(key(c));
    }
    assert_eq!(fakes.clipboard.get().as_deref(), Some("mine"));
    // Our own yank is not mistaken for something new, but another program's copy is.
    fakes.clipboard.put("theirs");
    app.on_key(key('p'));
    assert_eq!(
        app.editor.text(),
        "mtheirsine",
        "pasted after the cursor, which `yiw` left on the word's first letter"
    );
}

/// A clipboard that is the terminal's: it cannot be read and cannot confirm a copy.
#[derive(Debug, Default)]
struct ViaTerminal(std::sync::Mutex<Option<String>>);

impl Clipboard for ViaTerminal {
    fn get(&self) -> Option<String> {
        None
    }
    fn set(&self, text: &str) -> Result<crate::clipboard::Via, String> {
        *self.0.lock().unwrap() = Some(text.to_string());
        Ok(crate::clipboard::Via::Terminal)
    }
}

#[test]
fn a_copy_says_what_was_copied_and_when_it_went_through_the_terminal() {
    // A message yanked with the system clipboard, in the vim keymap.
    let (mut app, fakes) = app_and_fakes();
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Messages;
    app.on_key(key('y'));
    assert!(fakes.clipboard.get().is_some());
    let said = app.status.clone().unwrap().0;
    assert_eq!(said, "message copied as Markdown");

    // The same through the terminal: nothing can confirm it, and the wording says so.
    let terminal = Arc::new(ViaTerminal::default());
    app.set_clipboard(terminal.clone());
    app.on_key(key('y'));
    let said = app.status.clone().unwrap().0;
    assert!(said.contains("sent to the terminal"), "{said}");
    assert!(terminal.0.lock().unwrap().is_some());

    // Deliberate copies in the standard keymap say how much; vim's deletes do not announce themselves.
    let (mut standard, _) = App::for_test(Arc::new(DemoBackend::instant()));
    standard.set_keymap(Keymap::Standard);
    standard.start();
    pump(&mut standard, |a| a.chats.loaded());
    standard.focus = Focus::Editor;
    standard.editor.set_text("hello world");
    press(&mut standard, KeyCode::Char('a'), KeyModifiers::CONTROL);
    press(&mut standard, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(standard.status.clone().unwrap().0, "11 characters copied");

    // Through the terminal the clipboard cannot be read back, so Ctrl-V pastes the last copy made in vtteams.
    standard.set_clipboard(Arc::new(ViaTerminal::default()));
    press(&mut standard, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(
        standard
            .status
            .clone()
            .unwrap()
            .0
            .contains("sent to the terminal")
    );
    standard.editor.set_text("");
    press(&mut standard, KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert_eq!(standard.editor.text(), "hello world");

    let (mut vim, _) = app_and_fakes();
    vim.focus = Focus::Editor;
    vim.editor.set_text("hello world");
    vim.status = None;
    vim.editor.set_mode(Mode::Normal);
    vim.on_key(key('d'));
    vim.on_key(key('d'));
    assert!(vim.status.is_none(), "{:?}", vim.status);
}

#[test]
fn a_clipboard_that_cannot_be_written_is_reported() {
    #[derive(Debug)]
    struct Broken;
    impl Clipboard for Broken {
        fn get(&self) -> Option<String> {
            None
        }
        fn set(&self, _: &str) -> Result<crate::clipboard::Via, String> {
            Err("no display".into())
        }
    }
    let mut app = app();
    app.clipboard = Arc::new(Broken);
    app.copy_to_clipboard("x", None);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("clipboard unavailable: no display")),
        "{:?}",
        app.status
    );
}

#[test]
fn links_are_handed_to_the_opener_and_non_web_links_are_refused() {
    let (mut app, fakes) = app_and_fakes();
    app.open_link("https://example.com/a");
    app.open_link("file:///etc/passwd");
    app.on_tick();
    assert_eq!(fakes.opener.opened(), ["https://example.com/a"]);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("non-web")),
        "{:?}",
        app.status
    );
}

#[test]
fn clicking_any_row_of_a_wrapped_link_opens_the_whole_address() {
    // The sender's client sends a shortened label for a long address; the link list under the message wraps the full
    // address over several rows, and a click on its last row opens all of it, not just what one row shows.
    let (mut app, fakes) = app_and_fakes();
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    let id = app.current.clone().expect("a chat is open");
    let url = "https://code.example.com/group/project/-/blob/main/src/main/module/Service/Dispatch.cls?blame=1&ref_type=heads#L72";
    let mut m = msg("long-link", -1);
    m.body = format!(
        r#"<p>See <a href="{url}">https://code.example.com/group/project/-/blob/main/src/ma…</a></p>"#
    );
    app.on_event(Ev::Messages {
        chat_id: id,
        fetch: Fetch::Newest { quiet: true },
        result: Ok(teams_client::Page {
            messages: vec![m],
            older: None,
        }),
    });
    crate::ui::render_to_string(&mut app, 100, 40);
    let st = app.state().unwrap();
    let (rows, target) = st
        .transcript
        .link_rows
        .iter()
        .find(|(_, u)| u == url)
        .cloned()
        .expect("the link has rows in the list");
    assert!(rows.len() > 1, "a long address wraps: {rows:?}");
    let last = rows.end - 1;
    assert!(
        last >= st.scroll,
        "the link is on screen: {last} {}",
        st.scroll
    );
    let row = app.view.geometry.transcript.y + (last - st.scroll) as u16;
    assert_eq!(target, url);
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: app.view.geometry.transcript.x + 10,
        row,
        modifiers: KeyModifiers::NONE,
    });
    app.on_tick();
    assert_eq!(fakes.opener.opened(), [url]);
}

/// Open a chat holding one message from someone else with `body` as its HTML.
fn app_showing(body: &str) -> (App, Fakes) {
    let (mut app, fakes) = app_and_fakes();
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    let id = app.current.clone().expect("a chat is open");
    let mut m = msg("with-links", -1);
    m.body = body.into();
    app.on_event(Ev::Messages {
        chat_id: id,
        fetch: Fetch::Newest { quiet: true },
        result: Ok(teams_client::Page {
            messages: vec![m],
            older: None,
        }),
    });
    (app, fakes)
}

/// The frame drawn at `width` x `height` (what ratatui diffs, so the link cells are as `hyperlink::mark` left them),
/// and every terminal hyperlink in it as (row, address, text).
fn frame_links(
    app: &mut App,
    width: u16,
    height: u16,
) -> (ratatui::buffer::Buffer, Vec<(u16, String, String)>) {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    let buffer = terminal
        .draw(|f| crate::ui::render(f, app))
        .unwrap()
        .buffer
        .clone();
    let mut links = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let symbol = buffer[(x, y)].symbol();
            if let Some(rest) = symbol.strip_prefix("\x1b]8;;") {
                let (url, rest) = rest.split_once("\x1b\\").unwrap();
                let text = rest.strip_suffix("\x1b]8;;\x1b\\").unwrap();
                links.push((y, url.to_string(), text.to_string()));
            }
        }
    }
    (buffer, links)
}

#[test]
fn a_shortened_label_and_every_row_of_its_wrapped_entry_are_hyperlinks_to_the_whole_address() {
    let url = "https://code.example.com/group/project/-/blob/main/src/main/module/Service/Dispatch.cls?blame=1&ref_type=heads#L72";
    let label = "https://code.example.com/group/project/-/blob/main/src/ma…";
    let (mut app, _) = app_showing(&format!(r#"<p>See <a href="{url}">{label}</a></p>"#));
    app.hyperlinks = true;
    crate::ui::render_to_string(&mut app, 100, 40);
    let (buffer, links) = frame_links(&mut app, 100, 40);
    // The demo chat's own messages have links too; these are the new message's, and each opens the whole address.
    let links: Vec<_> = links
        .into_iter()
        .filter(|(_, u, _)| u.starts_with("https://code.example.com/"))
        .collect();
    assert!(
        links.iter().all(|(_, u, _)| u == url),
        "every mark opens the whole address: {links:?}"
    );
    assert!(
        links.iter().any(|(_, _, text)| text == label),
        "the label the sender's client shortened is itself a link: {links:?}"
    );
    let listed: String = links
        .iter()
        .filter(|(_, _, text)| text != label)
        .map(|(_, _, text)| text.trim_start_matches("[1] ").trim())
        .collect();
    assert_eq!(
        listed, url,
        "the rows of the [1] entry, together, are the whole address"
    );
    assert!(
        links.iter().filter(|(_, _, text)| text != label).count() > 1,
        "the entry wraps over several rows, each one marked: {links:?}"
    );
    assert_eq!(
        crate::output::first_control_cell(&buffer),
        None,
        "the frame's check lets these marks through"
    );
    // Off (the default, and what a dump uses): nothing is marked.
    app.hyperlinks = false;
    crate::ui::render_to_string(&mut app, 100, 40);
    assert!(frame_links(&mut app, 100, 40).1.is_empty());
}

#[test]
fn a_label_that_reads_as_a_different_address_is_not_made_a_link_but_its_entry_is() {
    let (mut app, _) = app_showing(
        r#"<p><a href="https://b.example/real">https://a.example/looks-safe</a> and <a href="https://e.example/doc">the doc</a></p>"#,
    );
    app.hyperlinks = true;
    crate::ui::render_to_string(&mut app, 100, 40);
    let (_, links) = frame_links(&mut app, 100, 40);
    assert!(
        !links.iter().any(|(_, _, text)| text.contains("a.example")),
        "a label naming another address must not lead elsewhere: {links:?}"
    );
    assert!(
        links
            .iter()
            .any(|(_, u, t)| u == "https://b.example/real" && t.contains("b.example/real"))
    );
    assert!(
        links
            .iter()
            .any(|(_, u, t)| u == "https://e.example/doc" && t == "the doc")
    );
}

#[test]
fn a_shortened_label_cut_inside_another_host_is_not_made_a_link() {
    let dest = "https://login.microsoft.com.attacker.example/phish";
    let (mut app, _) = app_showing(&format!(
        r#"<p><a href="{dest}">https://login.microsoft.com…</a></p>"#
    ));
    app.hyperlinks = true;
    crate::ui::render_to_string(&mut app, 100, 40);
    let (_, links) = frame_links(&mut app, 100, 40);
    assert!(
        !links
            .iter()
            .any(|(_, _, text)| text.contains("login.microsoft.com…")),
        "the shortened label must not open the other host: {links:?}"
    );
    assert!(
        links.iter().any(|(_, url, _)| url == dest),
        "the footnote still shows the real address: {links:?}"
    );
}

#[test]
fn nothing_is_marked_while_a_popup_is_open_over_the_conversation() {
    let (mut app, _) = app_showing(r#"<p><a href="https://e.example/doc">the doc</a></p>"#);
    app.hyperlinks = true;
    crate::ui::render_to_string(&mut app, 100, 40);
    assert!(!frame_links(&mut app, 100, 40).1.is_empty());
    app.overlay = Overlay::Links(vec!["https://e.example/doc".into()]);
    crate::ui::render_to_string(&mut app, 100, 40);
    assert!(frame_links(&mut app, 100, 40).1.is_empty());
}

#[test]
fn someone_no_longer_in_the_directory_is_named_dim_and_in_italics_wherever_the_name_is_drawn() {
    let (mut app, _) = app_and_fakes();
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    let me = app.me_id().to_string();
    let other = app
        .current_chat()
        .and_then(|c| c.members.iter().find(|m| m.id != me))
        .map(|m| (m.id.clone(), m.name.clone()))
        .expect("a 1:1 chat with someone");
    let draw = |app: &mut App| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|f| crate::ui::render(f, app))
            .unwrap()
            .buffer
            .clone()
    };
    // Where the name starts on screen, with whether it is drawn in italics there.
    let places = |buffer: &ratatui::buffer::Buffer| -> Vec<(u16, u16, bool)> {
        let mut out = Vec::new();
        for y in 0..buffer.area.height {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect();
            if let Some(at) = row.find(other.1.as_str()) {
                let x = row[..at].chars().count() as u16;
                let italic = buffer[(x, y)]
                    .modifier
                    .contains(ratatui::style::Modifier::ITALIC);
                out.push((x, y, italic));
            }
        }
        out
    };
    app.presences.set_known(
        &other.0,
        teams_client::Presence::new(teams_client::Availability::Offline, false),
    );
    let shown = app.current_chat().cloned().unwrap();
    assert!(
        app.presence_of(&shown).is_some(),
        "their availability is known and shown"
    );
    let before = places(&draw(&mut app));
    assert!(
        before.len() >= 3,
        "list, header and messages name them: {before:?}"
    );
    assert!(before.iter().all(|(.., italic)| !italic), "{before:?}");
    assert!(!crate::ui::render_to_string(&mut app, 120, 40).contains("no longer in the directory"));

    app.chats.edit_items(|chats| {
        for c in chats.iter_mut() {
            for m in &mut c.members {
                if m.id == other.0 {
                    m.not_in_directory = true;
                }
            }
        }
    });
    let buffer = draw(&mut app);
    let after = places(&buffer);
    assert_eq!(
        after.iter().map(|(x, y, _)| (x, y)).collect::<Vec<_>>(),
        before.iter().map(|(x, y, _)| (x, y)).collect::<Vec<_>>(),
        "the same places"
    );
    assert!(after.iter().all(|(.., italic)| *italic), "{after:?}");
    assert!(crate::ui::render_to_string(&mut app, 120, 40).contains("no longer in the directory"));
    let chat = app.current_chat().cloned().unwrap();
    assert!(
        app.presence_of(&chat).is_none(),
        "no availability (it would only ever say offline)"
    );
}

#[test]
fn a_mention_of_a_full_name_is_coloured_whole_in_the_message_box_as_it_will_be_sent() {
    let (mut app, _) = app_and_fakes();
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    let me = app.me_id().to_string();
    let name = app
        .current_chat()
        .and_then(|c| c.members.iter().find(|m| m.id != me))
        .map(|m| m.name.clone())
        .expect("a 1:1 chat with someone");
    let (first, last) = name.split_once(' ').expect("a first and a last name");
    app.focus = Focus::Editor;
    app.editor.paste(&format!("hi @{name} and @Nobody Here"));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    let buffer = terminal
        .draw(|f| crate::ui::render(f, &mut app))
        .unwrap()
        .buffer
        .clone();
    let area = app.view.geometry.editor;
    let (y, row) = (area.y..area.bottom())
        .map(|y| {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect();
            (y, row)
        })
        .find(|(_, row)| row.contains("hi @"))
        .expect("the text is in the box");
    let style_at = |text: &str| {
        let x = row[..row.find(text).unwrap()].chars().count() as u16;
        (buffer[(x, y)].fg, buffer[(x, y)].modifier)
    };
    let at = style_at(&format!("@{first}"));
    assert_eq!(style_at(last), at, "the last name is part of the mention");
    assert_ne!(style_at(" and"), at, "the text after it is not");
    assert_ne!(
        style_at("Here"),
        at,
        "a name that is nobody in the chat is not a mention past its first word"
    );
    // What is coloured is what is sent.
    let sent = crate::convert::markdown_to_html_noting(
        &app.editor.text(),
        &app.mention_candidates(),
        &me,
        teams_client::CodeBlockStyle::default(),
    );
    assert!(sent.1.iter().any(|m| m.name == name), "{sent:?}");
}

#[test]
fn clicking_an_image_saves_it_and_opens_the_saved_file() {
    let (mut app, fakes) = app_and_fakes();
    app.select_chat("demo-ada");
    for _ in 0..50 {
        crate::ui::render_to_string(&mut app, 120, 40);
        app.on_tick();
        if app
            .state()
            .is_some_and(|s| !s.transcript.image_rows.is_empty())
            && app
                .images
                .store()
                .map
                .values()
                .any(|s| matches!(s, ImgState::Ready(_)))
        {
            break;
        }
    }
    crate::ui::render_to_string(&mut app, 120, 40);
    let st = app.state().unwrap();
    let (rows, _) = st.transcript.image_rows[0].clone();
    let row = app.view.geometry.transcript.y + (rows.start - st.scroll) as u16;
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: app.view.geometry.transcript.x,
        row,
        modifiers: KeyModifiers::NONE,
    });
    app.on_tick();
    let opened = fakes.opener.opened();
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert!(
        opened[0].starts_with("file://") && opened[0].ends_with(".png"),
        "{opened:?}"
    );
}

#[test]
fn a_picture_opens_from_the_keyboard_when_its_message_has_nothing_else_to_open() {
    let (mut app, fakes) = app_and_fakes();
    app.select_chat("demo-ada");
    for _ in 0..50 {
        crate::ui::render_to_string(&mut app, 120, 40);
        app.on_tick();
        if app
            .state()
            .is_some_and(|s| !s.transcript.image_rows.is_empty())
            && app
                .images
                .store()
                .map
                .values()
                .any(|s| matches!(s, ImgState::Ready(_)))
        {
            break;
        }
    }
    crate::ui::render_to_string(&mut app, 120, 40);
    let (rows, _) = app.state().unwrap().transcript.image_rows[0].clone();
    let message = app
        .state()
        .unwrap()
        .transcript
        .starts
        .iter()
        .rposition(|&s| s <= rows.start)
        .unwrap();
    assert!(
        app.state().unwrap().transcript.links[message].is_empty(),
        "the demo's picture message has no links"
    );
    app.state_mut().unwrap().sel = message;
    app.focus = Focus::Messages;
    app.on_key(key('o'));
    app.on_tick();
    let opened = fakes.opener.opened();
    assert!(
        opened.len() == 1 && opened[0].starts_with("file://") && opened[0].ends_with(".png"),
        "{opened:?}"
    );
}
#[test]
fn a_click_on_the_command_panel_opens_it_and_the_panel_is_where_it_was_drawn() {
    let mut app = app();
    crate::ui::render_to_string(&mut app, 120, 40);
    let panel = app.view.geometry.panel;
    assert_eq!((panel.y, panel.height), (39, 1), "the bottom row");
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: panel.x + 3,
        row: panel.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.cmdline.as_deref(), Some(""));
}

fn click(app: &mut App, column: u16, row: u16) {
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
    app.on_tick();
    crate::ui::render_to_string(app, 120, 40);
}

#[test]
fn a_click_on_a_chat_opens_it_and_moves_to_its_messages() {
    let mut app = app();
    // A plain list, two rows a chat; the pinned list with its divider has a test of its own.
    app.pin_favorites = false;
    crate::ui::render_to_string(&mut app, 120, 40);
    let vis = app.visible_chats();
    assert!(vis.len() >= 3, "the demo has several chats");
    let body = app.view.geometry.list_body;
    // Each chat takes two rows: both rows of the third one open it, and the editor loses its insert mode.
    for row in [body.y + 4, body.y + 5] {
        app.focus = Focus::Chats;
        app.current = None;
        click(&mut app, body.x + 2, row);
        let id = app.chats.items()[vis[2]].id.clone();
        assert_eq!(app.current.as_deref(), Some(id.as_str()), "row {row}");
        assert_eq!(app.focus, Focus::Messages);
    }
    // Below the last chat there is nothing to open.
    let below = body.y + 2 * vis.len() as u16;
    if below < body.y + body.height {
        let before = app.current.clone();
        click(&mut app, body.x + 2, below);
        assert_eq!(app.current, before);
    }
}

#[test]
fn a_click_on_a_message_selects_it_without_moving_the_view() {
    let mut app = app();
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    crate::ui::render_to_string(&mut app, 120, 40);
    app.focus = Focus::Chats;
    let st = app.state().unwrap();
    assert!(st.transcript.starts.len() >= 3);
    let (scroll, last) = (st.scroll, st.messages().len() - 1);
    // A message that is fully on screen, other than the selected one.
    let target = (0..=last)
        .find(|&i| {
            i != st.sel
                && st.transcript.starts[i] >= scroll
                && st.transcript.ends[i] < scroll + app.view.transcript_height()
        })
        .expect("a second message on screen");
    let row = app.view.geometry.transcript.y + (st.transcript.ends[target] - scroll) as u16;
    let column = app.view.geometry.transcript.x + 2;
    click(&mut app, column, row);
    let st = app.state().unwrap();
    assert_eq!(st.sel, target);
    assert_eq!(st.scroll, scroll, "the view stays where it was");
    assert_eq!(app.focus, Focus::Messages);
    assert_eq!(st.follow, target == last);
}

#[test]
fn a_click_in_the_message_box_starts_typing_and_a_click_elsewhere_leaves_it() {
    let mut app = app();
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    crate::ui::render_to_string(&mut app, 120, 40);
    assert_ne!(app.focus, Focus::Editor);
    let editor = app.view.geometry.editor;
    click(&mut app, editor.x + 3, editor.y + 1);
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.mode(), Mode::Insert);
    app.on_key(key('x'));
    assert_eq!(app.editor.text(), "x", "typing goes into the box");
    // The row of the open chat: clicking it again keeps the draft.
    let vis = app.visible_chats();
    let open = vis
        .iter()
        .position(|&i| Some(&app.chats.items()[i].id) == app.current.as_ref())
        .unwrap();
    let body = app.view.geometry.list_body;
    let row = body.y + 2 * (open - app.view.list_offset) as u16;
    click(&mut app, body.x + 2, row);
    assert_eq!(app.focus, Focus::Messages);
    assert_eq!(app.editor.mode(), Mode::Normal);
    assert_eq!(app.editor.text(), "x", "the draft is kept");
}

#[test]
fn drawing_does_not_change_what_the_app_would_do() {
    // `draw` takes a shared reference, so this is checked by the compiler; what remains is that preparing a frame
    // twice at the same size is idempotent.
    let mut app = app();
    crate::ui::render_to_string(&mut app, 120, 40);
    let first = (
        app.view.geometry.clone(),
        app.view.list_offset,
        app.view.editor_top,
    );
    crate::ui::render_to_string(&mut app, 120, 40);
    assert_eq!(
        first,
        (
            app.view.geometry.clone(),
            app.view.list_offset,
            app.view.editor_top
        )
    );
}

#[test]
fn the_selected_chat_stays_in_the_visible_part_of_the_list() {
    let mut app = app();
    crate::ui::render_to_string(&mut app, 100, 14); // room for only a few chats
    for _ in 0..app.chats.items().len() {
        app.on_key(key('j'));
        crate::ui::render_to_string(&mut app, 100, 14);
        let vis = app.visible_chats();
        let sel = vis
            .iter()
            .position(|&i| Some(&app.chats.items()[i].id) == app.current.as_ref())
            .unwrap();
        let cap = app.view.geometry.list_body.height as usize / 2;
        let off = app.view.list_offset;
        assert!(
            sel >= off && sel < off + cap.max(1),
            "selected {sel} outside {off}..{}",
            off + cap
        );
    }
}

fn ago(secs: u64) -> Instant {
    Instant::now()
        .checked_sub(Duration::from_secs(secs))
        .expect("the clock has run long enough")
}

/// An app whose open chat has loaded.
fn loaded_app() -> App {
    let mut app = app();
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app
}

/// Whether a tick fetched the open chat when it was last fetched `secs` ago (a fetch stamps its schedule).
fn polls_when_last_polled(app: &mut App, secs: u64) -> bool {
    let id = app.current.clone().unwrap();
    let stamp = ago(secs);
    app.states.get_mut(&id).unwrap().sched.set_last(stamp);
    app.on_tick();
    app.states[&id].sched.last() > stamp
}

#[test]
fn an_active_user_polls_every_eight_seconds() {
    let mut app = loaded_app();
    assert!(!polls_when_last_polled(&mut app, 5));
    assert!(polls_when_last_polled(&mut app, 9));
}

#[test]
fn an_idle_user_polls_every_thirty_seconds_and_input_brings_the_pace_back() {
    let mut app = loaded_app();
    app.last_input = ago(10 * 60);
    assert!(!polls_when_last_polled(&mut app, 20));
    assert!(polls_when_last_polled(&mut app, 40));
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)); // changes nothing, but it is input
    assert!(app.last_input.elapsed() < Duration::from_secs(1));
    assert!(polls_when_last_polled(&mut app, 9), "active again");
    assert!(!polls_when_last_polled(&mut app, 5));
}

#[test]
fn a_conversation_in_progress_is_polled_every_four_seconds_even_behind_other_windows() {
    let mut app = loaded_app();
    let id = app.current.clone().unwrap();
    app.states.get_mut(&id).unwrap().last_exchange = Some(ago(30));
    assert!(polls_when_last_polled(&mut app, 5));
    app.set_focused(false);
    assert!(
        polls_when_last_polled(&mut app, 5),
        "still following the conversation"
    );
    app.states.get_mut(&id).unwrap().last_exchange = Some(ago(300));
    assert!(
        !polls_when_last_polled(&mut app, 20),
        "unfocused and the conversation has gone quiet"
    );
}

#[test]
fn returning_to_the_terminal_fetches_at_once_but_staying_focused_does_not() {
    let mut app = loaded_app();
    let id = app.current.clone().unwrap();
    let stale = ago(1);
    app.chats.sched.set_last(stale);
    app.states.get_mut(&id).unwrap().sched.set_last(stale);
    app.set_focused(true); // already in front: nothing to catch up on
    app.on_tick();
    assert_eq!(app.chats.sched.last(), stale);
    assert_eq!(app.states[&id].sched.last(), stale);

    app.set_focused(false);
    app.on_tick();
    assert_eq!(
        app.chats.sched.last(),
        stale,
        "going behind other windows fetches nothing"
    );
    app.set_focused(true);
    app.on_tick();
    assert!(app.chats.sched.last() > stale, "the chat list is refreshed");
    assert!(
        app.states[&id].sched.last() > stale,
        "and so is the open chat"
    );
    assert!(
        app.last_input.elapsed() < Duration::from_secs(1),
        "coming back counts as being active"
    );
}

fn throttled(wait: Option<u64>) -> Error {
    Error::Throttled {
        operation: "read messages",
        retry_after: wait.map(Duration::from_secs),
    }
}

#[test]
fn only_a_throttled_answer_carries_a_wait_and_a_missing_hint_means_a_default() {
    assert_eq!(
        throttle_hold(&throttled(Some(90))),
        Some(Duration::from_secs(90))
    );
    assert_eq!(
        throttle_hold(&throttled(None)),
        Some(cadence::THROTTLED_WAIT)
    );
    assert_eq!(throttle_hold(&scripted_failure()), None);
}

#[test]
fn a_throttled_answer_holds_polling_for_as_long_as_the_service_asked() {
    let mut app = loaded_app();
    let id = app.current.clone().unwrap();
    app.on_event(Ev::Messages {
        chat_id: id.clone(),
        fetch: Fetch::Newest { quiet: false },
        result: Err(throttled(Some(90))),
    });
    assert!(app.states[&id].sched.held());
    // Failures alone would allow a retry after 16 s, and coming back to the terminal asks for one at once; neither
    // overrides what the service asked for.
    assert!(!polls_when_last_polled(&mut app, 60));
    app.set_focused(false);
    app.set_focused(true);
    assert!(!polls_when_last_polled(&mut app, 60));

    // Another kind of failure only backs off.
    let mut app = loaded_app();
    let id = app.current.clone().unwrap();
    app.on_event(Ev::Messages {
        chat_id: id.clone(),
        fetch: Fetch::Newest { quiet: false },
        result: Err(scripted_failure()),
    });
    assert!(!app.states[&id].sched.held());
    assert!(polls_when_last_polled(&mut app, 60));
}

#[test]
fn a_throttled_chat_list_waits_too() {
    let mut app = app();
    app.on_event(Ev::Chats(Err(throttled(None))));
    assert!(app.chats.sched.held());
    app.chats.sched.set_last(ago(120));
    app.on_tick();
    assert!(
        app.chats.sched.last() < Instant::now() - Duration::from_secs(100),
        "the list was not fetched while the hold-off lasts"
    );
    app.on_event(Ev::Chats(Ok(app.chats.items().to_vec())));
    assert!(!app.chats.sched.held(), "a success ends the hold-off");
}

#[test]
fn sending_or_receiving_makes_a_conversation_but_the_first_load_does_not() {
    let mut app = loaded_app();
    let id = app.current.clone().unwrap();
    assert!(
        app.states[&id].last_exchange.is_none(),
        "history is not a conversation"
    );

    app.on_event(Ev::Messages {
        chat_id: id.clone(),
        fetch: Fetch::Newest { quiet: false },
        result: Ok(Page {
            messages: vec![msg("new-from-someone", 0)],
            older: None,
        }),
    });
    assert!(app.states[&id].last_exchange.is_some());

    let mut app = loaded_app();
    let id = app.current.clone().unwrap();
    app.on_key(key('i'));
    app.on_key(key('x'));
    app.send();
    assert!(app.states[&id].last_exchange.is_some());
}

#[test]
#[ignore = "a measurement, run on demand"]
fn frame_cost_with_a_long_conversation_and_a_long_draft() {
    let mut app = app();
    let id = app.current.clone().unwrap();
    let st = app.states.get_mut(&id).unwrap();
    st.edit_messages(|msgs| {
        *msgs = (0..2000).map(|n| msg(&format!("m{n}"), 2000 - n)).collect();
        for m in msgs {
            m.body = concat!(
                "<p>some <b>bold</b> text, a <a href=\"https://example.com/page\">link</a>",
                " and enough words to wrap across a couple of lines in a narrow pane</p>"
            )
            .into();
        }
    });
    st.loaded = true;
    app.editor
        .set_text(&"a line of the draft with `code` and **bold**\n".repeat(300));
    let started = std::time::Instant::now();
    crate::ui::render_to_string(&mut app, 160, 50);
    let first = started.elapsed();
    let frames = 30;
    let started = std::time::Instant::now();
    for _ in 0..frames {
        crate::ui::render_to_string(&mut app, 160, 50);
    }
    let steady = started.elapsed() / frames;
    println!("first frame {first:?}, steady frame {steady:?}");
    assert!(
        steady < Duration::from_millis(50),
        "steady frame {steady:?}"
    );
}

// -- the standard keymap -------------------------------------------------------------

fn standard_app() -> (App, Fakes) {
    let (mut app, fakes) = App::for_test(Arc::new(DemoBackend::instant()));
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    (app, fakes)
}

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    app.on_key(KeyEvent::new(code, mods));
}

/// Position of the open chat among `visible_chats()`.
fn selected_chat_position(app: &App) -> usize {
    app.visible_chats()
        .iter()
        .position(|&i| Some(&app.chats.items()[i].id) == app.current.as_ref())
        .unwrap()
}

#[test]
fn page_down_in_the_standard_keymap_moves_by_a_full_page_of_chats_not_a_full_page_of_rows() {
    let (mut app, _) = standard_app();
    // 14 rows tall gives an 8-row list body (`view::layout`): a full page of chats is 4 (two rows a chat), not 8.
    crate::ui::render_to_string(&mut app, 120, 14);
    app.focus = Focus::Chats;
    let first = app.chats.items()[app.visible_chats()[0]].id.clone();
    app.select_chat(&first);
    assert_eq!(selected_chat_position(&app), 0);
    press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(
        selected_chat_position(&app),
        4,
        "a full page of chats (half of 8 rows), not 8 chats clamped to the end of a 6-chat list"
    );
}

fn ctrl(app: &mut App, c: char) {
    press(app, KeyCode::Char(c), KeyModifiers::CONTROL);
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_key(key(c));
    }
}

#[test]
fn typing_in_the_conversation_starts_a_message_and_enter_sends_it() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    type_text(&mut app, "hi there");
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.text(), "hi there");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    assert!(app.editor.is_empty(), "sent");
    assert!(last_message(&app).body.contains("hi there"));
    // Shift-Enter adds a line instead.
    type_text(&mut app, "one");
    press(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "two");
    assert_eq!(app.editor.text(), "one\ntwo");
    assert_eq!(app.sending, 0);
}

#[test]
fn with_enter_adding_a_line_shift_enter_and_ctrl_s_send_it() {
    let (mut app, _) = standard_app();
    app.set_enter_sends(false);
    app.focus = Focus::Messages;
    type_text(&mut app, "one");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    type_text(&mut app, "two");
    assert_eq!(app.editor.text(), "one\ntwo");
    assert_eq!(app.sending, 0, "a plain Enter only adds a line");
    press(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    pump(&mut app, |a| a.sending == 0);
    assert!(app.editor.is_empty(), "sent");
    assert!(last_message(&app).body.contains("one"));
    // The send that every terminal can deliver.
    type_text(&mut app, "again");
    ctrl(&mut app, 's');
    pump(&mut app, |a| a.sending == 0);
    assert!(app.editor.is_empty());
    assert!(last_message(&app).body.contains("again"));
}

#[test]
fn a_favourite_change_already_in_flight_is_not_restarted_by_a_second_press() {
    let (mut app, _) = standard_app();
    // Pick a chat that is not already a favourite, so the first press is unambiguously "add".
    let id = listed_ids(&app)
        .into_iter()
        .find(|id| {
            app.chats
                .items()
                .iter()
                .find(|c| &c.id == id)
                .unwrap()
                .favorite
                .is_none()
        })
        .unwrap();
    app.select_chat(&id);
    press(&mut app, KeyCode::F(7), KeyModifiers::NONE);
    let favorite = |app: &App| {
        app.chats
            .items()
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .favorite
    };
    assert!(favorite(&app).is_some(), "shown at once");
    // The answer has not been drained by on_tick yet, so a second press on the same chat must not fire another
    // request: the two would race a read-modify-write of one shared, service-side value.
    press(&mut app, KeyCode::F(7), KeyModifiers::NONE);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("still being saved")),
        "{:?}",
        app.status
    );
    assert!(favorite(&app).is_some(), "the first change was not undone");
    app.on_tick();
    assert!(
        app.status.as_ref().is_some_and(|(_, _, err)| !err),
        "the first change's own answer still lands: {:?}",
        app.status
    );
    // Free again: a further press now acts.
    press(&mut app, KeyCode::F(7), KeyModifiers::NONE);
    assert!(favorite(&app).is_none(), "taken out again");
}

#[test]
fn a_chat_list_refresh_that_drops_the_open_chat_does_not_switch_away_mid_draft() {
    let (mut app, _) = standard_app();
    let current = app.current.clone().unwrap();
    app.focus = Focus::Messages;
    type_text(&mut app, "still typing");
    assert_eq!(app.focus, Focus::Editor);
    // A refresh (the scheduled kind runs every 20-180 s on its own) that genuinely no longer lists the open chat
    // (the max_chats cap, or it was left or hidden elsewhere) must not pull the person away into sending this draft
    // to a different chat by mistake.
    let others: Vec<_> = app
        .chats
        .items()
        .iter()
        .filter(|c| c.id != current)
        .cloned()
        .collect();
    assert!(
        !others.is_empty(),
        "there is another chat it could switch to"
    );
    app.on_event(Ev::Chats(Ok(others.clone())));
    assert_eq!(
        app.current.as_deref(),
        Some(current.as_str()),
        "stayed on the chat with the open draft"
    );
    assert_eq!(app.editor.text(), "still typing");

    // Once there is nothing of theirs to lose, the next refresh is free to move on.
    app.editor.clear();
    app.focus = Focus::Chats;
    app.on_event(Ev::Chats(Ok(others)));
    assert_ne!(app.current.as_deref(), Some(current.as_str()));
}

#[test]
fn letters_in_the_chat_list_filter_instead_of_acting() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Chats;
    app.on_key(key('q'));
    assert!(!app.quit, "q is a letter here, not quit");
    assert!(app.filtering && app.filter == "q");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.filtering && app.filter.is_empty());
    type_text(&mut app, "ada");
    assert_eq!(app.filter, "ada");
    let shown: Vec<_> = app
        .visible_chats()
        .into_iter()
        .map(|i| app.chats.items()[i].id.clone())
        .collect();
    assert!(shown.contains(&"demo-ada".to_string()), "{shown:?}");
    assert!(
        shown.len() < app.chats.items().len(),
        "the list is narrowed"
    );
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!app.filtering, "Enter ends the filter");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Messages, "and then opens the chat");
}

#[test]
fn the_global_shortcuts_work_from_the_message_box() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    ctrl(&mut app, 'k');
    assert!(
        app.focus == Focus::Chats && app.filtering,
        "^k finds a chat"
    );
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    app.focus = Focus::Editor;
    ctrl(&mut app, 'n');
    assert_eq!(app.cmdline.as_deref(), Some("new "), "^n starts a chat");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    ctrl(&mut app, 'p');
    assert_eq!(
        app.cmdline.as_deref(),
        Some(""),
        "^p opens the command panel"
    );
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    press(&mut app, KeyCode::F(1), KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::Help(0));
    app.on_key(key('x'));
    assert_eq!(app.overlay, Overlay::None);
    assert!(
        app.editor.is_empty(),
        "the key that closed the help was not typed"
    );
    press(&mut app, KeyCode::F(5), KeyModifiers::NONE);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, _)| m.contains("refreshing"))
    );
}

#[test]
fn copy_cut_and_paste_use_the_system_clipboard() {
    let (mut app, fakes) = standard_app();
    app.focus = Focus::Editor;
    type_text(&mut app, "hello");
    ctrl(&mut app, 'a');
    ctrl(&mut app, 'c');
    assert_eq!(fakes.clipboard.get().as_deref(), Some("hello"));
    assert_eq!(app.editor.text(), "hello", "copy leaves the text");
    fakes.clipboard.put("");
    ctrl(&mut app, 'x');
    assert_eq!(fakes.clipboard.get().as_deref(), Some("hello"));
    assert!(app.editor.is_empty());
    fakes.clipboard.put("from elsewhere");
    type_text(&mut app, "x ");
    ctrl(&mut app, 'v');
    assert_eq!(app.editor.text(), "x from elsewhere");
    ctrl(&mut app, 'z');
    assert_eq!(app.editor.text(), "x ", "a paste is one step of undo");
    press(&mut app, KeyCode::Insert, KeyModifiers::SHIFT);
    assert_eq!(
        app.editor.text(),
        "x from elsewhere",
        "Shift-Insert pastes too"
    );
}

#[test]
fn pasting_with_an_empty_clipboard_says_so() {
    let (mut app, fakes) = standard_app();
    app.focus = Focus::Editor;
    fakes.clipboard.put("");
    ctrl(&mut app, 'v');
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("clipboard"))
    );
    assert!(app.editor.is_empty());
}

#[test]
fn the_conversation_has_copy_quote_and_links_on_control_keys() {
    let (mut app, fakes) = standard_app();
    app.focus = Focus::Messages;
    let last = app.state().map(|s| s.messages().len() - 1).unwrap();
    app.state_mut().unwrap().sel = last;
    crate::ui::render_to_string(&mut app, 120, 40);
    ctrl(&mut app, 'c');
    assert!(
        fakes.clipboard.get().is_some_and(|t| t.contains("PR #42")),
        "^c copies the selected message"
    );
    ctrl(&mut app, 'o');
    pump(&mut app, |_| !fakes.opener.opened().is_empty());
    assert_eq!(fakes.opener.opened(), ["https://example.com/pr/42"]);
    ctrl(&mut app, 'r');
    assert_eq!(app.focus, Focus::Editor);
    assert!(app.is_replying(), "^r marks a reply pending");
    assert_eq!(
        app.editor.text(),
        "",
        "nothing is pre-filled; the backend builds the quote once it is sent"
    );
    assert_eq!(app.editor.mode(), Mode::Insert);
}

#[test]
fn escape_goes_back_one_pane_at_a_time() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    type_text(&mut app, "draft");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Messages);
    assert_eq!(app.editor.text(), "draft", "leaving keeps the draft");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Chats);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Editor, "tab goes forward");
}

#[test]
fn vims_pane_keys_are_not_taken_in_the_standard_keymap() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    type_text(&mut app, "ab cd");
    ctrl(&mut app, 'h');
    assert_eq!(app.focus, Focus::Editor, "^h is not 'go left'");
    assert_eq!(
        app.editor.text(),
        "ab ",
        "it deletes a word, as ^backspace does in terminals"
    );
    ctrl(&mut app, 'l');
    assert_eq!(app.focus, Focus::Editor);
    ctrl(&mut app, 'w');
    assert!(!app.ctrl_w, "^w is not a window prefix");
}

#[test]
fn a_new_app_uses_the_standard_keymap() {
    let (app, _) = App::for_test(Arc::new(DemoBackend::instant()));
    assert_eq!(app.keymap, Keymap::Standard);
    assert_eq!(
        (app.editor.mode(), app.keymap),
        (Mode::Insert, Keymap::Standard)
    );
}

#[test]
fn the_vim_keymap_keeps_its_keys_and_gains_only_f1() {
    let (mut app, _) = app_and_fakes();
    app.on_key(key('i'));
    ctrl(&mut app, 'c');
    assert_eq!(app.editor.mode(), Mode::Normal, "^c is still Esc in vim");
    ctrl(&mut app, 'n');
    assert!(app.cmdline.is_none(), "^n is not 'new chat' in vim");
    press(&mut app, KeyCode::F(1), KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::Help(0));
}

#[test]
fn help_hints_and_prompts_follow_the_keymap() {
    let (mut standard, _) = standard_app();
    standard.focus = Focus::Editor;
    let screen = crate::ui::render_to_string(&mut standard, 150, 40);
    assert!(
        screen.contains("shift+⏎") && screen.contains("MESSAGE"),
        "{screen}"
    );
    assert!(!screen.contains("INSERT") && !screen.contains("NORMAL"));
    press(&mut standard, KeyCode::F(1), KeyModifiers::NONE);
    let help = crate::ui::render_to_string(&mut standard, 150, 50);
    assert!(
        help.contains("Message box") && help.contains("Everywhere"),
        "{help}"
    );
    assert!(!help.contains("Editor (vim)"));
    standard.on_key(key('x'));
    standard.focus = Focus::Chats;
    let chats = crate::ui::render_to_string(&mut standard, 150, 40);
    assert!(
        chats.contains("new chat") && chats.contains("^k"),
        "{chats}"
    );

    let (mut vim, _) = app_and_fakes();
    press(&mut vim, KeyCode::F(1), KeyModifiers::NONE);
    let help = crate::ui::render_to_string(&mut vim, 150, 60);
    assert!(
        help.contains("Editor (vim)") && !help.contains("Message box"),
        "{help}"
    );
}
// -- moving between panes with the arrow keys ------------------------------------------

#[test]
fn the_arrow_keys_walk_between_the_panes_in_the_standard_keymap() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Chats;
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Messages, "Right opens the conversation");
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Editor, "and goes on to the message box");
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(
        app.focus,
        Focus::Messages,
        "Left leaves an empty message box"
    );
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Chats, "and the conversation");
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(
        app.focus,
        Focus::Chats,
        "the chat list is the end of the line"
    );
}

#[test]
fn left_edits_a_message_that_has_text_instead_of_leaving_it() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    type_text(&mut app, "ab");
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.cursor(), (0, 1), "it moved the cursor");
    press(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Editor, "still the message box");
    // A modifier never counts as navigation, even on an empty box.
    app.editor.clear();
    press(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
    assert_eq!(app.focus, Focus::Editor);
}

#[test]
fn right_goes_from_the_conversation_to_the_message_box_in_the_vim_keymap_too() {
    let (mut app, _) = app_and_fakes();
    app.select_chat("demo-ada");
    app.focus = Focus::Chats;
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Messages);
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(
        app.editor.mode(),
        Mode::Normal,
        "vim keeps its modes: this only moved the focus"
    );
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(
        app.focus,
        Focus::Editor,
        "in vim Left is a motion, not navigation"
    );
}

#[test]
fn the_footer_tells_you_about_the_arrows() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Chats;
    let chats = crate::ui::render_to_string(&mut app, 150, 36);
    assert!(chats.contains("→ ⏎  open"), "{chats}");
    app.focus = Focus::Messages;
    let conversation = crate::ui::render_to_string(&mut app, 150, 36);
    assert!(
        conversation.contains("→ ⏎  write") && conversation.contains("←  chats"),
        "{conversation}"
    );
}
// -- the emoji selector --------------------------------------------------------------

fn emoji_overlay(app: &App) -> Option<(&EmojiTarget, &str, usize)> {
    match &app.overlay {
        Overlay::Emoji { target, query, sel } => Some((target, query.as_str(), *sel)),
        _ => None,
    }
}

fn select_last_message(app: &mut App) {
    let last = app.state().map(|s| s.messages().len() - 1).unwrap();
    app.state_mut().unwrap().sel = last;
}

fn reactions_of_last_message(app: &App) -> Vec<(String, usize)> {
    last_message(app)
        .reactions
        .iter()
        .map(|r| (r.emoji.clone(), r.count))
        .collect()
}

#[test]
fn choosing_an_emoji_in_the_conversation_reacts_at_once_and_choosing_it_again_takes_it_back() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    ctrl(&mut app, 'e');
    assert!(matches!(
        emoji_overlay(&app),
        Some((EmojiTarget::React { .. }, "", 0))
    ));
    // Only the classic six until the service's own list has arrived.
    pump(&mut app, |a| a.reactions.catalog_loaded());
    type_text(&mut app, "tada");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::None);
    assert_eq!(
        reactions_of_last_message(&app),
        [("🎉".to_string(), 1)],
        "shown before the service answers"
    );
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(m, _, err)| !err && m.contains("reacted"))
    });
    // The next read from the service still has it.
    app.run_command("refresh");
    pump(&mut app, |a| a.state().is_some_and(|s| !s.is_fetching()));
    assert_eq!(reactions_of_last_message(&app), [("🎉".to_string(), 1)]);

    ctrl(&mut app, 'e');
    let Some((EmojiTarget::React { mine, .. }, ..)) = emoji_overlay(&app) else {
        panic!("no selector");
    };
    assert_eq!(
        mine,
        &["🎉".to_string()],
        "the selector knows which one is yours"
    );
    type_text(&mut app, "tada");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(reactions_of_last_message(&app).is_empty(), "taken back");
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(m, _, _)| m.contains("took back"))
    });
}

#[test]
fn a_second_person_s_reaction_is_kept_when_yours_is_added_and_removed() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    // The demo's first message from Ada carries a thumbs-up from one other person.
    let with_reaction = app
        .state()
        .unwrap()
        .messages()
        .iter()
        .position(|m| m.reactions.iter().any(|r| r.emoji == "👍"))
        .expect("a message with a reaction");
    app.state_mut().unwrap().sel = with_reaction;
    let count = |app: &App| app.state().unwrap().messages()[with_reaction].reactions[0].count;
    let before = count(&app);
    ctrl(&mut app, 'e');
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE); // the first emoji is the thumbs-up
    assert_eq!(count(&app), before + 1);
    pump(&mut app, |a| !a.reactions.has_pending());
    ctrl(&mut app, 'e');
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(count(&app), before, "only yours was taken back");
}

#[test]
fn reactions_offer_only_what_the_service_accepts_but_a_message_can_hold_any_emoji() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    ctrl(&mut app, 'e');
    pump(&mut app, |a| a.reactions.catalog_loaded());
    type_text(&mut app, "pizza");
    let Overlay::Emoji { target, query, .. } = app.overlay.clone() else {
        panic!("no selector");
    };
    assert!(
        emoji::search(app.emoji_entries(&target), &query).is_empty(),
        "the service has no reaction for it"
    );
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    app.focus = Focus::Editor;
    ctrl(&mut app, 'e');
    type_text(&mut app, "pizza");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "🍕", "but it can be written");
}

/// A service list as long as Teams' own (over a thousand entries) with a turkey and a tree far down it.
fn long_service_list() -> Vec<teams_client::EmojiInfo> {
    (0..1_500u32)
        .map(|n| teams_client::EmojiInfo {
            emoji: match n {
                550 => "🦃".to_string(),
                1_250 => "🎄".to_string(),
                _ => char::from_u32(0x2_0000 + n).unwrap().to_string(),
            },
            name: match n {
                550 => "Turkey".to_string(),
                1_250 => "Xmas tree".to_string(),
                _ => format!("Thing {n}"),
            },
            aliases: if n == 1_250 {
                vec!["christmas".to_string()]
            } else {
                Vec::new()
            },
        })
        .collect()
}

#[test]
fn a_long_emoji_list_says_how_long_it_is_pages_with_pgup_and_pgdn_and_is_searched_by_name() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    ctrl(&mut app, 'e');
    pump(&mut app, |a| a.reactions.catalog_loaded());
    app.reactions.receive_catalog(long_service_list());
    let total = emoji_total(&app);
    assert_eq!(total, 6 + 1_500);

    let screen = crate::ui::render_to_string(&mut app, 100, 40);
    assert!(
        screen.contains(&format!("React · {total}")),
        "the title counts the list:\n{screen}"
    );

    // A window at a time, to the ends, and back.
    let page = EMOJI_COLUMNS * crate::app::EMOJI_ROWS;
    let at = |app: &App| emoji_overlay(app).map(|(_, _, sel)| sel).unwrap();
    press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(at(&app), page);
    press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(at(&app), 2 * page);
    press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
    assert_eq!(at(&app), page);
    press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
    press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
    assert_eq!(at(&app), 0, "not before the first");
    for _ in 0..total / page + 2 {
        press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    }
    assert_eq!(at(&app), total - 1, "not past the last");

    // Searching is how a particular one is found, by its name or one of its words.
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    for (word, emoji) in [("turkey", "🦃"), ("christmas", "🎄"), ("xmas", "🎄")] {
        type_text(&mut app, word);
        let screen = crate::ui::render_to_string(&mut app, 100, 40);
        assert!(
            screen.contains(&format!("React · 1 of {total}")) && screen.contains(emoji),
            "{word}:\n{screen}"
        );
        for _ in 0..word.len() {
            press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
        }
    }
    let screen = crate::ui::render_to_string(&mut app, 100, 40);
    assert!(screen.contains(&format!("React · {total}")), "{screen}");
}

#[test]
fn the_message_box_picker_loads_and_offers_the_same_list_as_reacting_so_a_turkey_can_be_written() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    // Opened only to write: until the service's list arrives it is the shortcode table, and opening it asks for the list.
    ctrl(&mut app, 'e');
    let table = emoji_total(&app);
    assert_eq!(table, crate::emoji::catalog().len());
    pump(&mut app, |a| a.reactions.catalog_loaded());
    app.reactions.receive_catalog(long_service_list());

    // The same list as reacting, with the table's other emoji after it.
    let (target, ..) = emoji_overlay(&app).unwrap();
    let writing: Vec<String> = app
        .emoji_entries(target)
        .iter()
        .map(|e| e.emoji.clone())
        .collect();
    let reacting: Vec<String> = app
        .reactions
        .entries()
        .iter()
        .map(|e| e.emoji.clone())
        .collect();
    assert!(
        writing.len() > reacting.len(),
        "and the shortcodes that have no reaction"
    );
    assert_eq!(writing[..reacting.len()], reacting[..]);
    let screen = crate::ui::render_to_string(&mut app, 100, 40);
    assert!(
        screen.contains(&format!("Insert emoji · {}", writing.len())),
        "{screen}"
    );

    // Found by name or keyword, and written.
    type_text(&mut app, "turkey");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "🦃");
    ctrl(&mut app, 'e');
    type_text(&mut app, "christmas");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "🦃🎄");
}

#[test]
fn a_list_that_cannot_be_had_is_only_worth_a_word_to_someone_reacting() {
    let (mut app, _) = standard_app();
    // Writing a message: the shortcode table is there, so a failed load says nothing.
    app.focus = Focus::Editor;
    ctrl(&mut app, 'e');
    app.status = None;
    app.on_event(Ev::ReactionEmoji(Err(Error::Unsupported {
        operation: "list reaction emoji",
        detail: "this backend has no list of emoji",
    })));
    assert!(app.status.is_none(), "{:?}", app.status);
    assert_eq!(emoji_total(&app), crate::emoji::catalog().len());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    // Reacting: only the classic six are left, and that is said.
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    ctrl(&mut app, 'e');
    app.on_event(Ev::ReactionEmoji(Err(Error::Unsupported {
        operation: "list reaction emoji",
        detail: "this backend has no list of emoji",
    })));
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("only the classic reactions")),
        "{:?}",
        app.status
    );
}

fn emoji_total(app: &App) -> usize {
    let (target, ..) = emoji_overlay(app).expect("the selector is open");
    app.emoji_entries(target).len()
}

#[test]
fn the_classic_six_are_offered_at_once_and_the_service_list_replaces_them_when_it_arrives() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    assert_eq!(app.reactions.entries().len(), 6);
    ctrl(&mut app, 'e');
    let Overlay::Emoji { target, .. } = app.overlay.clone() else {
        panic!("no selector");
    };
    assert_eq!(app.emoji_entries(&target).len(), 6);
    pump(&mut app, |a| a.reactions.catalog_loaded());
    assert!(app.emoji_entries(&target).len() > 6);
    assert_eq!(app.emoji_entries(&target)[0].emoji, "👍", "classic first");
}
#[test]
fn mail_links_open_without_the_senders_parameters_and_odd_links_are_refused() {
    let rec = opener::Recorder::default();
    open_url(
        &rec,
        "mailto:ada@example.com?subject=hi&attach=C:\\secret.txt",
    )
    .unwrap();
    open_url(&rec, "https://example.com/a?b=c#d").unwrap();
    assert_eq!(
        rec.opened(),
        ["mailto:ada@example.com", "https://example.com/a?b=c#d"]
    );
    for bad in [
        "https://example.com/a b",
        "https://example.com/\u{1b}[2J",
        "file:///etc/passwd",
        "javascript:alert(1)",
    ] {
        assert!(open_url(&rec, bad).is_err(), "{bad:?}");
    }
    assert_eq!(rec.opened().len(), 2);
}
#[test]
fn a_message_still_being_sent_cannot_be_reacted_to_and_neither_can_one_with_a_reaction_in_flight() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    let id = app.current.clone().unwrap();
    // A message of ours that the service has not confirmed yet.
    let last = app.states[&id].messages().len() - 1;
    app.state_mut()
        .unwrap()
        .edit_messages(|msgs| msgs[last].delivery = Delivery::Sending);
    ctrl(&mut app, 'e');
    assert_eq!(app.overlay, Overlay::None);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("sent message"))
    );
    app.state_mut()
        .unwrap()
        .edit_messages(|msgs| msgs[last].delivery = Delivery::Sent);

    // One reaction at a time per message: the second waits for the answer to the first.
    ctrl(&mut app, 'e');
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    ctrl(&mut app, 'e');
    assert_eq!(app.overlay, Overlay::None, "the first is still in flight");
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("still being sent"))
    );
    pump(&mut app, |a| !a.reactions.has_pending());
    ctrl(&mut app, 'e');
    assert!(matches!(app.overlay, Overlay::Emoji { .. }));
}

#[test]
fn who_reacted_is_compared_without_regard_to_case() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    let id = app.current.clone().unwrap();
    let me = app.me_id().to_string();
    let last = app.states[&id].messages().len() - 1;
    app.state_mut().unwrap().edit_messages(|msgs| {
        msgs[last].reactions = vec![Reaction {
            emoji: "👍".into(),
            count: 1,
            users: vec![me.to_uppercase()],
            names: vec!["You".into()],
        }]
    });
    ctrl(&mut app, 'e');
    let Some((EmojiTarget::React { mine, .. }, ..)) = emoji_overlay(&app) else {
        panic!("no selector");
    };
    assert_eq!(
        mine,
        &["👍".to_string()],
        "the service''s spelling of my id differs only in case"
    );
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE); // takes it back
    assert!(reactions_of_last_message(&app).is_empty());
}

#[test]
fn a_manual_refresh_does_not_ask_a_service_that_said_to_wait() {
    let mut app = loaded_app();
    app.on_event(Ev::Chats(Err(throttled(Some(60)))));
    app.run_command("refresh");
    assert!(!app.chats.is_fetching(), "nothing was fetched");
    let status = app.status.clone().map(|(m, _, _)| m).unwrap_or_default();
    assert!(status.contains("asked us to wait"), "{status}");
}

#[test]
fn scrolling_back_in_a_chat_the_service_asked_us_to_wait_on_does_not_ask_it_again() {
    let mut app = loaded_app();
    let id = app.current.clone().expect("a chat is open");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.states
        .get_mut(&id)
        .unwrap()
        .sched
        .failed(Some(Duration::from_secs(60)));
    // Someone asked for older messages: refused, and told why.
    assert!(!app.load_messages(&id, true));
    let status = app.status.take().map(|(m, _, _)| m).unwrap_or_default();
    assert!(status.contains("asked us to wait"), "{status}");
    // What nobody asked for is refused quietly.
    assert!(!app.start_message_fetch(&id, Fetch::Older { automatic: true }));
    assert!(!app.start_message_fetch(&id, Fetch::Newest { quiet: true }));
    assert!(app.status.is_none(), "{:?}", app.status);
    // Once the wait is over it works again.
    app.states.get_mut(&id).unwrap().sched.succeeded();
    assert!(app.start_message_fetch(&id, Fetch::Newest { quiet: false }));
}

#[test]
fn a_chat_list_that_failed_to_load_the_first_time_is_tried_again_on_its_schedule() {
    let (mut app, _) = App::for_test(Arc::new(DemoBackend::instant()));
    app.on_event(Ev::Chats(Err(scripted_failure())));
    assert!(!app.chats.loaded());
    app.chats.sched.set_last(ago(10 * 60));
    app.on_tick();
    assert!(app.chats.is_fetching(), "a retry was started");
}

#[test]
fn a_failed_first_fetch_of_who_is_signed_in_is_retried_on_its_schedule() {
    // Without `me` known, `me_id()` is empty, which silently breaks reactions, editing and mention/self checks for
    // the rest of the session (see `App::fetch_me`): a flaky first answer must not be left unretried.
    let (mut app, _) = App::for_test(Arc::new(DemoBackend::instant()));
    app.on_event(Ev::Me(Err(scripted_failure())));
    assert!(app.me.is_none());
    assert!(
        !app.me_fetching,
        "the failed attempt cleared its in-flight flag"
    );
    app.on_tick();
    assert!(!app.me_fetching, "too soon to retry");
    app.me_sched.set_last(ago(10 * 60));
    app.on_tick();
    assert!(app.me_fetching, "a retry was started");
    app.on_tick(); // the demo backend's answer, queued by the retry, is drained on the next tick
    assert!(app.me.is_some());
    assert!(!app.me_fetching);
}

#[test]
fn automatic_paging_back_waits_for_the_current_request_and_a_failure_releases_it() {
    let mut app = open_eventful(usize::MAX);
    let id = app.current.clone().unwrap();
    app.states.get_mut(&id).unwrap().older = Some("next".into());
    let manual = Fetch::Older { automatic: false };
    assert!(app.start_message_fetch(&id, manual));
    assert!(!app.start_message_fetch(&id, Fetch::Older { automatic: true }));
    app.on_event(Ev::Messages {
        chat_id: id.clone(),
        fetch: manual,
        result: Err(scripted_failure()),
    });
    assert!(!app.states[&id].is_fetching());
}

fn demo_app() -> (App, Arc<DemoBackend>) {
    let demo = Arc::new(DemoBackend::instant());
    let (mut app, _) = App::for_test(demo.clone());
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    (app, demo)
}

/// [`demo_app`] with nothing in flight, so an answer that is still on its way cannot reach the schedules in the
/// middle of a test about them (an answer sets the time of the last read).
fn calm_app() -> (App, Arc<DemoBackend>) {
    let (mut app, demo) = demo_app();
    pump(&mut app, |a| {
        !a.chats.is_fetching() && a.states.values().all(|s| !s.is_fetching())
    });
    (app, demo)
}

fn ticks(app: &mut App, n: usize) {
    for _ in 0..n {
        app.on_tick();
    }
}

#[test]
fn a_push_hint_for_the_open_chat_makes_it_fetch_sooner_than_its_own_schedule_would() {
    let (mut app, demo) = calm_app();
    let open = app.current.clone().unwrap();
    // Nothing due on its own (the intervals are 8 and 30 seconds), but past the floors a hint is held to.
    app.states.get_mut(&open).unwrap().sched.set_last(ago(5));
    app.chats.sched.set_last(ago(12));
    demo.queue_push(PushHint::Chat(open.clone()));
    app.on_tick();
    assert!(
        app.states[&open].is_fetching(),
        "the named chat fetches at once"
    );
    assert!(!app.chats.is_fetching(), "the list was left alone");
}

#[test]
fn a_push_hint_for_a_chat_not_open_this_session_makes_the_list_fetch_sooner() {
    let (mut app, demo) = calm_app();
    let open = app.current.clone().unwrap();
    app.states.get_mut(&open).unwrap().sched.set_last(ago(5));
    app.chats.sched.set_last(ago(12));
    demo.queue_push(PushHint::Chat("not-open-this-session".to_string()));
    app.on_tick();
    assert!(
        !app.states[&open].is_fetching(),
        "the open chat was left alone"
    );
    assert!(
        app.chats.is_fetching(),
        "the list fetches instead, since the chat has no state of its own yet"
    );
}

#[test]
fn an_unknown_push_hint_makes_both_the_open_chat_and_the_list_fetch_sooner() {
    let (mut app, demo) = calm_app();
    let open = app.current.clone().unwrap();
    app.states.get_mut(&open).unwrap().sched.set_last(ago(5));
    app.chats.sched.set_last(ago(12));
    demo.queue_push(PushHint::Unknown);
    app.on_tick();
    assert!(app.states[&open].is_fetching());
    assert!(app.chats.is_fetching());
}

#[test]
fn push_hints_that_come_in_a_stream_do_not_make_a_read_each() {
    let (mut app, demo) = calm_app();
    let open = app.current.clone().unwrap();
    // The reads were a moment ago: inside every floor.
    app.states.get_mut(&open).unwrap().sched.set_last(ago(1));
    app.chats.sched.set_last(ago(1));
    app.presences.sched.set_last(ago(1));
    for _ in 0..20 {
        demo.queue_push(PushHint::Unknown);
        demo.queue_push(PushHint::Chat(open.clone()));
        demo.queue_push(PushHint::Chat("somebody-else".to_string()));
        demo.queue_push(PushHint::Titles);
        app.on_tick();
    }
    assert!(
        !app.states[&open].is_fetching(),
        "the open chat waits out its floor"
    );
    assert!(!app.chats.is_fetching(), "the list waits out its floor");
    // Past the floors, the hints that came are answered by one read each, not by one for every hint.
    app.states.get_mut(&open).unwrap().sched.set_last(ago(5));
    app.chats.sched.set_last(ago(12));
    app.on_tick();
    assert!(app.states[&open].is_fetching());
    assert!(app.chats.is_fetching());
}

#[test]
fn the_backends_own_work_on_titles_makes_only_the_list_fetch_and_not_before_its_floor() {
    let (mut app, demo) = calm_app();
    let open = app.current.clone().unwrap();
    app.states.get_mut(&open).unwrap().sched.set_last(ago(5));
    app.presences.sched.set_last(ago(5));
    app.chats.sched.set_last(ago(5));
    demo.queue_push(PushHint::Titles);
    app.on_tick();
    assert!(
        !app.chats.is_fetching(),
        "five seconds ago is inside the floor"
    );
    app.chats.sched.set_last(ago(12));
    app.on_tick();
    assert!(app.chats.is_fetching());
    assert!(
        !app.states[&open].is_fetching(),
        "nothing in a chat changed, so the chat is left alone"
    );
}

#[test]
fn a_person_asking_for_a_refresh_is_not_held_to_the_floor() {
    let (mut app, _demo) = calm_app();
    app.chats.sched.set_last(ago(1));
    app.refresh_soon();
    app.on_tick();
    assert!(app.chats.is_fetching());
}
#[test]
fn a_chat_that_is_read_is_marked_read_on_the_service_once_per_newest_message() {
    let (mut app, demo) = demo_app();
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    ticks(&mut app, 5);
    let newest = app.state().unwrap().messages().last().unwrap().id.clone();
    assert_eq!(demo.read_marks(), [("demo-ada".to_string(), newest)]);
    ticks(&mut app, 5);
    assert_eq!(demo.read_marks().len(), 1, "not again for the same message");

    // Something new arrives while the chat is open: it is read too.
    let id = app.current.clone().unwrap();
    app.on_event(Ev::Messages {
        chat_id: id,
        fetch: Fetch::Newest { quiet: false },
        result: Ok(Page {
            messages: vec![msg("9999", 0)],
            older: None,
        }),
    });
    ticks(&mut app, 3);
    let marks = demo.read_marks();
    assert_eq!(marks.len(), 2);
    assert_eq!(marks[1].1, "9999");
}

#[test]
fn nothing_is_marked_read_while_the_terminal_is_in_the_background_or_the_person_is_away() {
    let (mut app, demo) = demo_app();
    app.set_focused(false);
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    ticks(&mut app, 5);
    assert!(
        demo.read_marks().is_empty(),
        "the terminal is in the background"
    );
    app.set_focused(true);
    app.last_input = ago(2 * 60 * 60);
    ticks(&mut app, 5);
    assert!(
        demo.read_marks().is_empty(),
        "no one has touched it for two hours"
    );
    app.last_input = Instant::now();
    ticks(&mut app, 3);
    assert_eq!(demo.read_marks().len(), 1);
}

#[test]
fn a_failed_mark_is_not_retried_at_once_and_does_not_bother_the_user() {
    let (mut app, demo) = demo_app();
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    ticks(&mut app, 3);
    assert_eq!(demo.read_marks().len(), 1);
    app.status = None;
    app.on_event(Ev::MarkedRead {
        chat_id: "demo-ada".into(),
        result: Err(scripted_failure()),
    });
    assert!(app.status.is_none(), "logged, not shown");
    let id = app.current.clone().unwrap();
    app.on_event(Ev::Messages {
        chat_id: id,
        fetch: Fetch::Newest { quiet: false },
        result: Ok(Page {
            messages: vec![msg("9998", 0)],
            older: None,
        }),
    });
    ticks(&mut app, 5);
    assert_eq!(demo.read_marks().len(), 1, "the pause is not over");
    app.read.set_paused_until(ago(1));
    ticks(&mut app, 3);
    assert_eq!(demo.read_marks().len(), 2);
}

#[test]
fn a_chat_the_service_already_has_as_read_is_not_marked_again() {
    let (mut app, demo) = demo_app();
    // The service's read marker is already past everything in the chat.
    app.chats.edit_items(|items| {
        items
            .iter_mut()
            .find(|c| c.id == "demo-ada")
            .unwrap()
            .last_read = Some(Utc::now() + chrono::Duration::days(1));
    });
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    ticks(&mut app, 5);
    assert!(demo.read_marks().is_empty());
}
#[test]
fn the_help_can_be_scrolled_on_a_short_terminal_and_any_other_key_closes_it() {
    let (mut app, _) = standard_app();
    crate::ui::render_to_string(&mut app, 120, 24);
    press(&mut app, KeyCode::F(1), KeyModifiers::NONE);
    let top = crate::ui::render_to_string(&mut app, 120, 24);
    assert!(
        top.contains("Everywhere") && !top.contains("Message box"),
        "{top}"
    );
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    let bottom = crate::ui::render_to_string(&mut app, 120, 24);
    assert!(
        bottom.contains("Message box") && bottom.contains("any other key closes it"),
        "{bottom}"
    );
    assert!(!bottom.contains("Everywhere"));
    press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::Help(0));
    // The scroll position cannot run past the end.
    let most =
        crate::ui::help_lines(Keymap::Standard).len() - crate::ui::help_rows(Keymap::Standard, 24);
    for _ in 0..100 {
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    assert_eq!(app.overlay, Overlay::Help(most));
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::Help(most - 1));
    press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::None);
}
#[test]
fn the_emoji_picker_keeps_the_selected_emoji_in_view_on_a_short_terminal() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    ctrl(&mut app, 'e');
    // Go down to the last emoji of the list; the grid has far more rows than a 14-row terminal can show.
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    let last = emoji::catalog().last().unwrap().emoji.clone();
    let screen = crate::ui::render_to_string(&mut app, 100, 14);
    assert!(
        screen.contains(&last),
        "the selected emoji is on screen:\n{screen}"
    );
    assert!(screen.contains("type to search"), "{screen}");
}
#[test]
fn an_emoji_with_a_presentation_selector_keeps_it_when_the_message_box_is_drawn() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    app.editor.set_text("a ☝\u{FE0F} ❤\u{FE0F} 👨\u{200D}💻 b");
    crate::ui::render_to_string(&mut app, 100, 30);
    let drawn: String = app
        .view
        .editor_rows
        .lines
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
        .collect();
    assert!(
        drawn.contains("☝\u{FE0F}")
            && drawn.contains("❤\u{FE0F}")
            && drawn.contains("👨\u{200D}💻"),
        "{drawn:?}"
    );
}
/// A service whose sign-in has lapsed: the lists fail until `sign_in_again` succeeds.
struct Lapsed {
    inner: DemoBackend,
    signed_in: std::sync::atomic::AtomicBool,
    can_sign_in_again: bool,
    sign_in_works: bool,
    fetches: std::sync::atomic::AtomicUsize,
    /// The presence service refuses what it is asked (a tenant that does not grant its scope), whatever the sign-in.
    presence_refused: std::sync::atomic::AtomicBool,
    /// The backend says it is renewing its sign-in by itself (a headless browser, for Teams web).
    renewing: std::sync::atomic::AtomicBool,
}

impl Lapsed {
    fn new(can_sign_in_again: bool, sign_in_works: bool) -> Arc<Self> {
        Arc::new(Self {
            inner: DemoBackend::instant(),
            signed_in: std::sync::atomic::AtomicBool::new(true),
            can_sign_in_again,
            sign_in_works,
            fetches: std::sync::atomic::AtomicUsize::new(0),
            presence_refused: std::sync::atomic::AtomicBool::new(false),
            renewing: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn refuse_presence(&self) {
        self.presence_refused
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The service stops accepting the sign-in.
    fn lapse(&self) {
        self.signed_in
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    fn fetches(&self) -> usize {
        self.fetches.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn gate(&self) -> Result<(), Error> {
        self.fetches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.signed_in.load(std::sync::atomic::Ordering::SeqCst) {
            Ok(())
        } else {
            Err(Error::Auth(teams_client::AuthError::NotSignedIn))
        }
    }
}

impl Backend for Lapsed {
    fn label(&self) -> String {
        self.inner.label()
    }
    fn renewing_sign_in(&self) -> bool {
        self.renewing.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn me(&self) -> Result<Me, Error> {
        self.inner.me()
    }
    fn chats(&self) -> Result<Vec<Chat>, Error> {
        self.gate()?;
        self.inner.chats()
    }
    fn find_people(&self, q: &str) -> Result<Vec<Contact>, Error> {
        self.inner.find_people(q)
    }
    fn open_chat(&self, who: &Contact) -> Result<Chat, Error> {
        self.inner.open_chat(who)
    }
    fn messages(&self, id: &str, older: Option<&str>) -> Result<Page, Error> {
        self.gate()?;
        self.inner.messages(id, older)
    }
    fn send(
        &self,
        id: &str,
        html: &str,
        m: &[teams_client::OutMention],
        reply_to: Option<&teams_client::ReplyTarget>,
    ) -> Result<Msg, Error> {
        self.inner.send(id, html, m, reply_to)
    }
    fn can_presence(&self) -> bool {
        self.presence_refused
            .load(std::sync::atomic::Ordering::SeqCst)
    }
    fn can_set_status(&self) -> bool {
        self.presence_refused
            .load(std::sync::atomic::Ordering::SeqCst)
    }
    fn set_status(&self, _: Option<teams_client::Availability>) -> Result<(), Error> {
        Err(Error::Auth(teams_client::AuthError::NotSignedIn))
    }
    fn report_activity(&self, _: bool) -> Result<(), Error> {
        Err(Error::Auth(teams_client::AuthError::NotSignedIn))
    }
    fn presence(
        &self,
        _ids: &[String],
    ) -> Result<std::collections::HashMap<String, teams_client::Presence>, Error> {
        // What a 401 for a scope the tenant does not grant looks like to the app.
        Err(Error::Auth(teams_client::AuthError::NotSignedIn))
    }
    fn can_sign_in_again(&self) -> bool {
        self.can_sign_in_again
    }
    fn sign_in_again(&self) -> Result<(), Error> {
        if self.sign_in_works {
            self.signed_in
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        } else {
            Err(Error::Auth(teams_client::AuthError::TimedOut))
        }
    }
    fn serves_image(&self, url: &str) -> bool {
        self.inner.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        self.inner.image(url)
    }
}

/// A service whose list names the people of a group or meeting chat only when asked, as Teams does for a chat that has a
/// name of its own.
struct Unrostered {
    inner: DemoBackend,
    asked: std::sync::atomic::AtomicUsize,
}

impl Backend for Unrostered {
    fn label(&self) -> String {
        self.inner.label()
    }
    fn me(&self) -> Result<Me, Error> {
        self.inner.me()
    }
    fn chats(&self) -> Result<Vec<Chat>, Error> {
        let mut chats = self.inner.chats()?;
        for chat in &mut chats {
            if chat.kind != teams_client::ChatKind::OneOnOne && chat.topic.is_some() {
                chat.members.clear();
            }
        }
        Ok(chats)
    }
    fn members(&self, chat_id: &str) -> Result<Vec<teams_client::Member>, Error> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let chats = self.inner.chats()?;
        chats
            .into_iter()
            .find(|c| c.id == chat_id)
            .map(|c| c.members)
            .ok_or(Error::Unsupported {
                operation: "read chat members",
                detail: "unknown chat",
            })
    }
    fn find_people(&self, q: &str) -> Result<Vec<Contact>, Error> {
        self.inner.find_people(q)
    }
    fn open_chat(&self, who: &Contact) -> Result<Chat, Error> {
        self.inner.open_chat(who)
    }
    fn messages(&self, id: &str, older: Option<&str>) -> Result<Page, Error> {
        self.inner.messages(id, older)
    }
    fn send(
        &self,
        id: &str,
        html: &str,
        m: &[teams_client::OutMention],
        reply_to: Option<&teams_client::ReplyTarget>,
    ) -> Result<Msg, Error> {
        self.inner.send(id, html, m, reply_to)
    }
    fn serves_image(&self, url: &str) -> bool {
        self.inner.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        self.inner.image(url)
    }
}

#[test]
fn a_named_group_chat_shows_its_people_under_the_title_once_the_roster_is_asked_for() {
    let backend = Arc::new(Unrostered {
        inner: DemoBackend::instant(),
        asked: std::sync::atomic::AtomicUsize::new(0),
    });
    let (mut app, _) = App::for_test(backend.clone());
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-platform");
    let before = crate::ui::render_to_string(&mut app, 120, 30);
    assert!(
        !before.contains("4 people"),
        "no roster yet, so nothing to list:\n{before}"
    );
    pump(&mut app, |a| {
        a.current_chat().is_some_and(|c| !a.attendees(c).is_empty())
    });
    let screen = crate::ui::render_to_string(&mut app, 120, 30);
    let line = screen
        .lines()
        .find(|l| l.contains("people"))
        .expect("the attendee line");
    assert!(
        line.contains("Ada") && line.contains("4 people"),
        "{line}\n{screen}"
    );
    assert!(
        !line.contains(&app.me.as_ref().unwrap().name),
        "you are not listed among the others: {line}"
    );
    // Asked once, however many ticks follow, since everyone has a name.
    for _ in 0..10 {
        app.on_tick();
    }
    assert_eq!(backend.asked.load(std::sync::atomic::Ordering::SeqCst), 1);
}

fn lapsed_app(backend: &Arc<Lapsed>) -> App {
    lapsed_app_and_fakes(backend).0
}

fn lapsed_app_and_fakes(backend: &Arc<Lapsed>) -> (App, Fakes) {
    let (mut app, fakes) = App::for_test(backend.clone());
    app.set_keymap(Keymap::Standard);
    app.start();
    (app, fakes)
}

/// An app on the demo backend that has loaded its chats and who it is, with the bell in `mode`.
fn bell_app(mode: crate::bell::BellMode) -> App {
    let mut app = app();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.set_bell_mode(mode);
    assert!(!app.take_bell(), "what was there at the start is not news");
    app
}

/// The chat list as it is, with the newest message of one chat replaced by one that has just arrived from `from`.
fn list_with_a_new_message_from(app: &App, chat_id: &str, from: &str) -> Vec<Chat> {
    let mut items = app.chats.items().to_vec();
    let chat = items.iter_mut().find(|c| c.id == chat_id).expect("chat");
    let preview = chat.preview.as_mut().expect("a preview");
    preview.created = Utc::now() + chrono::Duration::minutes(1);
    preview.from_id = Some(from.to_string());
    preview.automated = false;
    items
}

#[test]
fn a_new_message_from_someone_else_rings_the_bell_once_and_your_own_does_not() {
    use crate::bell::BellMode;
    let mut app = bell_app(BellMode::Always);
    let list = list_with_a_new_message_from(&app, "demo-grace", "someone");
    app.on_event(Ev::Chats(Ok(list.clone())));
    assert!(app.take_bell());
    assert!(!app.take_bell(), "once");
    // The same list again is not news.
    app.on_event(Ev::Chats(Ok(list)));
    assert!(!app.take_bell());
    // Nor is a message you wrote yourself, on another device say.
    let own = list_with_a_new_message_from(&app, "demo-ada", app.me_id());
    app.on_event(Ev::Chats(Ok(own)));
    assert!(!app.take_bell());
}

#[test]
fn the_bell_is_silent_unless_asked_for_and_in_background_mode_only_while_the_terminal_is_behind() {
    use crate::bell::BellMode;
    let mut app = bell_app(BellMode::Off);
    let list = list_with_a_new_message_from(&app, "demo-grace", "someone");
    app.on_event(Ev::Chats(Ok(list)));
    assert!(!app.take_bell(), "off");

    let mut app = bell_app(BellMode::Background);
    app.set_focused(true);
    let list = list_with_a_new_message_from(&app, "demo-grace", "someone");
    app.on_event(Ev::Chats(Ok(list)));
    assert!(!app.take_bell(), "the terminal is in front");
    app.set_focused(false);
    let list = list_with_a_new_message_from(&app, "demo-ada", "someone");
    app.on_event(Ev::Chats(Ok(list)));
    assert!(app.take_bell(), "the terminal is behind other windows");
}

#[test]
fn a_new_message_in_the_open_chat_rings_when_its_poll_finds_it_and_a_chat_just_opened_does_not() {
    use crate::bell::BellMode;
    let mut app = bell_app(BellMode::Always);
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    let id = app.current.clone().expect("a chat is open");
    let page = |m: Msg| Ev::Messages {
        chat_id: id.clone(),
        fetch: Fetch::Newest { quiet: true },
        result: Ok(teams_client::Page {
            messages: vec![m],
            older: None,
        }),
    };
    // Someone else's message arrives.
    app.on_event(page(msg("new-from-them", -2)));
    assert!(app.take_bell());
    // The same one found again, and one of your own, do not ring.
    app.on_event(page(msg("new-from-them", -2)));
    let mut mine = msg("new-from-me", -3);
    mine.from_id = Some(app.me_id().to_string());
    app.on_event(page(mine));
    assert!(!app.take_bell());
    // A chat opened for the first time only sets the starting point, however recent its messages are.
    let other = app
        .chats
        .items()
        .iter()
        .map(|c| c.id.clone())
        .find(|c| *c != id)
        .expect("another chat");
    app.select_chat(&other);
    app.on_event(Ev::Messages {
        chat_id: other,
        fetch: Fetch::Newest { quiet: false },
        result: Ok(teams_client::Page {
            messages: vec![msg("just-arrived-before-i-looked", -1)],
            older: None,
        }),
    });
    assert!(!app.take_bell());
}

/// The text of a long single line that wraps over several rows of the message box.
fn long_line() -> String {
    "word ".repeat(70)
}

#[test]
fn up_and_down_walk_the_rows_of_one_long_wrapped_line_and_keep_the_column() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    app.editor.set_text(&long_line());
    crate::ui::render_to_string(&mut app, 100, 40);
    let spans = app.view.editor_rows.spans.clone();
    assert!(spans.len() >= 3, "the line wraps: {} rows", spans.len());
    assert!(
        spans.iter().all(|s| s.line == 0),
        "it is one line of the text"
    );
    let end = app.editor.cursor();
    assert_eq!(end.0, 0);
    let last = spans.len() - 1;

    // Up goes one drawn row, to the same column of it; the text has still only the one line.
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    let up = app.editor.cursor();
    assert_eq!(up.0, 0);
    let here_in_row = end.1 - spans[last].first;
    assert_eq!(
        up.1,
        spans[last - 1].first + here_in_row,
        "{end:?} -> {up:?}"
    );
    crate::ui::render_to_string(&mut app, 100, 40);
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert!(app.editor.cursor().1 < up.1);
    // Back down to where it started (the column was kept), then once more: nowhere further, the end of the text.
    crate::ui::render_to_string(&mut app, 100, 40);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    crate::ui::render_to_string(&mut app, 100, 40);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.editor.cursor(), end);
    crate::ui::render_to_string(&mut app, 100, 40);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.editor.cursor(), end, "already on the last row");
    // Up from the first row goes to the start of the text, as it did.
    for _ in 0..last {
        crate::ui::render_to_string(&mut app, 100, 40);
        press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    }
    crate::ui::render_to_string(&mut app, 100, 40);
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.editor.cursor(), (0, 0));
    assert_eq!(app.editor.text(), long_line(), "nothing was typed");
}

#[test]
fn shift_with_up_or_down_selects_across_the_rows_of_a_wrapped_line() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    app.editor.set_text(&long_line());
    crate::ui::render_to_string(&mut app, 100, 40);
    let end = app.editor.cursor();
    press(&mut app, KeyCode::Up, KeyModifiers::SHIFT);
    // From one row above (the same column) to the old cursor; the selection's end is inclusive.
    let (start, finish, linewise) = app.editor.selection().expect("a selection");
    assert!(!linewise);
    assert_eq!((start.0, finish.0), (0, 0));
    assert!(start.1 < end.1, "{start:?} {finish:?} {end:?}");
    assert_eq!(finish.1 + 1, end.1);
    // Plain Down ends the selection.
    crate::ui::render_to_string(&mut app, 100, 40);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert!(app.editor.selection().is_none());
}

#[test]
fn text_with_several_lines_still_moves_a_line_at_a_time_and_a_changed_text_falls_back_to_lines() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    app.editor
        .set_text("first line\nsecond line is longer\nthird");
    crate::ui::render_to_string(&mut app, 100, 40);
    assert_eq!(app.editor.cursor(), (2, 5));
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.editor.cursor(), (1, 5));
    crate::ui::render_to_string(&mut app, 100, 40);
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.editor.cursor(), (0, 5));
    // Typing before a frame is drawn leaves the layout out of date: the editor moves by lines, and does not guess.
    app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.editor.cursor().0, 1);
}

#[test]
fn in_vim_the_arrows_in_insert_mode_and_j_k_in_normal_mode_walk_the_rows_too() {
    let (mut app, _) = app_and_fakes();
    app.focus = Focus::Editor;
    app.editor.set_text(&long_line());
    app.editor.set_mode(Mode::Insert);
    crate::ui::render_to_string(&mut app, 100, 40);
    let end = app.editor.cursor();
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    let up = app.editor.cursor();
    assert!(up.0 == 0 && up.1 < end.1, "{end:?} -> {up:?}");
    // Normal mode: k and j.
    app.editor.set_mode(Mode::Normal);
    crate::ui::render_to_string(&mut app, 100, 40);
    let normal_at = app.editor.cursor();
    app.on_key(key('k'));
    let k = app.editor.cursor();
    assert!(k.0 == 0 && k.1 < normal_at.1, "{normal_at:?} -> {k:?}");
    crate::ui::render_to_string(&mut app, 100, 40);
    app.on_key(key('j'));
    assert_eq!(
        app.editor.cursor(),
        normal_at,
        "j returns to the column k left"
    );
    // With an operator waiting, the motion is the editor's own, by lines: `dk` on the only line of the text has no
    // line above to take, and a row move would instead have deleted from the cursor to the row above.
    crate::ui::render_to_string(&mut app, 100, 40);
    app.on_key(key('d'));
    app.on_key(key('k'));
    assert_eq!(app.editor.text(), long_line());
}

/// An app on the demo backend whose first availability lookup is due.
fn presence_app() -> App {
    let mut app = app();
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.presences.sched.set_last(ago(10));
    app
}

#[test]
fn availability_is_asked_for_and_drawn_beside_one_to_one_chats_and_in_the_header() {
    let mut app = presence_app();
    pump(&mut app, |a| !a.presences.known.is_empty());
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    // The open chat is Ada's, who is available: in the header with words...
    let header = screen
        .lines()
        .find(|l| l.contains("Ada Lovelace") && l.contains("direct"))
        .unwrap_or_else(|| panic!("a header line:\n{screen}"));
    assert!(
        header.contains("🟢") && header.contains("Available"),
        "{header}"
    );
    // ...and in front of the name of each 1:1 chat in the list whose person the service said something about (the demo's
    // other people are in group chats, which have none). The header has the name first, so a line with the mark before
    // the name is a list row.
    for (mark, name) in [("🟢", "Ada Lovelace"), ("🔴", "Grace Hopper")] {
        let row = screen
            .lines()
            .find(|l| matches!((l.find(mark), l.find(name)), (Some(m), Some(n)) if m < n))
            .unwrap_or_else(|| panic!("{mark} in front of {name} in the list:\n{screen}"));
        assert!(
            row.find(mark).unwrap() < 40,
            "in the list, not the conversation: {row}"
        );
    }
    // Every name starts in the same column, with a mark or without (cells, so a wide mark counts for two: the dump
    // writes the second one as a space).
    let column = |name: &str| {
        screen
            .lines()
            .find(|l| l.find(name).is_some_and(|i| l[..i].chars().count() < 20))
            .map(|l| l[..l.find(name).unwrap()].chars().count())
            .unwrap_or_else(|| panic!("{name} in the list:\n{screen}"))
    };
    let with_mark = column("Ada Lovelace");
    assert_eq!(column("Grace Hopper"), with_mark);
    assert_eq!(
        column("Platform Team"),
        with_mark,
        "a group chat has a blank in the mark's place"
    );
    // A group chat has no one person to show.
    let chat = app
        .chats
        .items()
        .iter()
        .find(|c| c.kind == teams_client::ChatKind::Group);
    if let Some(group) = chat {
        assert!(app.presence_of(group).is_none());
    }
}

/// An app on a demo backend we keep a handle to, reporting that you are at the keyboard (`away_after`).
fn reporting_app(away_after: crate::status::AwayAfter) -> (App, Arc<DemoBackend>) {
    let backend = Arc::new(DemoBackend::instant());
    let (mut app, _) = App::for_test(backend.clone());
    app.set_keymap(Keymap::Standard);
    app.set_activity(true, away_after);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    (app, backend)
}

#[test]
fn being_at_the_keyboard_is_reported_and_going_idle_is_said_once_and_coming_back_again() {
    use crate::status::AwayAfter;
    use std::time::Duration;
    let (mut app, backend) = reporting_app(AwayAfter::Minutes(5));
    pump(&mut app, |_| backend.activity_reports() == [true]);
    // Nothing more while nothing changes.
    for _ in 0..20 {
        app.on_tick();
    }
    assert_eq!(backend.activity_reports(), [true]);
    // Ten minutes without a key: idle, said once.
    app.own.reporter.rewind(Duration::from_secs(10));
    app.last_input = ago(600);
    pump(&mut app, |_| backend.activity_reports() == [true, false]);
    app.own.reporter.rewind(Duration::from_secs(600));
    for _ in 0..20 {
        app.on_tick();
    }
    assert_eq!(
        backend.activity_reports(),
        [true, false],
        "idle is not repeated"
    );
    // A key: back.
    app.last_input = Instant::now();
    app.own.reporter.rewind(Duration::from_secs(10));
    pump(&mut app, |_| {
        backend.activity_reports() == [true, false, true]
    });
}

#[test]
fn never_away_reports_active_however_long_nothing_is_pressed() {
    use crate::status::AwayAfter;
    use std::time::Duration;
    let (mut app, backend) = reporting_app(AwayAfter::Never);
    app.last_input = ago(3 * 24 * 3600);
    pump(&mut app, |_| backend.activity_reports() == [true]);
    app.own.reporter.rewind(Duration::from_secs(130));
    pump(&mut app, |_| backend.activity_reports() == [true, true]);
    assert!(!backend.activity_reports().contains(&false));
}

#[test]
fn nothing_is_reported_when_it_is_switched_off_or_the_program_only_looks() {
    use crate::status::AwayAfter;
    let (mut app, backend) = reporting_app(AwayAfter::Minutes(5));
    pump(&mut app, |_| !backend.activity_reports().is_empty());
    let (mut off, backend_off) = reporting_app(AwayAfter::Minutes(5));
    off.set_activity(false, AwayAfter::Minutes(5));
    let (mut dump, backend_dump) = reporting_app(AwayAfter::Minutes(5));
    dump.read_only = true;
    for _ in 0..30 {
        off.on_tick();
        dump.on_tick();
    }
    // The first tick of `reporting_app` may have reported before the switch; what matters is that nothing grows.
    let before = (
        backend_off.activity_reports(),
        backend_dump.activity_reports(),
    );
    off.last_input = ago(3600);
    dump.last_input = ago(3600);
    for _ in 0..30 {
        off.on_tick();
        dump.on_tick();
    }
    assert_eq!(
        (
            backend_off.activity_reports(),
            backend_dump.activity_reports()
        ),
        before
    );
    assert!(!dump.can_set_status(), "a dump cannot set a status either");
}

#[test]
fn the_dialog_sets_a_status_which_is_shown_in_the_header_and_reset_gives_it_up() {
    use crate::status::AwayAfter;
    let (mut app, backend) = reporting_app(AwayAfter::Minutes(5));
    press(&mut app, KeyCode::F(9), KeyModifiers::NONE);
    assert!(matches!(app.overlay, Overlay::Status { .. }));
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    for expected in [
        "Set your status",
        "Do not disturb",
        "Reset status",
        "Away after 5 minutes",
        // The ends of the help lines, which a box too narrow for them cuts off.
        "8 or a: away time",
        "away_after keeps it",
    ] {
        assert!(screen.contains(expected), "{expected}:\n{screen}");
    }
    // The away time is the last row of the same list: the line right under "Reset status".
    let rows: Vec<&str> = screen.lines().collect();
    let reset = rows
        .iter()
        .position(|l| l.contains("Reset status"))
        .unwrap();
    assert!(rows[reset + 1].contains("Away after 5 minutes"), "{screen}");
    // Also in a small terminal, and with the longest timeout (a longer line).
    app.run_command("status away-after 1440");
    let narrow = crate::ui::render_to_string(&mut app, 80, 24);
    for expected in ["away_after keeps it", "Away after 1440 minutes"] {
        assert!(narrow.contains(expected), "{expected}:\n{narrow}");
    }
    app.run_command("status away-after 5");
    // Down to Busy, Enter.
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::None);
    pump(&mut app, |_| {
        backend.chosen_status() == Some(teams_client::Availability::Busy)
    });
    pump(&mut app, |a| {
        a.own_presence()
            .is_some_and(|p| p.availability == teams_client::Availability::Busy)
    });
    let header = crate::ui::render_to_string(&mut app, 120, 40)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    assert!(
        header.contains("🔴"),
        "your own status is in the header: {header}"
    );
    // The command does the same, and the number keys jump.
    app.run_command("status dnd");
    pump(&mut app, |_| {
        backend.chosen_status() == Some(teams_client::Availability::DoNotDisturb)
    });
    app.run_command("status reset");
    pump(&mut app, |_| backend.chosen_status().is_none());
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("reset")),
        "{:?}",
        app.status
    );
    press(&mut app, KeyCode::F(9), KeyModifiers::NONE);
    press(&mut app, KeyCode::Char('2'), KeyModifiers::NONE);
    pump(&mut app, |_| {
        backend.chosen_status() == Some(teams_client::Availability::Busy)
    });
}

#[test]
fn the_away_time_is_stepped_in_the_dialog_without_leaving_it_or_setting_a_status() {
    use crate::status::AwayAfter::{Minutes, Never};
    let (mut app, backend) = reporting_app(Minutes(5));
    pump(&mut app, |_| !backend.activity_reports().is_empty());
    press(&mut app, KeyCode::F(9), KeyModifiers::NONE);
    // `a` steps it from anywhere in the dialog; the dialog stays open and no status is chosen.
    press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
    assert_eq!(app.away_after(), Minutes(10));
    assert!(matches!(app.overlay, Overlay::Status { .. }));
    // Down to its row (the eighth), then the arrows change it either way.
    for _ in 0..7 {
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    assert_eq!(app.overlay, Overlay::Status { sel: 7 });
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(app.away_after(), Minutes(15));
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(app.away_after(), Minutes(5));
    // One step the short way round is never away; the dialog says so, and Enter on the row steps on (and wraps).
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(app.away_after(), Never);
    let screen = crate::ui::render_to_string(&mut app, 100, 30);
    assert!(screen.contains("Never away"), "{screen}");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.away_after(), Minutes(5));
    // `8` jumps to the row and steps it.
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    press(&mut app, KeyCode::Char('8'), KeyModifiers::NONE);
    assert_eq!(app.away_after(), Minutes(10));
    assert_eq!(app.overlay, Overlay::Status { sel: 7 });
    assert_eq!(backend.chosen_status(), None, "nothing was set as a status");
    // Escape closes it, and what was chosen holds: with never, idle is no longer reported.
    for _ in 0..4 {
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
    }
    assert_eq!(app.away_after(), Never);
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::None);
    app.last_input = ago(3600);
    app.own.reporter.rewind(std::time::Duration::from_secs(130));
    pump(&mut app, |_| {
        backend.activity_reports().last() == Some(&true)
    });
    assert!(!backend.activity_reports().contains(&false));
}

#[test]
fn the_status_command_changes_how_long_before_away_for_the_session_and_says_how_it_is_used() {
    use crate::status::AwayAfter;
    let (mut app, _) = reporting_app(AwayAfter::Minutes(5));
    app.run_command("status away-after 20");
    assert_eq!(app.away_after(), AwayAfter::Minutes(20));
    app.run_command("status away-after never");
    assert_eq!(app.away_after(), AwayAfter::Never);
    app.run_command("status away-after soon");
    assert_eq!(
        app.away_after(),
        AwayAfter::Never,
        "a bad one changes nothing"
    );
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| m.contains("usage") && *err),
        "{:?}",
        app.status
    );
    app.run_command("status sleepy");
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("usage"))
    );
}

#[test]
fn a_service_that_refuses_reports_and_choices_is_said_once_and_is_not_a_lost_sign_in() {
    use crate::status::AwayAfter;
    let backend = Lapsed::new(true, true);
    backend.refuse_presence();
    let mut app = lapsed_app(&backend);
    app.set_activity(true, AwayAfter::Minutes(5));
    pump(&mut app, |a| a.chats.loaded());
    pump(&mut app, |a| a.own.told);
    assert_eq!(app.sign_in, SignIn::Fine);
    app.run_command("status busy");
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(m, _, err)| m.contains("cannot set your status") && *err)
    });
    assert_eq!(app.sign_in, SignIn::Fine);
}

#[test]
fn availability_turned_off_is_neither_asked_for_nor_drawn() {
    let mut app = presence_app();
    app.set_presence_style(crate::presence::PresenceStyle::Off);
    for _ in 0..20 {
        app.on_tick();
    }
    assert!(app.presences.known.is_empty() && !app.presences.in_flight);
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(!screen.contains("🟢") && !screen.contains("🔴"), "{screen}");
}

#[test]
fn a_refused_presence_request_is_said_once_and_never_read_as_a_lost_sign_in() {
    let backend = Lapsed::new(true, true);
    backend.refuse_presence();
    let mut app = lapsed_app(&backend);
    pump(&mut app, |a| a.chats.loaded());
    app.presences.sched.set_last(ago(10));
    pump(&mut app, |a| a.presences.told);
    assert_eq!(app.sign_in, SignIn::Fine, "a side call is not the sign-in");
    let status = app.status.clone().map(|(m, _, _)| m).unwrap_or_default();
    assert!(status.contains("availability not shown"), "{status}");
    assert_eq!(app.presences.sched.fails(), 1);
    // It is not asked again straight away, and the failure is not announced a second time.
    app.status = None;
    for _ in 0..30 {
        app.on_tick();
    }
    assert!(!app.presences.in_flight);
    assert!(
        !app.status
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("availability"))
    );
}

#[test]
fn f6_on_a_working_sign_in_asks_first_and_a_second_press_means_it() {
    let backend = Lapsed::new(true, true);
    let mut app = lapsed_app(&backend);
    pump(&mut app, |a| a.chats.loaded());
    assert_eq!(app.sign_in, SignIn::Fine);

    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    assert_eq!(
        app.sign_in,
        SignIn::Fine,
        "no browser for an accidental key"
    );
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("press F6 again")),
        "{:?}",
        app.status
    );
    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    assert!(
        matches!(app.sign_in, SignIn::Waiting { .. }),
        "the second press goes ahead"
    );
    pump(&mut app, |a| a.sign_in == SignIn::Fine);

    // The question is forgotten once answered: asking again starts over.
    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    assert_eq!(app.sign_in, SignIn::Fine);
    // And a window that has run out does not count.
    app.sign_in_asked = Instant::now().checked_sub(Duration::from_secs(60));
    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    assert_eq!(app.sign_in, SignIn::Fine, "too late: it asks again");
}

#[test]
fn a_lapsed_sign_in_stops_the_fetching_says_so_and_signing_in_again_resumes_it_with_the_draft_intact()
 {
    let backend = Lapsed::new(true, true);
    let mut app = lapsed_app(&backend);
    pump(&mut app, |a| a.chats.loaded());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Editor;
    app.editor.set_text("half a thought");
    // The next fetch finds the sign-in gone.
    backend.lapse();
    app.run_command("refresh");
    pump(&mut app, |a| matches!(a.sign_in, SignIn::Expired { .. }));
    let screen = crate::ui::render_to_string(&mut app, 120, 30);
    assert!(screen.contains("Press F6 to sign in again"), "{screen}");

    // Nothing more is asked of the service while the sign-in is gone.
    let before = backend.fetches();
    for _ in 0..30 {
        app.on_tick();
    }
    assert_eq!(backend.fetches(), before);
    app.run_command("refresh");
    assert_eq!(backend.fetches(), before, "not even a manual refresh");

    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    assert!(matches!(app.sign_in, SignIn::Waiting { .. }));
    pump(&mut app, |a| a.sign_in == SignIn::Fine);
    assert_eq!(
        app.overlay,
        Overlay::None,
        "the popup goes when the sign-in is back"
    );
    pump(&mut app, |a| a.chats.loaded());
    assert_eq!(app.editor.text(), "half a thought");
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("signed in again"))
    );
    assert!(backend.fetches() > before, "fetching resumed");
}

#[test]
fn scrolling_to_the_top_while_signed_out_does_not_ask_the_service_for_an_older_page() {
    let backend = Lapsed::new(true, true);
    let mut app = lapsed_app(&backend);
    pump(&mut app, |a| a.chats.loaded());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    // The demo backend never offers an older page on its own; give this chat one to fetch, as a real chat
    // usually has, so the bug (a scroll-triggered fetch skipping the sign-in gate every other fetch path honours)
    // has something to actually dispatch.
    app.states.get_mut("demo-ada").unwrap().older = Some("cursor".into());
    backend.lapse();
    app.run_command("refresh");
    pump(&mut app, |a| matches!(a.sign_in, SignIn::Expired { .. }));

    let before = backend.fetches();
    app.goto_msg(false); // Home: jump to the top of the conversation
    assert_eq!(
        backend.fetches(),
        before,
        "reaching the top of the conversation while signed out must not dispatch a real request"
    );
}

#[test]
fn a_sign_in_that_does_not_finish_leaves_the_banner_and_can_be_tried_again() {
    let backend = Lapsed::new(true, false);
    backend.lapse();
    let mut app = lapsed_app(&backend);
    pump(&mut app, |a| matches!(a.sign_in, SignIn::Expired { .. }));
    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    pump(&mut app, |a| a.sign_in.failure().is_some());
    assert!(matches!(app.sign_in, SignIn::Expired { .. }));
    let screen = crate::ui::render_to_string(&mut app, 120, 30);
    assert!(
        screen.contains("Sign-in failed") && screen.contains("F6 to try again"),
        "{screen}"
    );
    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    assert!(matches!(app.sign_in, SignIn::Waiting { .. }), "again");
}

fn after_the_grace_period(app: &mut App) {
    if let Overlay::SignIn { .. } = app.overlay {
        app.overlay = Overlay::SignIn {
            since: Instant::now() - Duration::from_secs(5),
        };
    }
}

#[test]
fn a_retry_failing_again_does_not_rearm_the_popups_grace_period() {
    let backend = Lapsed::new(true, false);
    backend.lapse();
    let mut app = lapsed_app(&backend);
    pump(&mut app, |a| matches!(a.sign_in, SignIn::Expired { .. }));
    after_the_grace_period(&mut app);
    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    assert!(matches!(app.sign_in, SignIn::Waiting { .. }));
    pump(&mut app, |a| a.sign_in.failure().is_some());
    assert!(matches!(app.sign_in, SignIn::Expired { .. }));
    // The popup was already open, showing the previous attempt; reopening it after this new failure must not rearm
    // the "ignore accidental keys" grace period, or reacting to the failure right away gets silently dropped.
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        matches!(app.sign_in, SignIn::Waiting { .. }),
        "Enter right after the failure must not be swallowed by a freshly rearmed grace period"
    );
}

#[test]
fn a_lost_sign_in_opens_a_popup_with_the_reason_that_can_be_copied_and_closed() {
    let backend = Lapsed::new(true, false);
    backend.lapse();
    let (mut app, fakes) = lapsed_app_and_fakes(&backend);
    pump(&mut app, |a| matches!(a.sign_in, SignIn::Expired { .. }));
    assert!(
        matches!(app.overlay, Overlay::SignIn { .. }),
        "it opens by itself"
    );
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains("Your Teams sign-in has expired")
            && screen.contains("Sign in again")
            && screen.contains("Copy details")
            && screen.contains("Close"),
        "{screen}"
    );

    // Keys typed as it opens are not taken as answers (someone may be typing a message).
    app.on_key(key('c'));
    app.on_key(key('q'));
    assert!(matches!(app.overlay, Overlay::SignIn { .. }));
    assert!(fakes.clipboard.get().is_none());
    after_the_grace_period(&mut app);

    // Copy puts the whole story on the clipboard, and the popup stays.
    app.on_key(key('c'));
    let copied = fakes.clipboard.get().expect("copied");
    assert!(copied.contains("Why: not signed in"), "{copied}");
    assert!(matches!(app.overlay, Overlay::SignIn { .. }));

    // Esc closes it; the banner stays.
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.overlay, Overlay::None);
    assert!(!app.sign_in.is_online());

    // Signing in again that fails brings it back, with what went wrong.
    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    pump(&mut app, |a| a.sign_in.failure().is_some());
    assert!(matches!(app.overlay, Overlay::SignIn { .. }));
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains("did not work") && screen.contains("The last attempt failed"),
        "{screen}"
    );
}

#[test]
fn while_the_backend_renews_its_sign_in_the_footer_says_so_and_then_goes_back_to_normal() {
    let backend = Lapsed::new(true, true);
    let (mut app, _fakes) = lapsed_app_and_fakes(&backend);
    pump(&mut app, |a| a.chats.loaded());
    let quiet = crate::ui::render_to_string(&mut app, 140, 40);
    assert!(!quiet.contains("Renewing the Teams sign-in"), "{quiet}");
    backend
        .renewing
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let renewing = crate::ui::render_to_string(&mut app, 140, 40);
    assert!(
        renewing.contains("Renewing the Teams sign-in in the background"),
        "{renewing}"
    );
    backend
        .renewing
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let after = crate::ui::render_to_string(&mut app, 140, 40);
    assert!(!after.contains("Renewing the Teams sign-in"), "{after}");
    // A sign-in that is gone says what to do instead: that message wins over this one.
    let lapsed = Lapsed::new(true, true);
    lapsed.lapse();
    let (mut app, _fakes) = lapsed_app_and_fakes(&lapsed);
    pump(&mut app, |a| matches!(a.sign_in, SignIn::Expired { .. }));
    lapsed
        .renewing
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let gone = crate::ui::render_to_string(&mut app, 140, 40);
    assert!(gone.contains("Press F6"), "{gone}");
    assert!(!gone.contains("Renewing the Teams sign-in"), "{gone}");
}

#[test]
fn the_sign_in_popup_has_a_blank_margin_inside_its_border() {
    let backend = Lapsed::new(true, true);
    backend.lapse();
    let (mut app, _fakes) = lapsed_app_and_fakes(&backend);
    pump(&mut app, |a| matches!(a.sign_in, SignIn::Expired { .. }));
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    let rows: Vec<Vec<char>> = screen.lines().map(|l| l.chars().collect()).collect();
    let top = rows
        .iter()
        .position(|r| r.iter().collect::<String>().contains(" Sign in "))
        .expect("the popup's title row");
    let at = |needle: &str| {
        rows.iter()
            .enumerate()
            .find_map(|(y, r)| {
                let line: String = r.iter().collect();
                line.find(needle)
                    .map(|byte| (y, line[..byte].chars().count()))
            })
            .unwrap_or_else(|| panic!("{needle} not drawn:\n{screen}"))
    };
    let (text_y, text_x) = at("Your Teams sign-in has expired");
    let (button_y, _) = at("Enter  Sign in again");
    let border_x = rows[top].iter().position(|c| *c == '╭').expect("corner");
    assert_eq!(
        text_y,
        top + 2,
        "a blank row under the top border:\n{screen}"
    );
    assert_eq!(text_x, border_x + 3, "two columns in from the border");
    let bottom = (button_y + 1..rows.len())
        .find(|y| rows[*y].contains(&'╰'))
        .expect("bottom border");
    assert_eq!(
        bottom,
        button_y + 2,
        "a blank row above the bottom border:\n{screen}"
    );
}

#[test]
fn the_popups_buttons_can_be_clicked() {
    let backend = Lapsed::new(true, true);
    backend.lapse();
    let (mut app, fakes) = lapsed_app_and_fakes(&backend);
    pump(&mut app, |a| matches!(a.sign_in, SignIn::Expired { .. }));
    crate::ui::render_to_string(&mut app, 120, 40);
    let g = app.view.geometry.clone();
    let plan = crate::sign_in_modal::plan(
        Rect::new(0, 0, g.header.width, g.panel.bottom()),
        &app.sign_in,
    );
    let click_on = |app: &mut App, i: usize| {
        let r = plan.buttons[i].1;
        app.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r.x + 1,
            row: r.y,
            modifiers: KeyModifiers::NONE,
        });
    };
    // Too soon after it opened by itself: ignored.
    click_on(&mut app, 2);
    assert!(matches!(app.overlay, Overlay::SignIn { .. }));
    after_the_grace_period(&mut app);
    // Clicking beside the buttons does nothing.
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    assert!(matches!(app.overlay, Overlay::SignIn { .. }));
    click_on(&mut app, 1);
    assert!(fakes.clipboard.get().is_some());
    click_on(&mut app, 0);
    assert!(matches!(app.sign_in, SignIn::Waiting { .. }));
    pump(&mut app, |a| a.sign_in == SignIn::Fine);
    assert_eq!(app.overlay, Overlay::None, "signing in again closes it");
}

#[test]
fn a_lost_sign_in_reads_short_in_the_panes_and_points_at_f6() {
    let expired = Error::Auth(teams_client::AuthError::Expired {
        code: "invalid_grant".into(),
        renewal: Box::new(Error::Auth(teams_client::AuthError::RenewalPaused)),
    });
    assert_eq!(
        describe_running(&expired),
        "signed out: press F6 to sign in again"
    );
    assert!(describe_running(&scripted_failure()).len() > 5);
}

#[test]
fn a_service_that_cannot_sign_in_again_keeps_the_old_advice() {
    let backend = Lapsed::new(false, false);
    backend.lapse();
    let mut app = lapsed_app(&backend);
    for _ in 0..10 {
        app.on_tick();
    }
    assert_eq!(app.sign_in, SignIn::Fine);
    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("cannot sign in again"))
    );
    assert!(
        describe(&Error::Auth(teams_client::AuthError::NotSignedIn)).contains("vtteams logout")
    );
}
#[test]
fn a_scheduled_refresh_of_what_is_showing_is_silent_and_what_was_asked_for_is_not() {
    let mut app = loaded_app();
    let id = app.current.clone().unwrap();
    assert!(!app.is_busy());

    // The poll the schedule starts: in flight, but nothing to see.
    app.states
        .get_mut(&id)
        .unwrap()
        .sched
        .set_last(ago(10 * 60));
    app.chats.sched.set_last(ago(10 * 60));
    app.on_tick();
    assert!(
        app.states[&id].is_fetching() || app.chats.is_fetching(),
        "something was fetched"
    );
    assert!(!app.is_busy(), "and nothing is announced");
    assert!(!app.states[&id].shows_loading());
    pump(&mut app, |a| a.settled());

    // The same fetches when asked for, or for a chat that is not yet showing anything, are announced.
    app.refresh_chats();
    assert!(app.is_busy());
    pump(&mut app, |a| a.settled());
    assert!(app.load_messages(&id, false));
    assert!(app.is_busy() && app.states[&id].shows_loading());
    pump(&mut app, |a| a.settled());
    let fresh = ChatState::new();
    assert!(
        !fresh.loaded && !fresh.shows_loading(),
        "nothing in flight yet"
    );
    app.states.get_mut(&id).unwrap().loaded = false;
    app.states
        .get_mut(&id)
        .unwrap()
        .sched
        .set_last(ago(10 * 60));
    app.on_tick();
    assert!(app.is_busy(), "a first load is announced");
}

#[test]
fn settled_waits_for_quiet_fetches_including_a_chat_that_is_no_longer_selected() {
    let mut app = loaded_app();
    let id = app.current.clone().unwrap();
    assert!(app.start_message_fetch(&id, Fetch::Newest { quiet: true }));
    assert!(!app.is_busy(), "quiet work has no spinner");
    assert!(!app.settled(), "the message request is still in flight");
    let other = app
        .chats
        .items()
        .iter()
        .find(|c| c.id != id)
        .unwrap()
        .id
        .clone();
    app.select_chat(&other);
    assert!(!app.is_busy());
    assert!(
        !app.settled(),
        "switching chats does not complete the old request"
    );
    pump(&mut app, App::settled);
    app.refresh_chats_as(true);
    assert!(!app.is_busy());
    assert!(!app.settled(), "a quiet list refresh also counts");
    pump(&mut app, App::settled);
}
#[test]
fn the_key_hints_for_a_message_always_name_reacting_and_help_even_on_a_narrow_terminal() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    for width in [60, 80, 100, 140] {
        let screen = crate::ui::render_to_string(&mut app, width, 30);
        let hints = screen
            .lines()
            .rev()
            .find(|l| l.contains("react"))
            .unwrap_or_else(|| panic!("no react hint at {width} columns:\n{screen}"));
        assert!(
            hints.contains("^e") && hints.contains("F1"),
            "{width}: {hints}"
        );
        assert!(
            hints.chars().count() <= usize::from(width),
            "{width}: {hints}"
        );
    }
    // The vim keymap too.
    app.set_keymap(Keymap::Vim);
    for width in [60, 100] {
        let screen = crate::ui::render_to_string(&mut app, width, 30);
        let hints = screen
            .lines()
            .rev()
            .find(|l| l.contains("react"))
            .unwrap_or("");
        assert!(
            hints.contains(" e ") && hints.contains("react"),
            "{width}:\n{screen}"
        );
    }
}

#[test]
fn in_the_vim_keymap_plus_reacts_to_the_selected_message_as_f2_does() {
    let (mut app, _) = standard_app();
    app.set_keymap(Keymap::Vim);
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    app.on_key(key('+'));
    assert!(matches!(
        emoji_overlay(&app),
        Some((EmojiTarget::React { .. }, "", 0))
    ));
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    press(&mut app, KeyCode::F(2), KeyModifiers::NONE);
    assert!(matches!(
        emoji_overlay(&app),
        Some((EmojiTarget::React { .. }, ..))
    ));
}

#[test]
fn choosing_an_emoji_in_the_message_box_inserts_it_where_the_cursor_is() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    type_text(&mut app, "well done ");
    ctrl(&mut app, 'e');
    assert!(matches!(
        emoji_overlay(&app),
        Some((EmojiTarget::Insert, ..))
    ));
    type_text(&mut app, "fire");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "well done 🔥");
    assert_eq!(app.focus, Focus::Editor);
    type_text(&mut app, "!");
    assert_eq!(
        app.editor.text(),
        "well done 🔥!",
        "typing carries on after it"
    );
}

#[test]
fn an_emoji_replaces_the_selection_and_cancelling_changes_nothing() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    type_text(&mut app, "abc");
    ctrl(&mut app, 'a');
    ctrl(&mut app, 'e');
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.overlay, Overlay::None);
    assert_eq!(app.editor.text(), "abc");
    ctrl(&mut app, 'e');
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "👍", "the selection was replaced");
}

#[test]
fn the_selector_searches_moves_and_scrolls() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    ctrl(&mut app, 'e');
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        emoji_overlay(&app).map(|(_, _, sel)| sel),
        Some(1 + crate::app::EMOJI_COLUMNS)
    );
    type_text(&mut app, "ro");
    assert_eq!(
        emoji_overlay(&app).map(|(_, q, sel)| (q, sel)),
        Some(("ro", 0)),
        "typing starts again at the first match"
    );
    press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(emoji_overlay(&app).map(|(_, q, _)| q), Some("r"));
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        !app.editor.is_empty(),
        "the last match was chosen without running off the end"
    );
    // Nothing matches: Enter does nothing and the selector stays.
    ctrl(&mut app, 'e');
    type_text(&mut app, "zzzzzz");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(emoji_overlay(&app).is_some());
    let drawn = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        drawn.contains("Insert emoji") && drawn.contains("nothing matches"),
        "{drawn}"
    );
}

#[test]
fn the_selector_is_drawn_with_its_purpose_and_the_name_under_the_cursor() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    ctrl(&mut app, 'e');
    let drawn = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        drawn.contains("React") && drawn.contains(":thumbsup:") && drawn.contains("esc cancel"),
        "{drawn}"
    );
    assert!(drawn.contains('👍'));
}

/// A chat whose newest pages hold only events (joins, calls), with real messages `real_after` pages further back.
struct Eventful {
    inner: DemoBackend,
    real_after: usize,
    /// An older page at or past this one fails instead of returning events, to test what an automatic autofill
    /// request's own failure does.
    fail_from: Option<usize>,
}

impl Eventful {
    fn event(id: usize, page: usize) -> Msg {
        let t = Utc::now() - chrono::Duration::minutes((page * 100 + id) as i64);
        Msg {
            root_id: None,
            id: format!("{page}-{id}"),
            created: t,
            modified: t,
            edited: None,
            from_id: None,
            from_name: String::new(),
            system: true,
            deleted: false,
            html: false,
            body: "chat updated".into(),
            subject: None,
            attachments: vec![],
            reactions: vec![],
            mentions: vec![],
            delivery: Delivery::Sent,
        }
    }
}

impl Backend for Eventful {
    fn label(&self) -> String {
        self.inner.label()
    }
    fn me(&self) -> Result<Me, Error> {
        self.inner.me()
    }
    fn chats(&self) -> Result<Vec<Chat>, Error> {
        self.inner.chats()
    }
    fn find_people(&self, q: &str) -> Result<Vec<Contact>, Error> {
        self.inner.find_people(q)
    }
    fn open_chat(&self, who: &Contact) -> Result<Chat, Error> {
        self.inner.open_chat(who)
    }
    fn messages(&self, _id: &str, older: Option<&str>) -> Result<Page, Error> {
        let page: usize = older.map_or(0, |c| c.parse().unwrap());
        if self.fail_from.is_some_and(|f| page >= f) {
            return Err(Error::Unexpected {
                operation: "test fetch",
                detail: "failed",
            });
        }
        let mut messages: Vec<Msg> = (0..12).map(|i| Self::event(i, page)).collect();
        messages.reverse();
        if page == self.real_after {
            for (i, m) in messages.iter_mut().enumerate().take(10) {
                m.system = false;
                m.from_id = Some("someone".into());
                m.from_name = "Someone".into();
                m.html = false;
                m.body = format!("real {i}");
            }
        }
        Ok(Page {
            messages,
            older: Some((page + 1).to_string()),
        })
    }
    fn send(
        &self,
        id: &str,
        html: &str,
        m: &[teams_client::OutMention],
        reply_to: Option<&teams_client::ReplyTarget>,
    ) -> Result<Msg, Error> {
        self.inner.send(id, html, m, reply_to)
    }
    fn serves_image(&self, url: &str) -> bool {
        self.inner.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        self.inner.image(url)
    }
}

fn open_eventful(real_after: usize) -> App {
    let (mut app, _) = App::for_test(Arc::new(Eventful {
        inner: DemoBackend::instant(),
        real_after,
        fail_from: None,
    }));
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    // Let any pages the app asks for by itself arrive.
    for _ in 0..40 {
        app.on_tick();
    }
    app
}

#[test]
fn a_chat_whose_newest_page_is_only_events_goes_back_until_there_is_something_to_read() {
    let app = open_eventful(2);
    let st = app.state().unwrap();
    assert!(
        st.messages().iter().filter(|m| !m.system).count() >= AUTOFILL_MIN_MESSAGES,
        "{} messages, {} of them events",
        st.messages().len(),
        st.messages().iter().filter(|m| m.system).count()
    );
    assert_eq!(st.messages().len(), 36, "three pages, and no more");
    assert!(st.follow, "still following the newest");
    assert_eq!(st.sel, st.messages().len() - 1);
}

#[test]
fn going_back_on_its_own_stops_after_a_few_pages() {
    let app = open_eventful(usize::MAX);
    let st = app.state().unwrap();
    assert_eq!(
        st.messages().len(),
        12 * (1 + usize::from(AUTOFILL_MAX_PAGES)),
        "a chat of nothing but events is not read to the end"
    );
    assert!(st.older.is_some(), "the user can still go further back");
}

#[test]
fn a_failed_automatic_autofill_page_stays_quiet_instead_of_showing_an_error() {
    let (mut app, _) = App::for_test(Arc::new(Eventful {
        inner: DemoBackend::instant(),
        real_after: usize::MAX,
        fail_from: Some(1),
    }));
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    for _ in 0..10 {
        app.on_tick();
    }
    let st = app.state().unwrap();
    assert!(
        !st.shows_loading(),
        "the failed autofill page must not leave the spinner on"
    );
    assert!(
        !app.is_busy(),
        "no request is still pretending to be in flight"
    );
    assert!(
        app.status.is_none(),
        "a background page nobody asked for must not surface an error: {:?}",
        app.status
    );
}

#[test]
fn a_chat_with_enough_messages_is_not_read_further_back() {
    let (mut app, _) = App::for_test(Arc::new(DemoBackend::instant()));
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    assert_eq!(app.state().unwrap().automatic_pages(), 0);
}

#[test]
fn events_in_a_row_sit_on_adjacent_lines() {
    let mut app = open_eventful(usize::MAX);
    crate::ui::render_to_string(&mut app, 120, 40);
    let st = app.state().unwrap();
    let t = &st.transcript;
    let events: Vec<usize> = t.starts.iter().copied().take(5).collect();
    assert_eq!(
        events.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>(),
        [1, 1, 1, 1].to_vec(),
        "no blank line between them"
    );
}
#[test]
fn a_reaction_the_service_refuses_is_taken_back_and_the_reason_shown() {
    /// The demo, except that it cannot react (the trait's default).
    struct NoReactions(DemoBackend);
    impl Backend for NoReactions {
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
    }
    let (mut app, _) = App::for_test(Arc::new(NoReactions(DemoBackend::instant())));
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    ctrl(&mut app, 'e');
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        reactions_of_last_message(&app),
        [("👍".to_string(), 1)],
        "shown at once"
    );
    pump(&mut app, |a| {
        a.status.as_ref().is_some_and(|(_, _, err)| *err)
    });
    assert!(
        reactions_of_last_message(&app).is_empty(),
        "and withdrawn when it failed"
    );
    let status = app.status.as_ref().map(|(m, ..)| m.clone()).unwrap();
    assert!(
        status.contains("reaction failed") && status.contains("cannot react"),
        "{status}"
    );
}

#[test]
fn there_is_nothing_to_react_to_on_a_system_message_or_in_the_chat_list() {
    let (mut app, _) = standard_app();
    app.select_chat("demo-sprint");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    assert!(
        last_message(&app).system,
        "the demo meeting chat ends with an event"
    );
    ctrl(&mut app, 'e');
    assert_eq!(app.overlay, Overlay::None);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("select a sent message"))
    );
    app.focus = Focus::Chats;
    ctrl(&mut app, 'e');
    assert_eq!(app.overlay, Overlay::None);
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, err)| *err && m.contains("open a conversation"))
    );
}

#[test]
fn f2_opens_the_selector_in_the_vim_keymap_for_the_editor_and_for_the_conversation() {
    let (mut app, _) = app_and_fakes();
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    press(&mut app, KeyCode::F(2), KeyModifiers::NONE);
    assert!(matches!(
        emoji_overlay(&app),
        Some((EmojiTarget::React { .. }, ..))
    ));
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(reactions_of_last_message(&app), [("👍".to_string(), 1)]);

    app.on_key(key('i'));
    assert_eq!(app.focus, Focus::Editor);
    type_text(&mut app, "ship it ");
    press(&mut app, KeyCode::F(2), KeyModifiers::NONE);
    type_text(&mut app, "rocket");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "ship it 🚀");
    assert_eq!(app.editor.mode(), Mode::Insert, "still typing");
}

#[test]
fn unverified_images_are_not_loaded_automatically() {
    struct UnverifiedBackend(DemoBackend);
    impl Backend for UnverifiedBackend {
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
        fn serves_image(&self, _: &str) -> bool {
            true
        }
        fn image(&self, url: &str) -> Result<RgbImage, Error> {
            Err(Error::UnverifiedContent {
                operation: "fetch image",
                url: url.to_string(),
            })
        }
    }
    let mut app = app_with(Arc::new(UnverifiedBackend(DemoBackend::instant())));
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    // Render to trigger image queueing and downloading.
    for _ in 0..10 {
        crate::ui::render_to_string(&mut app, 120, 40);
        app.on_tick();
    }
    // Check that the image is marked as unverified, not failed.
    let unverified_count = app
        .images
        .store()
        .map
        .values()
        .filter(|s| matches!(s, ImgState::Unverified(_)))
        .count();
    assert_eq!(
        unverified_count, 1,
        "unverified image should be in Unverified state"
    );
    // Check that the image is not queued for re-download.
    assert_eq!(
        app.images.queued().len(),
        0,
        "unverified images should not be re-queued automatically"
    );
}

#[test]
fn ctrl_l_loads_unverified_images_in_standard_keymap() {
    struct UnverifiedBackend(DemoBackend);
    impl Backend for UnverifiedBackend {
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
        fn serves_image(&self, _: &str) -> bool {
            true
        }
        fn image(&self, _: &str) -> Result<RgbImage, Error> {
            // Always return unverified for this test.
            Err(Error::UnverifiedContent {
                operation: "fetch image",
                url: "https://demo.invalid/test".to_string(),
            })
        }
    }
    let (mut app, _) = App::for_test(Arc::new(UnverifiedBackend(DemoBackend::instant())));
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Messages;
    // Render to trigger image download.
    for _ in 0..10 {
        crate::ui::render_to_string(&mut app, 120, 40);
        app.on_tick();
    }
    // Wait for image to be marked as unverified.
    pump(&mut app, |a| {
        a.images
            .store()
            .map
            .values()
            .any(|s| matches!(s, ImgState::Unverified(_)))
    });
    // Select the last message which has the image.
    select_last_message(&mut app);
    // Use Ctrl-L to load.
    ctrl(&mut app, 'l');
    // The status should indicate loading or that images were queued.
    assert!(
        app.status
            .as_ref()
            .is_some_and(|(m, _, _)| m.contains("loading") || m.contains("image")),
        "status should confirm action: {:?}",
        app.status
    );
}

/// A backend for which every picture is from outside the organisation: `image` always refuses, as the real backends
/// do for another tenant, and `image_from_outside` (the explicit-consent call) serves it and records the request.
struct OutsideBackend {
    inner: DemoBackend,
    explicit: Mutex<Vec<String>>,
}

impl Backend for OutsideBackend {
    fn label(&self) -> String {
        self.inner.label()
    }
    fn me(&self) -> Result<Me, Error> {
        self.inner.me()
    }
    fn chats(&self) -> Result<Vec<Chat>, Error> {
        self.inner.chats()
    }
    fn find_people(&self, q: &str) -> Result<Vec<Contact>, Error> {
        self.inner.find_people(q)
    }
    fn open_chat(&self, who: &Contact) -> Result<Chat, Error> {
        self.inner.open_chat(who)
    }
    fn messages(&self, id: &str, older: Option<&str>) -> Result<Page, Error> {
        self.inner.messages(id, older)
    }
    fn send(
        &self,
        id: &str,
        html: &str,
        m: &[teams_client::OutMention],
        reply_to: Option<&teams_client::ReplyTarget>,
    ) -> Result<Msg, Error> {
        self.inner.send(id, html, m, reply_to)
    }
    fn serves_image(&self, url: &str) -> bool {
        self.inner.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        Err(Error::UnverifiedContent {
            operation: "fetch image",
            url: url.to_string(),
        })
    }
    fn image_from_outside(&self, url: &str) -> Result<RgbImage, Error> {
        self.explicit.lock().unwrap().push(url.to_string());
        self.inner.image(url)
    }
}

/// Open a chat whose pictures are all from outside, draw it until they are placeholders, and select the message
/// holding the first one. Returns the backend, that picture's URL, and every other unverified picture's.
fn outside_pictures(keymap: Keymap) -> (App, Arc<OutsideBackend>, String, Vec<String>) {
    let backend = Arc::new(OutsideBackend {
        inner: DemoBackend::instant(),
        explicit: Mutex::new(Vec::new()),
    });
    let (mut app, _) = App::for_test(backend.clone());
    app.set_keymap(keymap);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    let chat = app
        .chats
        .items()
        .iter()
        .find(|c| {
            backend
                .inner
                .messages(&c.id, None)
                .is_ok_and(|p| p.messages.iter().any(|m| m.body.contains("<img")))
        })
        .map(|c| c.id.clone())
        .expect("a demo chat with a picture");
    app.select_chat(&chat);
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Messages;
    for _ in 0..20 {
        crate::ui::render_to_string(&mut app, 120, 60);
        app.on_tick();
    }
    let unverified: Vec<String> = app
        .images
        .store()
        .map
        .iter()
        .filter(|(_, s)| matches!(s, ImgState::Unverified(_)))
        .map(|(url, _)| url.clone())
        .collect();
    assert!(!unverified.is_empty(), "the pictures became placeholders");
    let st = app.state().unwrap();
    let (rows, first) = st
        .transcript
        .image_rows
        .iter()
        .find(|(_, url)| unverified.contains(url))
        .map(|(rows, url)| (rows.clone(), url.clone()))
        .expect("a placeholder is drawn");
    let message = (0..st.transcript.starts.len())
        .find(|&i| st.transcript.starts[i] <= rows.start && rows.start <= st.transcript.ends[i])
        .expect("the placeholder belongs to a message");
    app.state_mut().unwrap().sel = message;
    let others = unverified.into_iter().filter(|u| *u != first).collect();
    (app, backend, first, others)
}

#[test]
fn an_outside_picture_loads_only_after_the_load_key_and_only_that_one() {
    for (keymap, press_load) in [
        (
            Keymap::Standard,
            (|app: &mut App| ctrl(app, 'l')) as fn(&mut App),
        ),
        (Keymap::Vim, |app: &mut App| app.on_key(key('L'))),
    ] {
        let (mut app, backend, first, others) = outside_pictures(keymap);
        // Scrolling over and redrawing never asks for it explicitly.
        for _ in 0..10 {
            crate::ui::render_to_string(&mut app, 120, 60);
            app.on_tick();
        }
        assert!(
            backend.explicit.lock().unwrap().is_empty(),
            "{keymap:?}: nothing outside is loaded without the key"
        );
        press_load(&mut app);
        for _ in 0..20 {
            crate::ui::render_to_string(&mut app, 120, 60);
            app.on_tick();
        }
        assert_eq!(
            *backend.explicit.lock().unwrap(),
            vec![first.clone()],
            "{keymap:?}: exactly the selected message's picture, once, through the explicit call"
        );
        assert!(
            !matches!(
                app.images.store().map.get(&first),
                Some(ImgState::Unverified(_))
            ),
            "{keymap:?}: the chosen picture is no longer a placeholder"
        );
        for other in &others {
            assert!(
                matches!(
                    app.images.store().map.get(other),
                    Some(ImgState::Unverified(_))
                ),
                "{keymap:?}: a picture in another message stays unloaded"
            );
        }
        // Choosing one picture is not consent for others: open another chat with a picture of its own.
        let current = app.current.clone();
        let elsewhere = app
            .chats
            .items()
            .iter()
            .map(|c| c.id.clone())
            .filter(|id| Some(id) != current.as_ref())
            .find(|id| {
                backend
                    .inner
                    .messages(id, None)
                    .is_ok_and(|p| p.messages.iter().any(|m| m.body.contains("<img")))
            })
            .expect("a second demo chat with a picture");
        app.select_chat(&elsewhere);
        pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
        for _ in 0..20 {
            crate::ui::render_to_string(&mut app, 120, 60);
            app.on_tick();
        }
        let placeholders = app
            .images
            .store()
            .map
            .iter()
            .filter(|(url, s)| **url != first && matches!(s, ImgState::Unverified(_)))
            .count();
        assert!(
            placeholders > 0,
            "{keymap:?}: the other chat's picture is a placeholder"
        );
        assert_eq!(
            *backend.explicit.lock().unwrap(),
            vec![first.clone()],
            "{keymap:?}: nothing else was fetched through the explicit call"
        );
    }
}

mod fuzz {
    use super::*;
    use proptest::prelude::*;

    /// Keys a person might press anywhere in the app. Keys whose effect is outside the app (opening a browser) are
    /// harmless here because the test app records them instead.
    fn any_key() -> impl Strategy<Value = KeyEvent> {
        let plain = prop::sample::select(
            "abcdefghijklmnopqrstuvwxyzABCDEGHIJKLMNOPRSUVWXYZ0123456789 :/?-_.,*`\"'~#>[]{}()"
                .chars()
                .collect::<Vec<_>>(),
        )
        .prop_map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        let ctrl = prop::sample::select("hjklwdunpsvbfcakxzyroe".chars().collect::<Vec<_>>())
            .prop_map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        // What the standard keymap adds: Shift and Ctrl with the movement keys, Shift-Enter, function keys.
        let modified = (
            prop::sample::select(vec![
                KeyCode::Enter,
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::Up,
                KeyCode::Down,
                KeyCode::Home,
                KeyCode::End,
                KeyCode::Backspace,
                KeyCode::Delete,
                KeyCode::Insert,
                KeyCode::BackTab,
                KeyCode::F(1),
                KeyCode::F(2),
                KeyCode::F(5),
            ]),
            prop::sample::select(vec![
                KeyModifiers::SHIFT,
                KeyModifiers::CONTROL,
                KeyModifiers::ALT,
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ]),
        )
            .prop_map(|(code, mods)| KeyEvent::new(code, mods));
        let named = prop::sample::select(vec![
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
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
        ])
        .prop_map(|code| KeyEvent::new(code, KeyModifiers::NONE));
        // Alt-1 and Alt-2 pick the tab of the left pane (when there is one), so the teams list and a channel are reached.
        let tabs = prop::sample::select(vec!['1', '2'])
            .prop_map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
        prop_oneof![8 => plain, 2 => ctrl, 3 => named, 3 => modified, 1 => tabs]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// Whatever is typed, the app keeps its invariants and every frame can be drawn at any terminal size.
        #[test]
        fn any_key_sequence_leaves_the_app_consistent_and_drawable(
            keys in prop::collection::vec(any_key(), 0..80),
            width in 10u16..160,
            height in 6u16..60,
            standard in any::<bool>(),
        ) {
            let (mut app, _) = App::for_test(Arc::new(DemoBackend::instant()));
            app.set_keymap(if standard { Keymap::Standard } else { Keymap::Vim });
            app.start();
            for (n, key) in keys.into_iter().enumerate() {
                app.on_key(key);
                if app.quit {
                    break;
                }
                app.on_tick();
                if n % 7 == 0 {
                    crate::ui::render_to_string(&mut app, width, height);
                }
            }
            crate::ui::render_to_string(&mut app, width, height);
            if let Some(id) = &app.current {
                prop_assert!(
                    app.chats.items().iter().any(|c| &c.id == id)
                        || app.current_channel().is_some_and(|c| &c.id == id),
                    "the open chat, or the open channel, exists"
                );
            }
            prop_assert!(app.sending <= 64 && app.lookups <= 64, "in-flight counters stay small");
            let (row, col) = app.editor.cursor();
            let lines = app.editor.lines();
            prop_assert!(row < lines.len() && col <= lines[row].chars().count(), "editor cursor is inside the text");
        }

        /// Pasting any text is safe wherever the focus is.
        #[test]
        fn pasting_anything_is_safe(text in "\\PC{0,200}", focus in 0u8..3) {
            let mut app = app();
            match focus {
                0 => {}
                1 => app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                _ => app.on_key(key('i')),
            }
            app.on_paste(&text);
            crate::ui::render_to_string(&mut app, 100, 30);
        }
    }
}

// --- editing your own messages ----------------------------------------------------------------------------------

/// A demo-backend app in the given keymap whose open chat ends with a message of ours, "first words", selected.
fn app_with_my_message(keymap: Keymap) -> App {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    type_text(&mut app, "first words");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    app.set_keymap(keymap);
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    assert!(last_message(&app).body.contains("first words"));
    app
}

fn save_edit(app: &mut App) {
    if app.keymap == Keymap::Vim {
        ctrl(app, 's');
    } else {
        press(app, KeyCode::Enter, KeyModifiers::NONE);
    }
    pump(app, |a| !a.is_editing());
}

#[test]
fn e_in_the_vim_keymap_puts_my_message_in_the_box_and_enter_saves_it_marked_as_edited() {
    let mut app = app_with_my_message(Keymap::Vim);
    app.editor.set_text("half-typed draft");
    app.on_key(key('e'));
    assert!(app.is_editing());
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.mode(), Mode::Insert);
    assert_eq!(app.editor.text(), "first words");
    assert!(app.status.as_ref().unwrap().0.contains("Enter saves"));
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(
        screen.contains("EDITING") && screen.contains("save"),
        "{screen}"
    );

    app.editor.set_text("first words, corrected");
    save_edit(&mut app);
    let m = last_message(&app);
    assert!(m.body.contains("first words, corrected"), "{}", m.body);
    assert!(m.edited.is_some(), "it is marked edited");
    assert_eq!(app.editor.text(), "half-typed draft", "the draft is back");
    assert_eq!(app.focus, Focus::Messages);
    assert_eq!(app.status.as_ref().unwrap().0, "message edited");
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    assert!(screen.contains("(edited"), "{screen}");
    // The service's own copy, read again, agrees (the demo backend keeps the edit).
    app.run_command("refresh");
    pump(&mut app, |a| a.settled());
    assert!(last_message(&app).body.contains("corrected") && last_message(&app).edited.is_some());
}

#[test]
fn editing_a_message_with_icon_font_glyphs_says_they_will_not_be_kept() {
    let mut app = app_with_my_message(Keymap::Standard);
    // U+F015 is a Font Awesome / Nerd Font icon, in the private-use area that vtteams' own style markers occupy.
    app.state_mut()
        .unwrap()
        .edit_messages(|ms| ms.last_mut().unwrap().body = "home \u{F015} sweet".into());
    app.on_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
    assert!(app.is_editing());
    let (status, _, is_warning) = app.status.clone().unwrap();
    assert!(
        status.contains("private-use") && status.contains("lost on saving") && is_warning,
        "{status}"
    );
    assert_eq!(
        app.editor.text(),
        "home sweet",
        "the glyph is not in the box"
    );
}

#[test]
fn esc_gives_up_an_edit_without_touching_the_message_and_returns_the_draft() {
    let mut app = app_with_my_message(Keymap::Standard);
    app.editor.set_text("my draft");
    app.on_key(key('e')); // standard: a letter in the conversation starts a message, it is not a command
    assert!(!app.is_editing());
    app.editor.set_text("my draft");
    app.focus = Focus::Messages;
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    assert!(app.is_editing());
    assert_eq!(app.editor.text(), "first words");
    type_text(&mut app, " and more");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.is_editing());
    assert_eq!(app.editor.text(), "my draft");
    assert_eq!(app.focus, Focus::Messages);
    assert!(last_message(&app).edited.is_none());
    assert!(!last_message(&app).body.contains("and more"));
}

#[test]
fn an_edit_that_changes_nothing_or_empties_the_message_is_not_sent() {
    let mut app = app_with_my_message(Keymap::Standard);
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!app.is_editing(), "unchanged: nothing to save");
    assert_eq!(app.status.as_ref().unwrap().0, "no change");
    assert!(last_message(&app).edited.is_none());

    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    app.editor.clear();
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.is_editing(), "still editing");
    assert!(app.status.as_ref().unwrap().0.contains("cannot be empty"));
}

#[test]
fn only_my_own_sent_messages_can_be_edited() {
    let mut app = app_with_my_message(Keymap::Vim);
    // Someone else's message: the first one in the chat.
    app.state_mut().unwrap().sel = 0;
    assert_ne!(
        app.state().unwrap().messages()[0].from_id.as_deref(),
        Some(app.me_id())
    );
    app.on_key(key('e'));
    assert!(!app.is_editing());
    assert!(app.status.as_ref().unwrap().0.contains("your own"));
    // An event, and a message still being sent.
    let mut system = last_message(&app).clone();
    system.system = true;
    assert!(app.why_not_editable_for_test(&system).is_some());
    let mut sending = last_message(&app).clone();
    sending.delivery = Delivery::Sending;
    assert!(app.why_not_editable_for_test(&sending).is_some());
    assert!(app.why_not_editable_for_test(last_message(&app)).is_none());
}

#[test]
fn up_in_an_empty_message_box_edits_the_last_message_i_sent_but_not_with_text_in_it() {
    let mut app = app_with_my_message(Keymap::Standard);
    app.focus = Focus::Editor;
    type_text(&mut app, "abc");
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert!(
        !app.is_editing(),
        "with text in the box Up moves the cursor"
    );
    app.editor.clear();
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert!(app.is_editing());
    assert_eq!(app.editor.text(), "first words");
    // In the vim keymap Up is not a shortcut.
    let mut vim = app_with_my_message(Keymap::Vim);
    vim.focus = Focus::Editor;
    press(&mut vim, KeyCode::Up, KeyModifiers::NONE);
    assert!(!vim.is_editing());
}

#[test]
fn edit_last_own_refuses_without_moving_the_selection_when_already_editing() {
    let mut app = app_with_my_message(Keymap::Standard);
    // A second message of mine, so "the last message I sent" differs from the one selected below.
    app.focus = Focus::Editor;
    type_text(&mut app, "second message");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    app.focus = Focus::Messages;

    // Select "first words", the earlier of my two messages, and start editing it.
    let first_words = app
        .state()
        .unwrap()
        .messages()
        .iter()
        .position(|m| m.body.contains("first words"))
        .unwrap();
    app.state_mut().unwrap().sel = first_words;
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    assert!(app.is_editing());
    let sel_before = app.state().unwrap().sel;

    app.edit_last_own();
    assert!(app.status.as_ref().unwrap().0.contains("already editing"));
    assert_eq!(
        app.state().unwrap().sel,
        sel_before,
        "a refused edit must not jump the transcript to a different message"
    );
}

#[test]
fn leaving_the_chat_gives_up_the_edit_and_the_draft_stays_with_its_own_chat() {
    let mut app = app_with_my_message(Keymap::Standard);
    app.editor.set_text("draft for ada");
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    assert!(app.is_editing());
    app.select_chat("demo-grace");
    assert!(!app.is_editing());
    assert_eq!(
        app.editor.text(),
        "",
        "the other chat has no draft, and not the edit text"
    );
    app.select_chat("demo-ada");
    assert_eq!(app.editor.text(), "draft for ada");
}

#[test]
fn reopening_the_chat_already_open_gives_up_a_stale_edit_instead_of_hiding_it() {
    let mut app = app_with_my_message(Keymap::Standard);
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    assert!(app.is_editing());
    type_text(&mut app, " extra");
    let chat = app.current_chat().unwrap().clone();
    // `:new` to a contact whose chat is already open reopens it through `show_chat`, the same as `Ev::Opened` would;
    // `select_chat` alone does not notice, since the id does not change.
    app.show_chat(chat);
    assert!(
        !app.is_editing(),
        "show_chat must not leave a stale edit active behind a box that now looks like a fresh compose field"
    );
    assert_eq!(
        app.editor.text(),
        "",
        "no draft for this chat, and not the edit text"
    );
    assert!(!last_message(&app).body.contains("extra"));
}

#[test]
fn replying_while_editing_is_refused_instead_of_corrupting_the_edit() {
    let mut app = app_with_my_message(Keymap::Standard);
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    assert!(app.is_editing());
    let before = app.editor.text();
    app.reply_to_selected();
    assert!(app.is_editing(), "the edit is still in progress");
    assert_eq!(
        app.editor.text(),
        before,
        "no quote was appended to the edit"
    );
    assert!(app.status.as_ref().unwrap().0.contains("already editing"));
}

#[test]
fn sending_a_reply_quotes_the_selected_message() {
    let (mut app, _) = standard_app();
    select_last_message(&mut app);
    let quoted = last_message(&app).clone();
    app.reply_to_selected();
    assert!(app.is_replying());
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(
        app.editor.text(),
        "",
        "nothing is pre-filled; the backend builds the quote once it is sent"
    );
    type_text(&mut app, "sounds good");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        !app.is_replying(),
        "the reply target is spent once the send is dispatched"
    );
    pump(&mut app, |a| a.sending == 0);
    let sent = last_message(&app);
    assert!(
        sent.body.contains("schema.skype.com/Reply"),
        "{:?}",
        sent.body
    );
    assert!(sent.body.contains(&quoted.from_name), "{:?}", sent.body);
}

#[test]
fn escape_cancels_a_pending_reply_without_sending_it() {
    let (mut app, _) = standard_app();
    select_last_message(&mut app);
    app.reply_to_selected();
    assert!(app.is_replying());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.is_replying());
    assert_eq!(app.focus, Focus::Messages);
}

#[test]
fn switching_chats_cancels_a_pending_reply() {
    let (mut app, _) = standard_app();
    select_last_message(&mut app);
    app.reply_to_selected();
    assert!(app.is_replying());
    app.select_chat("demo-grace");
    assert!(
        !app.is_replying(),
        "a reply target from the chat left behind must not attach to whatever is sent next"
    );
}

#[test]
fn a_stale_edit_confirmation_does_not_undo_a_newer_one_sent_after_cancelling() {
    let mut app = app_with_my_message(Keymap::Standard);
    let chat_id = app.current.clone().unwrap();
    let message_id = last_message(&app).id.clone();

    // Attempt one is dispatched (token 1) and its confirmation is left sitting unprocessed, as it would be while
    // still in flight on a worker thread, then the user gives up on it.
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    app.editor.set_text("edit one");
    app.finish_edit();
    assert!(app.is_editing(), "still saving the first attempt");
    app.cancel_edit(false);
    assert!(!app.is_editing());

    // Attempt two edits the same message again (token 2) and is confirmed first.
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    app.editor.set_text("edit two");
    app.finish_edit();
    app.on_edited(
        chat_id.clone(),
        message_id.clone(),
        "edit two".into(),
        2,
        Ok(()),
    );
    assert!(!app.is_editing(), "the confirmed edit ends the attempt");
    assert_eq!(last_message(&app).body, "edit two");

    // Attempt one's confirmation, for an edit abandoned locally, arrives after attempt two's.
    app.on_edited(chat_id, message_id, "edit one".into(), 1, Ok(()));
    assert_eq!(
        last_message(&app).body,
        "edit two",
        "a stale confirmation for the cancelled first attempt must not revert the newer edit"
    );
}

/// A backend that sends but refuses every edit.
struct RefusesEdits(DemoBackend);

impl Backend for RefusesEdits {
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
    fn can_edit(&self) -> bool {
        true
    }
    fn edit(&self, _: &str, _: &str, _: &str, _: &[teams_client::OutMention]) -> Result<(), Error> {
        Err(Error::Status {
            operation: "edit message",
            status: 403,
            message: "not yours".into(),
        })
    }
    fn serves_image(&self, url: &str) -> bool {
        self.0.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        self.0.image(url)
    }
}

#[test]
fn a_refused_edit_keeps_the_text_in_the_box_and_the_message_as_it_was() {
    let (mut app, _) = App::for_test(Arc::new(RefusesEdits(DemoBackend::instant())));
    app.set_keymap(Keymap::Standard);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Editor;
    type_text(&mut app, "first words");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    app.focus = Focus::Messages;
    select_last_message(&mut app);
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    app.editor.set_text("changed my mind");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("edit failed"))
    });
    assert!(
        app.is_editing(),
        "still editing, so it can be tried again or given up"
    );
    assert_eq!(app.editor.text(), "changed my mind");
    assert!(last_message(&app).body.contains("first words") && last_message(&app).edited.is_none());
    // Enter again is allowed (the first attempt is over).
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("edit failed"))
    });
}

// --- favourites ---------------------------------------------------------------------------------------------------

fn listed_ids(app: &App) -> Vec<String> {
    app.visible_chats()
        .iter()
        .map(|&i| app.chats.items()[i].id.clone())
        .collect()
}

#[test]
fn favourites_are_pinned_above_the_rest_in_their_own_order_and_the_others_stay_newest_first() {
    let mut app = app();
    let ids = listed_ids(&app);
    // The demo's favourites are the moon chat (1) and Ada (2); neither is the newest.
    assert_eq!(&ids[..2], ["demo-moon", "demo-ada"], "{ids:?}");
    assert_eq!(app.pinned_count(&app.visible_chats()), 2);
    let others: Vec<&String> = ids[2..].iter().collect();
    let recency: Vec<String> = {
        let mut rest: Vec<&teams_client::Chat> = app
            .chats
            .items()
            .iter()
            .filter(|c| c.favorite.is_none())
            .collect();
        rest.sort_by_key(|c| std::cmp::Reverse(c.updated));
        rest.iter().map(|c| c.id.clone()).collect()
    };
    assert_eq!(others, recency.iter().collect::<Vec<_>>());
    // Not pinned: one list, newest first, no divider.
    app.pin_favorites = false;
    let flat = listed_ids(&app);
    assert_eq!(app.pinned_count(&app.visible_chats()), 0);
    let mut by_recency: Vec<&teams_client::Chat> = app.chats.items().iter().collect();
    by_recency.sort_by_key(|c| std::cmp::Reverse(c.updated));
    assert_eq!(
        flat,
        by_recency.iter().map(|c| c.id.clone()).collect::<Vec<_>>()
    );
}

#[test]
fn the_list_shows_a_star_on_favourites_and_a_thin_divider_below_them_and_clicks_skip_the_divider() {
    let mut app = app();
    let screen = crate::ui::render_to_string(&mut app, 120, 40);
    let rows: Vec<&str> = screen.lines().collect();
    let list_width = app.view.geometry.list_body.width as usize;
    let divider = rows
        .iter()
        .position(|l| l.trim_start().starts_with(&"─".repeat(list_width.min(10))))
        .expect("a divider");
    assert_eq!(
        rows.iter().filter(|l| l.contains('★')).count(),
        2,
        "one star for each favourite: {screen}"
    );
    // Two chats of two rows above it, and the stars sit on their second rows.
    let top = app.view.geometry.list_body.y as usize;
    assert_eq!(divider, top + 4, "{screen}");
    assert!(rows[top + 1].contains('★') && rows[top + 3].contains('★'));
    // A click on the divider opens nothing; a click on the row under it opens the first of the others.
    let before = app.current.clone();
    let x = app.view.geometry.list_body.x + 2;
    click(&mut app, x, (top + 4) as u16);
    assert_eq!(app.current, before);
    click(&mut app, x, (top + 5) as u16);
    let first_other = listed_ids(&app)[2].clone();
    assert_eq!(app.current.as_deref(), Some(first_other.as_str()));
    // And one above it opens the second favourite.
    click(&mut app, x, (top + 2) as u16);
    assert_eq!(app.current.as_deref(), Some("demo-ada"));
}

#[test]
fn moving_through_the_list_follows_what_is_drawn() {
    let mut app = app();
    app.select_chat("demo-moon");
    app.focus = Focus::Chats;
    app.on_key(key('j'));
    assert_eq!(
        app.current.as_deref(),
        Some("demo-ada"),
        "the second favourite"
    );
    app.on_key(key('j'));
    assert_eq!(
        app.current.as_deref(),
        Some(listed_ids(&app)[2].as_str()),
        "then the newest of the others, across the divider"
    );
}

#[test]
fn f_favourites_the_open_chat_at_once_and_again_takes_it_out() {
    let mut app = app();
    let other = listed_ids(&app)[2].clone();
    app.select_chat(&other);
    app.focus = Focus::Chats;
    app.on_key(key('f'));
    let fav = |app: &App, id: &str| {
        app.chats
            .items()
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .favorite
    };
    assert_eq!(
        fav(&app, &other),
        Some(3),
        "after the last favourite, before the service has answered"
    );
    assert_eq!(
        listed_ids(&app)[2],
        other,
        "it moved under the other favourites"
    );
    pump(&mut app, |a| {
        a.status.as_ref().is_some_and(|(m, ..)| m.contains("added"))
    });
    // The service's own list agrees.
    app.run_command("refresh");
    pump(&mut app, |a| a.settled());
    assert_eq!(fav(&app, &other), Some(3));
    app.on_key(key('f'));
    assert_eq!(fav(&app, &other), None);
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("taken out"))
    });
    app.run_command("refresh");
    pump(&mut app, |a| a.settled());
    assert_eq!(fav(&app, &other), None);
}

#[test]
fn f7_and_f8_work_in_the_standard_keymap_from_any_pane() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Editor;
    let id = app.current.clone().unwrap();
    let was = app.current_chat().unwrap().favorite;
    press(&mut app, KeyCode::F(7), KeyModifiers::NONE);
    assert_ne!(app.current_chat().unwrap().favorite, was, "toggled");
    assert_eq!(app.editor.text(), "", "nothing was typed");
    assert_eq!(app.current.as_deref(), Some(id.as_str()));
    assert!(app.pin_favorites);
    press(&mut app, KeyCode::F(8), KeyModifiers::NONE);
    assert!(!app.pin_favorites);
    assert!(
        app.status
            .as_ref()
            .unwrap()
            .0
            .contains("with the other chats")
    );
    press(&mut app, KeyCode::F(8), KeyModifiers::NONE);
    assert!(app.pin_favorites);
    // `F` in the vim keymap does the same as F8.
    app.set_keymap(Keymap::Vim);
    app.focus = Focus::Chats;
    app.on_key(key('F'));
    assert!(!app.pin_favorites);
}

struct RefusesFavourites(DemoBackend);

impl Backend for RefusesFavourites {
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
    fn can_favorite(&self) -> bool {
        true
    }
    fn set_favorite(&self, _: &str, _: bool) -> Result<(), Error> {
        Err(Error::Status {
            operation: "change favourites",
            status: 403,
            message: "no".into(),
        })
    }
    fn serves_image(&self, url: &str) -> bool {
        self.0.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        self.0.image(url)
    }
}

#[test]
fn a_refused_favourite_puts_the_chat_back_where_it_was_and_says_why() {
    let (mut app, _) = App::for_test(Arc::new(RefusesFavourites(DemoBackend::instant())));
    app.set_keymap(Keymap::Vim);
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    let before = listed_ids(&app);
    let other = before[2].clone();
    app.select_chat(&other);
    app.focus = Focus::Chats;
    app.on_key(key('f'));
    pump(&mut app, |a| {
        a.status
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("could not change"))
    });
    assert_eq!(listed_ids(&app), before, "back in its place");
    assert_eq!(app.current_chat().unwrap().favorite, None);
    // Unfavouriting one that was a favourite is put back too.
    app.select_chat("demo-moon");
    app.on_key(key('f'));
    pump(&mut app, |a| {
        a.chats
            .items()
            .iter()
            .find(|c| c.id == "demo-moon")
            .unwrap()
            .favorite
            == Some(1)
    });
    assert_eq!(listed_ids(&app), before);
}

#[test]
fn a_service_without_favourites_says_so() {
    let (mut app, _) = App::for_test(Lapsed::new(false, false));
    app.set_keymap(Keymap::Vim);
    app.start();
    pump(&mut app, |a| a.chats.loaded());
    app.focus = Focus::Chats;
    app.on_key(key('f'));
    assert!(app.status.as_ref().unwrap().0.contains("no favourites"));
}

fn refused_sign_in() -> Error {
    Error::Auth(teams_client::AuthError::NotSignedIn)
}

#[test]
fn a_side_call_that_is_refused_does_not_declare_the_whole_sign_in_lost() {
    let backend = Lapsed::new(true, true);
    let mut app = lapsed_app(&backend);
    pump(&mut app, |a| a.chats.loaded());
    // Each of these needs a permission of its own, which a tenant can withhold while chats still work.
    app.on_event(Ev::Image {
        url: "https://example.invalid/a.png".into(),
        result: Err(refused_sign_in()),
    });
    app.on_event(Ev::People {
        query: "bob".into(),
        result: Err(refused_sign_in()),
    });
    app.on_event(Ev::ReactionEmoji(Err(refused_sign_in())));
    app.on_event(Ev::MarkedRead {
        chat_id: "demo-ada".into(),
        result: Err(refused_sign_in()),
    });
    app.on_event(Ev::Warning(refused_sign_in()));
    assert_eq!(app.sign_in, SignIn::Fine, "still signed in");
    assert_eq!(app.overlay, Overlay::None, "no popup");
    let said = app.status.as_ref().map(|(m, ..)| m.clone()).unwrap();
    assert!(
        !said.contains("signed out") && !said.contains("F6"),
        "a failed side call must not say the session ended: {said}"
    );
    // A call that does use the main credentials still does.
    app.on_event(Ev::Chats(Err(refused_sign_in())));
    assert!(matches!(app.sign_in, SignIn::Expired { .. }));
}

#[test]
fn a_push_hint_for_a_chat_visited_earlier_but_not_open_makes_the_list_fetch_sooner() {
    let (mut app, demo) = demo_app();
    let first = app.current.clone().unwrap();
    let other = app
        .chats
        .items()
        .iter()
        .map(|c| c.id.clone())
        .find(|id| *id != first)
        .unwrap();
    // Visit another chat, so that it keeps a state of its own, then come back.
    app.select_chat(&other);
    app.select_chat(&first);
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    assert!(app.states.contains_key(&other), "it has a state");
    app.states.get_mut(&first).unwrap().sched.set_last(ago(5));
    app.chats.sched.set_last(ago(12));
    demo.queue_push(PushHint::Chat(other));
    app.on_tick();
    assert!(
        app.chats.is_fetching(),
        "nothing polls a chat that is not open, so the list has to hear about it"
    );
    assert!(
        !app.states[&first].is_fetching(),
        "the open chat was left alone"
    );
}

#[test]
fn a_refused_send_does_not_overwrite_a_reply_started_in_the_meantime() {
    let mut app = app_with(Misbehaving::refusing_sends());
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    compose_and_send(&mut app, "hello");
    // The box is empty and the answer has not arrived: choose a message to answer next.
    app.replying = Some(super::reply::Replying {
        target: teams_client::ReplyTarget {
            id: "42".into(),
            from_id: Some("ada".into()),
            from_name: "Ada".into(),
            preview: "the newer reply".into(),
        },
    });
    app.on_tick();
    assert!(
        app.editor.is_empty(),
        "the refused text did not land in the box"
    );
    assert_eq!(
        app.replying.as_ref().map(|r| r.target.id.as_str()),
        Some("42"),
        "the reply that was started afterwards is still pending"
    );
    assert!(
        matches!(&last_message(&app).delivery, Delivery::Failed(_)),
        "the refused message stays in the transcript to be copied from"
    );
}

#[test]
fn a_reply_to_your_own_message_quotes_you_by_name_not_as_you() {
    let mut app = app_with_my_message(Keymap::Standard);
    app.reply_to_selected();
    let target = &app.replying.as_ref().expect("replying").target;
    let me = app.me.as_ref().unwrap().name.clone();
    assert_eq!(target.from_name, me);
    assert_ne!(target.from_name, "You");
}

/// AltGr as Windows reports it: Control and Alt together.
fn altgr(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT)
}

#[test]
fn a_character_typed_with_altgr_reaches_every_place_text_is_typed() {
    let (mut app, _) = standard_app();

    // The command panel (`:new user@example.com` on a German layout).
    app.cmdline = Some(String::new());
    app.on_key(altgr('@'));
    app.on_key(altgr('€'));
    assert_eq!(app.cmdline.as_deref(), Some("@€"));
    // ...where Control alone is still a shortcut, with or without AltGr's help for other letters.
    app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(app.cmdline.as_deref(), Some(""), "Ctrl-U clears");
    app.cmdline = None;

    // The chat filter.
    app.filtering = true;
    app.filter.clear();
    app.on_key(altgr('@'));
    assert_eq!(app.filter, "@");
    app.filtering = false;
    app.filter.clear();

    // Typing in the chat list starts a filter, and in the conversation starts a message.
    app.focus = Focus::Chats;
    app.on_key(altgr('@'));
    assert!(app.filtering && app.filter == "@");
    app.filtering = false;
    app.filter.clear();
    app.focus = Focus::Messages;
    app.on_key(altgr('@'));
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.text(), "@");

    // The emoji search.
    app.editor.set_text("");
    app.focus = Focus::Editor;
    ctrl(&mut app, 'e');
    app.on_key(altgr('@'));
    assert!(
        matches!(emoji_overlay(&app), Some((_, "@", _))),
        "{:?}",
        emoji_overlay(&app).map(|(_, q, _)| q.to_string())
    );
}

#[test]
fn control_or_alt_alone_still_does_not_type_a_character_in_the_panes() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Chats;
    app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
    assert!(
        !app.filtering,
        "Alt-x is a shortcut, not a letter to filter by"
    );
    app.focus = Focus::Messages;
    app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
    assert_eq!(app.focus, Focus::Messages, "nor does it start a message");
}

#[test]
fn a_dump_never_marks_a_chat_read_on_the_service() {
    let (mut app, demo) = demo_app();
    app.read_only = true;
    app.select_chat("demo-ada");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    ticks(&mut app, 8);
    assert!(
        demo.read_marks().is_empty(),
        "looking at a chat for a screenshot must not change what other devices show as unread"
    );
}

/// A standard-keymap app in the demo's group chat, with the message box focused.
fn mention_app() -> App {
    let (mut app, _) = standard_app();
    app.select_chat("demo-platform");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Editor;
    app
}

#[test]
fn typing_an_at_offers_the_people_of_the_chat_and_enter_chooses_instead_of_sending() {
    let mut app = mention_app();
    type_text(&mut app, "see @");
    let all = app.mention_suggestions().expect("everyone is offered");
    assert_eq!(all.people.len(), 3, "{all:?}");
    assert!(
        all.people.iter().all(|p| p.id != app.me_id()),
        "not yourself"
    );
    type_text(&mut app, "mar");
    let s = app.mention_suggestions().expect("narrowed");
    assert_eq!(s.people.len(), 1, "{s:?}");
    assert!(s.people[0].name.starts_with("Margaret"), "{s:?}");
    let name = s.people[0].name.clone();
    let before = app.states["demo-platform"].messages().len();
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.editor.text(), format!("see @{name} "));
    assert_eq!(app.sending, 0, "choosing is not sending");
    assert_eq!(app.states["demo-platform"].messages().len(), before);
    assert!(app.mention_suggestions().is_none(), "done");
    // Sent as a real mention of her.
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
    let sent = app.states["demo-platform"]
        .messages()
        .last()
        .unwrap()
        .clone();
    assert!(sent.body.contains("<at"), "{}", sent.body);
}

#[test]
fn up_and_down_move_through_the_offered_people_and_tab_chooses_the_one_marked() {
    let mut app = mention_app();
    type_text(&mut app, "@");
    let first = app.mention_suggestions().unwrap();
    assert_eq!(first.sel, 0);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    let second = app.mention_suggestions().unwrap();
    assert_eq!(second.sel, 1);
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(app.mention_suggestions().unwrap().sel, 2, "wraps round");
    let want = app.mention_suggestions().unwrap().people[2].name.clone();
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.editor.text(), format!("@{want} "));
}

#[test]
fn esc_closes_the_list_without_leaving_the_message_box_and_it_stays_closed_for_that_at() {
    let mut app = mention_app();
    type_text(&mut app, "@ad");
    assert!(app.mention_suggestions().is_some());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.focus, Focus::Editor);
    assert!(app.mention_suggestions().is_none());
    type_text(&mut app, "a");
    assert!(app.mention_suggestions().is_none(), "still closed");
    // A different @ is offered again.
    type_text(&mut app, " and @li");
    assert!(app.mention_suggestions().is_some());
}

#[test]
fn an_email_address_or_code_is_not_a_mention_and_nothing_matching_offers_nothing() {
    let mut app = mention_app();
    type_text(&mut app, "mail ada@ex");
    assert!(app.mention_suggestions().is_none(), "an address");
    app.editor.clear();
    type_text(&mut app, "`@ad");
    assert!(app.mention_suggestions().is_none(), "inline code");
    app.editor.clear();
    type_text(&mut app, "```\n@ad");
    assert!(app.mention_suggestions().is_none(), "a fenced block");
    app.editor.clear();
    type_text(&mut app, "@zzzz");
    assert!(app.mention_suggestions().is_none(), "nobody called that");
    // Enter then does what it always did.
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    pump(&mut app, |a| a.sending == 0);
}

#[test]
fn the_offered_people_are_drawn_above_the_message_box() {
    let mut app = mention_app();
    type_text(&mut app, "@");
    let screen = crate::ui::render_to_string(&mut app, 120, 30);
    assert!(screen.contains("@ mention"), "{screen}");
    let name = app.mention_suggestions().unwrap().people[0].name.clone();
    assert!(screen.contains(&name), "{screen}");
}

#[test]
fn in_vim_the_list_is_offered_only_while_typing_and_esc_closes_it_before_it_leaves_insert() {
    let (mut app, _) = app_and_fakes();
    app.select_chat("demo-platform");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    app.focus = Focus::Editor;
    app.editor.set_mode(crate::editor::Mode::Insert);
    type_text(&mut app, "@mar");
    assert!(app.mention_suggestions().is_some());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.editor.mode(), crate::editor::Mode::Insert);
    assert!(app.mention_suggestions().is_none());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.editor.mode(), crate::editor::Mode::Normal);
}

#[test]
fn a_click_in_the_message_box_puts_the_cursor_where_it_was_clicked() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    app.editor.set_text("hello world\nsecond line");
    crate::ui::render_to_string(&mut app, 120, 40);
    let editor = app.view.geometry.editor;
    let (x0, y0) = (editor.x + 2, editor.y + 1);
    // On the 'w' of the first line.
    click(&mut app, x0 + 6, y0);
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.cursor(), (0, 6));
    // The second line, between its letters.
    click(&mut app, x0 + 3, y0 + 1);
    assert_eq!(app.editor.cursor(), (1, 3));
    // Beyond the end of a line: after its last character.
    click(&mut app, x0 + 40, y0);
    assert_eq!(app.editor.cursor(), (0, 11));
    // Typing lands at the click.
    click(&mut app, x0 + 5, y0);
    app.on_key(key('!'));
    assert_eq!(app.editor.text(), "hello! world\nsecond line");
}

#[test]
fn a_click_in_a_wrapped_line_of_the_message_box_lands_on_the_row_clicked() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    let long = "abcdefghij ".repeat(30);
    app.editor.set_text(long.trim_end());
    crate::ui::render_to_string(&mut app, 60, 30);
    let editor = app.view.geometry.editor;
    assert!(app.view.editor_rows.spans.len() > 2, "the line wraps");
    let second = app.view.editor_rows.spans[1].first;
    click(&mut app, editor.x + 2, editor.y + 2);
    assert_eq!(app.editor.cursor(), (0, second), "start of the second row");
}

#[test]
fn a_click_on_the_border_of_the_message_box_only_focuses_it() {
    let (mut app, _) = standard_app();
    app.focus = Focus::Messages;
    app.editor.set_text("hello");
    crate::ui::render_to_string(&mut app, 120, 40);
    let editor = app.view.geometry.editor;
    let before = app.editor.cursor();
    click(&mut app, editor.x + 4, editor.y);
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.cursor(), before);
}

/// [`Eventful`], noting which chats an older page was asked for.
struct CountingOlder {
    inner: Eventful,
    older_reads: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Backend for CountingOlder {
    fn label(&self) -> String {
        self.inner.label()
    }
    fn me(&self) -> Result<Me, Error> {
        self.inner.me()
    }
    fn chats(&self) -> Result<Vec<Chat>, Error> {
        self.inner.chats()
    }
    fn find_people(&self, q: &str) -> Result<Vec<Contact>, Error> {
        self.inner.find_people(q)
    }
    fn open_chat(&self, who: &Contact) -> Result<Chat, Error> {
        self.inner.open_chat(who)
    }
    fn messages(&self, id: &str, older: Option<&str>) -> Result<Page, Error> {
        if older.is_some() {
            self.older_reads.lock().unwrap().push(id.to_string());
        }
        self.inner.messages(id, older)
    }
    fn send(
        &self,
        id: &str,
        html: &str,
        m: &[teams_client::OutMention],
        reply_to: Option<&teams_client::ReplyTarget>,
    ) -> Result<Msg, Error> {
        self.inner.send(id, html, m, reply_to)
    }
    fn serves_image(&self, url: &str) -> bool {
        self.inner.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        self.inner.image(url)
    }
}

/// [`DemoBackend`], noting in order each read of the chat list and each request for a whole one.
struct ListSpy {
    inner: DemoBackend,
    events: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl Backend for ListSpy {
    fn label(&self) -> String {
        self.inner.label()
    }
    fn me(&self) -> Result<Me, Error> {
        self.inner.me()
    }
    fn chats(&self) -> Result<Vec<Chat>, Error> {
        self.events.lock().unwrap().push("read");
        self.inner.chats()
    }
    fn find_people(&self, q: &str) -> Result<Vec<Contact>, Error> {
        self.inner.find_people(q)
    }
    fn open_chat(&self, who: &Contact) -> Result<Chat, Error> {
        self.inner.open_chat(who)
    }
    fn messages(&self, id: &str, older: Option<&str>) -> Result<Page, Error> {
        self.inner.messages(id, older)
    }
    fn send(
        &self,
        id: &str,
        html: &str,
        m: &[teams_client::OutMention],
        reply_to: Option<&teams_client::ReplyTarget>,
    ) -> Result<Msg, Error> {
        self.inner.send(id, html, m, reply_to)
    }
    fn serves_image(&self, url: &str) -> bool {
        self.inner.serves_image(url)
    }
    fn image(&self, url: &str) -> Result<RgbImage, Error> {
        self.inner.image(url)
    }
    fn want_full_chat_list(&self) {
        self.events.lock().unwrap().push("whole list wanted");
    }
}

#[test]
fn refresh_asks_for_the_whole_chat_list_and_a_scheduled_read_or_a_returned_window_does_not() {
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (mut app, _) = App::for_test(Arc::new(ListSpy {
        inner: DemoBackend::instant(),
        events: Arc::clone(&events),
    }));
    app.start();
    pump(&mut app, |a| a.chats.loaded() && !a.chats.is_fetching());
    events.lock().unwrap().clear();

    app.set_focused(false);
    app.set_focused(true);
    pump(&mut app, |a| !a.chats.is_fetching());
    assert_eq!(
        *events.lock().unwrap(),
        ["read"],
        "coming back to the window reads the list, and what changed is enough"
    );

    events.lock().unwrap().clear();
    app.run_command("refresh");
    pump(&mut app, |a| !a.chats.is_fetching());
    assert_eq!(
        *events.lock().unwrap(),
        ["whole list wanted", "read"],
        "F5 asks for the whole list, and then reads it"
    );
}

#[test]
fn automatic_older_pages_stop_when_chat_is_no_longer_open() {
    let older_reads = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (mut app, _) = App::for_test(Arc::new(CountingOlder {
        inner: Eventful {
            inner: DemoBackend::instant(),
            real_after: usize::MAX,
            // The first automatic page fails, so nothing is in flight when the person moves on.
            fail_from: Some(1),
        },
        older_reads: Arc::clone(&older_reads),
    }));
    app.start();
    pump(&mut app, |a| a.chats.loaded() && a.me.is_some());
    app.select_chat("demo-ada");
    pump(&mut app, |a| {
        a.state().is_some_and(|s| s.loaded && !s.is_fetching())
    });
    app.select_chat("demo-bob");
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    older_reads.lock().unwrap().clear();
    // An automatic page for the chat left behind arrives late (as one in flight would): it is taken in, but it does
    // not ask for another.
    let events: Vec<Msg> = (0..12).map(|i| Eventful::event(i, 3)).collect();
    app.on_event(Ev::Messages {
        chat_id: "demo-ada".into(),
        fetch: Fetch::Older { automatic: true },
        result: Ok(Page {
            messages: events,
            older: Some("4".into()),
        }),
    });
    for _ in 0..10 {
        app.on_tick();
    }
    let reads = older_reads.lock().unwrap();
    assert!(
        !reads.iter().any(|id| id == "demo-ada"),
        "no more automatic pages for a chat that is no longer open: {reads:?}"
    );
}
#[test]
fn reopening_a_now_read_chat_clears_the_new_divider() {
    let (mut app, _) = app_and_fakes();
    let ada_id = "demo-ada".to_string();
    app.select_chat(&ada_id);
    pump(&mut app, |a| a.state().is_some_and(|s| s.loaded));
    let marker_when_unread = app
        .chats
        .items()
        .iter()
        .find(|c| c.id == ada_id)
        .and_then(|c| c.last_read);
    assert!(
        marker_when_unread.is_some(),
        "chat should have a read marker"
    );
    if let Some(st) = app.states.get(&ada_id) {
        assert_eq!(
            st.unread_marker, marker_when_unread,
            "marker should be set when opening unread chat"
        );
    }
    let me_id = app.me_id().to_string();
    app.state_mut().unwrap().edit_messages(|msgs| {
        for m in msgs {
            if m.from_id.as_ref().is_some_and(|from| from != &me_id) {
                m.modified = Utc::now() - chrono::Duration::hours(2);
                m.created = m.modified;
            }
        }
    });
    app.read.mark_local(ada_id.clone(), Utc::now());
    app.select_chat("demo-bob");
    app.select_chat(&ada_id);
    if let Some(st) = app.states.get(&ada_id) {
        assert_eq!(
            st.unread_marker, None,
            "the unread marker must be cleared when reopening a now-read chat"
        );
    }
}

#[test]
fn unread_marker_is_part_of_transcript_key() {
    use crate::transcript::TranscriptKey;
    let key1 = TranscriptKey {
        width: 80,
        version: 1,
        images: 0,
        mode: crate::imgart::ImgMode::Blocks,
        spinner: 0,
        day: chrono::Utc::now().date_naive(),
        unread_marker: Some(Utc::now() - chrono::Duration::hours(1)),
        unlisted: Default::default(),
        me: "me".into(),
    };
    let key2 = TranscriptKey {
        unread_marker: None,
        ..key1.clone()
    };
    assert_ne!(
        key1, key2,
        "transcript key must differ when unread marker changes"
    );
    let key3 = TranscriptKey {
        me: "someone-else".into(),
        ..key1.clone()
    };
    assert_ne!(
        key1, key3,
        "transcript key must differ for another signed-in account"
    );
}

mod attachments;
mod banner;
mod gfx;
mod lanes;
mod message_files;
mod message_pictures;
mod posting;
mod saving;
mod search;
mod settings_dialog;
mod sleeping;
mod teams;
