//! Manual Grok interoperability test against the production vtteams stdio bridge.
//!
//! Run with:
//! `cargo test --locked --features acp-probe --test grok_mcp_bridge -- --ignored --nocapture`

#[allow(dead_code)]
#[path = "../src/agent/link.rs"]
mod link;
#[allow(dead_code)]
#[path = "../src/agent/mcp.rs"]
mod mcp;
#[allow(dead_code)]
#[path = "../src/testdir.rs"]
mod testdir;

mod config {
    use std::path::PathBuf;

    pub fn runtime_dir() -> Option<PathBuf> {
        None
    }

    pub fn cache_dir() -> Result<PathBuf, String> {
        Err("integration test uses a private temporary endpoint".to_owned())
    }

    pub fn temp_dir() -> PathBuf {
        std::env::temp_dir()
    }
}

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::SessionMessage;
use agent_client_protocol::v1::schema::{
    AuthMethod, AuthenticateRequest, EnvVariable, InitializeRequest, McpServer as AcpMcpServer,
    McpServerStdio, NewSessionRequest, PermissionOptionKind, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome,
};
use agent_client_protocol::{AcpAgent, Client, Error as AcpError};
use link::SessionId;
use mcp::{McpEndpoint, McpMethod, McpResponse};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

const TEST_TIMEOUT: Duration = Duration::from_secs(150);
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const SYNTHETIC_RESULT: &str = "vtteams-bridge-synthetic-only";

#[test]
#[ignore = "requires an installed Grok CLI with provider authentication already configured"]
fn grok_discovers_and_calls_a_tool_through_the_real_vtteams_bridge() {
    let endpoint_session = SessionId::new(1);
    let (requests, received) = mpsc::channel();
    let mut endpoint = McpEndpoint::spawn(endpoint_session, requests)
        .expect("create the private vtteams MCP endpoint");
    let bridge_executable = PathBuf::from(env!("CARGO_BIN_EXE_vtteams"));
    let declaration = endpoint.declaration(bridge_executable);
    let environment = declaration
        .env
        .into_iter()
        .map(|(name, value)| {
            EnvVariable::new(
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let bridge_server = AcpMcpServer::Stdio(
        McpServerStdio::new(declaration.name, declaration.command)
            .args(
                declaration
                    .args
                    .into_iter()
                    .map(|argument| argument.to_string_lossy().into_owned())
                    .collect(),
            )
            .env(environment),
    );
    let tool_list_seen = Arc::new(AtomicBool::new(false));
    let tool_call_seen = Arc::new(AtomicBool::new(false));
    let tool_result_sent = Arc::new(AtomicBool::new(false));
    let observed_protocol_version = Arc::new(Mutex::new(None));
    let stop_host = Arc::new(AtomicBool::new(false));
    let host_tool_list_seen = Arc::clone(&tool_list_seen);
    let host_tool_call_seen = Arc::clone(&tool_call_seen);
    let host_tool_result_sent = Arc::clone(&tool_result_sent);
    let host_observed_protocol_version = Arc::clone(&observed_protocol_version);
    let host_stop = Arc::clone(&stop_host);
    let host = thread::spawn(move || {
        while !host_stop.load(Ordering::Acquire) {
            match received.recv_timeout(Duration::from_millis(100)) {
                Ok(request) => match request.method {
                    McpMethod::ListTools => {
                        host_tool_list_seen.store(true, Ordering::Release);
                        if let Some(version) = request.protocol_version.as_ref()
                            && let Ok(mut observed) = host_observed_protocol_version.lock()
                        {
                            *observed = Some(version.clone());
                        }
                        let _ = request.response.send(McpResponse::Result(json!({
                            "tools": [{
                                "name": "teams_me",
                                "description": "Return a synthetic vtteams bridge test value.",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": {},
                                    "additionalProperties": false
                                }
                            }]
                        })));
                    }
                    McpMethod::Call { name, .. } if name == "teams_me" => {
                        host_tool_call_seen.store(true, Ordering::Release);
                        let sent = request
                            .response
                            .send(McpResponse::Result(json!({
                                "content": [{
                                    "type": "text",
                                    "text": SYNTHETIC_RESULT
                                }],
                                "isError": false
                            })))
                            .is_ok();
                        host_tool_result_sent.store(sent, Ordering::Release);
                    }
                    McpMethod::Call { .. } => {
                        let _ = request.response.send(McpResponse::Error {
                            code: -32602,
                            message: "unexpected synthetic tool".to_owned(),
                        });
                    }
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let workspace = testdir::TestDir::new("grok-mcp-bridge");
    let agent_args = ["grok", "agent", "stdio"];
    let agent = AcpAgent::from_args(agent_args.iter()).expect("prepare the Grok ACP process");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_time()
        .build()
        .expect("create the ACP test runtime");

    let result = runtime.block_on(async {
        tokio::time::timeout(TEST_TIMEOUT, async {
            Client
                .v1()
                .name("vtteams-grok-bridge-smoke")
                .on_receive_request(
                    async |request: RequestPermissionRequest, responder, _connection| {
                        let option = request.options.iter().find(|option| {
                            option.kind == PermissionOptionKind::AllowOnce
                        });
                        let response = if let Some(option) = option {
                            RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
                                SelectedPermissionOutcome::new(option.option_id.clone()),
                            ))
                        } else {
                            RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
                        };
                        responder.respond(response)
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(agent, async |connection| {
                    let initialized = tokio::time::timeout(
                        Duration::from_secs(30),
                        connection
                            .send_request(InitializeRequest::new(ProtocolVersion::V1))
                            .block_task(),
                    )
                    .await
                    .map_err(|_| AcpError::internal_error().data("initialize timeout"))?
                    .map_err(|_| AcpError::internal_error().data("initialize failed"))?;
                    if let Some(method) = initialized.auth_methods.iter().find(|method| {
                        method.id().to_string() == "cached_token"
                            && matches!(method, AuthMethod::Agent(_))
                    }) {
                        let mut meta = serde_json::Map::new();
                        meta.insert("headless".to_owned(), Value::Bool(true));
                        connection
                            .send_request(AuthenticateRequest::new(method.id().clone()).meta(meta))
                            .block_task()
                            .await?;
                    }

                    let session_request =
                        NewSessionRequest::new(workspace.to_path_buf()).mcp_servers(vec![
                            bridge_server,
                        ]);
                    connection
                        .build_session_from(session_request)
                        .block_task()
                        .run_until(async |setup| {
                            let mut session = setup.session;
                            session.send_prompt(
                                "Call the read-only teams_me tool exactly once. Report only the returned value.",
                            )?;
                            loop {
                                match session.read_update().await? {
                                    SessionMessage::PromptResponse(Ok(_)) => return Ok(()),
                                    SessionMessage::PromptResponse(Err(_)) => {
                                        return Err(AcpError::internal_error()
                                            .data("Grok prompt failed"));
                                    }
                                    _ => {}
                                }
                            }
                        })
                        .await
                        .map_err(|_| AcpError::internal_error().data("session setup failed"))?;
                    Ok::<(), AcpError>(())
                })
                .await
                .map_err(|_| AcpError::internal_error().data("ACP connection failed"))
        })
        .await
    });
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    endpoint.shutdown();
    stop_host.store(true, Ordering::Release);
    let _ = host.join();

    assert!(
        result.is_ok_and(|result| result.is_ok()),
        "Grok ACP session did not complete against the actual vtteams bridge"
    );
    assert!(
        tool_list_seen.load(Ordering::Acquire),
        "Grok did not discover tools through the vtteams bridge"
    );
    assert!(
        tool_call_seen.load(Ordering::Acquire),
        "Grok did not call the synthetic teams_me tool through the vtteams bridge"
    );
    assert!(
        tool_result_sent.load(Ordering::Acquire),
        "the vtteams bridge did not deliver the synthetic tool result"
    );
    let dialect = observed_protocol_version
        .lock()
        .ok()
        .and_then(|version| version.clone())
        .unwrap_or_else(|| "session handshake without per-request version metadata".to_owned());
    eprintln!("vtteams bridge MCP request version: {dialect}");
}
