//! Phase 0 ACP/MCP interoperability probe.
//!
//! Run with a provider's ACP command after `--`, for example:
//! `cargo run --example acp_probe --features acp-probe -- --provider grok --permission allow-once -- <agent> <args...>`
//! The provider must already be signed in unless an ACP agent-auth method is selected.

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::SessionMessage;
use agent_client_protocol::v1::schema::{
    AuthMethod, AuthenticateRequest, CancelNotification, ContentBlock, InitializeRequest,
    McpServer, McpServerStdio, NewSessionRequest, PermissionOptionKind, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome,
    SessionNotification, SessionUpdate,
};
use agent_client_protocol::{AcpAgent, Agent, Client, Error as AcpError, LineDirection};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MCP_PROTOCOL_VERSION: &str = "2026-07-28";
const MCP_SERVER_NAME: &str = "synthetic-phase0";
const MCP_TOOL_NAME: &str = "synthetic_record";
const SYNTHETIC_RECORD: &str =
    r#"{"id":"phase0-synthetic-record","status":"ok","value":"synthetic-only"}"#;
const MAX_MCP_LINE_BYTES: usize = 1024 * 1024;
const MAX_RENDERED_CHARS: usize = 32 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
const SESSION_TIMEOUT: Duration = Duration::from_secs(180);
const CANCEL_REPLY_TIMEOUT: Duration = Duration::from_secs(20);
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_STDERR_TAIL_BYTES: usize = 16 * 1024;
const MAX_ERROR_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_ERROR_DATA_BYTES: usize = 16 * 1024;
const MAX_ERROR_DATA_PREVIEW_BYTES: usize = 2 * 1024;
const MAX_DIAGNOSTIC_BYTES: usize = 256 * 1024;
const MAX_MCP_OBSERVATION_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
enum PermissionMode {
    AllowOnce,
    RejectOnce,
    Cancel,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ProbeStage {
    #[default]
    Connect,
    Initialize,
    Authenticate,
    SessionSetup,
    Prompt,
    Cancellation,
    Shutdown,
}

#[derive(Clone, Debug, Serialize)]
struct AcpErrorDiagnostic {
    code: i32,
    message: String,
    data: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
struct FailureDiagnostic {
    provider: String,
    provider_auth_path: String,
    stage: ProbeStage,
    failure: String,
    shutdown: &'static str,
    acp_error: Option<AcpErrorDiagnostic>,
    child_stderr_tail: Option<String>,
    mcp: McpObservation,
}

#[derive(Debug, Default)]
struct BoundedTextTail {
    bytes: VecDeque<u8>,
}

impl BoundedTextTail {
    fn push_line(&mut self, line: &str) {
        for byte in line.bytes().chain(std::iter::once(b'\n')) {
            self.bytes.push_back(byte);
            if self.bytes.len() > MAX_STDERR_TAIL_BYTES {
                self.bytes.pop_front();
            }
        }
    }

    fn snapshot(&self) -> String {
        let bytes = self.bytes.iter().copied().collect::<Vec<_>>();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn capture_debug_line(tail: &Mutex<BoundedTextTail>, line: &str, direction: LineDirection) {
    if direction == LineDirection::Stderr
        && let Ok(mut tail) = tail.lock()
    {
        tail.push_line(line);
    }
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<bool> {
    line.clear();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(!line.is_empty());
        }
        let through_newline = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        let remaining = max_bytes.saturating_add(1).saturating_sub(line.len());
        let consumed = through_newline.min(remaining);
        line.extend_from_slice(&available[..consumed]);
        reader.consume(consumed);
        if line.len() > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "JSON-RPC line exceeds probe limit",
            ));
        }
        if consumed == through_newline {
            return Ok(true);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum AuthPath {
    GrokPreconfigured,
    GrokApiKeyEnv,
    GrokCachedToken,
    ProviderManaged,
    AcpAgent,
}

impl AuthPath {
    fn as_str(self) -> &'static str {
        match self {
            Self::GrokPreconfigured => "grok-preconfigured",
            Self::GrokApiKeyEnv => "grok-api-key-env",
            Self::GrokCachedToken => "grok-cached-token",
            Self::ProviderManaged => "provider-managed",
            Self::AcpAgent => "acp-agent-authenticate",
        }
    }
}

#[derive(Debug)]
struct Cli {
    provider: String,
    auth_path: Option<AuthPath>,
    auth_method_id: Option<String>,
    permission: PermissionMode,
    cancel_after: Duration,
    diagnostic_file: bool,
    agent_args: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct McpObservation {
    connected: bool,
    dialect: Option<String>,
    observed_versions: Vec<String>,
    tools_list_seen: bool,
    tool_call_seen: bool,
    tool_result_written: bool,
}

#[derive(Debug, Default)]
struct PermissionObservation {
    requests: u32,
    decision: Option<String>,
}

#[derive(Debug, Serialize)]
struct ProbeSummary {
    provider: String,
    provider_auth_path: String,
    acp_sdk: &'static str,
    acp_protocol: &'static str,
    negotiated_protocol_version: Value,
    advertised_agent_capabilities: Value,
    advertised_auth_methods: Value,
    permission_requests: u32,
    permission_decision: Option<String>,
    streamed_turn_stop_reason: Option<String>,
    cancellation_sent: bool,
    cancellation_stop_reason: Option<String>,
    mcp: McpObservation,
    shutdown: &'static str,
}

#[derive(Debug, Default)]
struct ProbeCore {
    negotiated_protocol_version: Value,
    advertised_agent_capabilities: Value,
    advertised_auth_methods: Value,
    provider_auth_path: Option<String>,
    permission_requests: u32,
    permission_decision: Option<String>,
    streamed_turn_stop_reason: Option<String>,
    cancellation_sent: bool,
    cancellation_stop_reason: Option<String>,
}

struct DisposableWorkspace {
    root: PathBuf,
    path: PathBuf,
    report_path: PathBuf,
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

impl DisposableWorkspace {
    fn create() -> io::Result<Self> {
        let base = std::env::temp_dir();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = base.join(format!("vtteams-acp-probe-{}-{nonce}", process::id()));
        create_private_dir(&root)?;
        let path = root.join("workspace");
        create_private_dir(&path)?;
        let report_path = root.join("mcp-observation.json");
        Ok(Self {
            root,
            path,
            report_path,
        })
    }
}

impl Drop for DisposableWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn main() {
    let result = run();
    if result.is_err() {
        eprintln!("ACP probe failed.");
        process::exit(1);
    }
}

fn run() -> Result<(), ()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.first().is_some_and(|arg| arg == "--mcp-server") {
        let report_path = args.get(1).ok_or(())?;
        return run_mcp_server(Path::new(report_path)).map_err(|_| ());
    }

    let cli = parse_args(args)?;
    let workspace = DisposableWorkspace::create().map_err(|_| ())?;
    let executable = std::env::current_exe().map_err(|_| ())?;
    let report_path = workspace.report_path.to_string_lossy().into_owned();
    let mcp = McpServer::Stdio(
        McpServerStdio::new(MCP_SERVER_NAME, executable)
            .args(vec!["--mcp-server".to_owned(), report_path]),
    );
    let stderr_tail = Arc::new(Mutex::new(BoundedTextTail::default()));
    let stderr_callback_tail = Arc::clone(&stderr_tail);
    let agent = AcpAgent::from_args(cli.agent_args.iter())
        .map_err(|_| ())?
        .with_debug(move |line, direction| {
            capture_debug_line(&stderr_callback_tail, line, direction);
        });
    let permission_observation = Arc::new(Mutex::new(PermissionObservation::default()));
    let permission_handler_observation = Arc::clone(&permission_observation);
    let probe_core = Arc::new(Mutex::new(ProbeCore::default()));
    let callback_probe_core = Arc::clone(&probe_core);
    let probe_stage = Arc::new(Mutex::new(ProbeStage::Connect));
    let callback_probe_stage = Arc::clone(&probe_stage);
    let permission_mode = cli.permission;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_time()
        .build()
        .map_err(|_| ())?;
    set_probe_stage(&probe_stage, ProbeStage::Connect);
    let connection_result = runtime.block_on(async {
        tokio::time::timeout(
            CONNECT_TIMEOUT
                + Duration::from_secs(30)
                + SESSION_TIMEOUT
                + Duration::from_secs(60)
                + CANCEL_REPLY_TIMEOUT
                + Duration::from_secs(4),
            async {
            Client
                .v1()
                .name("vtteams-acp-phase0-probe")
                .on_receive_request(
                    async move |request: RequestPermissionRequest, responder, _connection| {
                        let decision = match permission_mode {
                            PermissionMode::AllowOnce => {
                                request.options.iter().find(|option| {
                                    option.kind == PermissionOptionKind::AllowOnce
                                })
                            }
                            PermissionMode::RejectOnce => {
                                request.options.iter().find(|option| {
                                    option.kind == PermissionOptionKind::RejectOnce
                                })
                            }
                            PermissionMode::Cancel => None,
                        };
                        let response = if let Some(option) = decision {
                            RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
                                SelectedPermissionOutcome::new(option.option_id.clone()),
                            ))
                        } else {
                            RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
                        };
                        if let Ok(mut observation) = permission_handler_observation.lock() {
                            observation.requests = observation.requests.saturating_add(1);
                            observation.decision = Some(if decision.is_some() {
                                match permission_mode {
                                    PermissionMode::AllowOnce => "allow-once".to_owned(),
                                    PermissionMode::RejectOnce => "reject-once".to_owned(),
                                    PermissionMode::Cancel => "cancel".to_owned(),
                                }
                            } else {
                                "cancelled-no-matching-option".to_owned()
                            });
                        }
                        eprintln!(
                            "ACP permission request received; replying with {}.",
                            if decision.is_some() {
                                match permission_mode {
                                    PermissionMode::AllowOnce => "allow-once",
                                    PermissionMode::RejectOnce => "reject-once",
                                    PermissionMode::Cancel => "cancel",
                                }
                            } else {
                                "cancel"
                            }
                        );
                        responder.respond(response)
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(agent, async |connection| {
                    set_probe_stage(&callback_probe_stage, ProbeStage::Initialize);
                    let init_response = tokio::time::timeout(
                        Duration::from_secs(30),
                        connection
                            .send_request(InitializeRequest::new(ProtocolVersion::V1))
                            .block_task(),
                    )
                    .await
                    .map_err(|_| AcpError::internal_error().data("initialize timeout"))?
                    ?;

                    print_initialize_observation(&init_response);
                    if let Ok(mut core) = callback_probe_core.lock() {
                        core.negotiated_protocol_version =
                            serde_json::to_value(init_response.protocol_version).unwrap_or(Value::Null);
                        core.advertised_agent_capabilities = serde_json::to_value(
                            &init_response.agent_capabilities,
                        )
                        .unwrap_or(Value::Null);
                        core.advertised_auth_methods =
                            safe_auth_methods(&init_response.auth_methods);
                    }
                    let grok_key_is_set = std::env::var_os("XAI_API_KEY")
                        .is_some_and(|value| !value.is_empty());
                    let automatic_grok_method = if cli.provider == "grok"
                        && !matches!(cli.auth_path, Some(AuthPath::ProviderManaged))
                        && cli.auth_method_id.is_none()
                    {
                        Some(if grok_key_is_set {
                            "xai.api_key"
                        } else {
                            "cached_token"
                        })
                    } else {
                        None
                    };
                    let requested_method_id = cli
                        .auth_method_id
                        .as_deref()
                        .or(automatic_grok_method);
                    let selected_method = requested_method_id.and_then(|method_id| {
                        init_response
                            .auth_methods
                            .iter()
                            .find(|method| method.id().to_string() == method_id)
                    });
                    let selected_auth_path = if let Some(method) = selected_method {
                        set_probe_stage(&callback_probe_stage, ProbeStage::Authenticate);
                        if !matches!(method, AuthMethod::Agent(_)) {
                            return Err(AcpError::internal_error()
                                .data("terminal auth methods need a separate interactive login"));
                        }
                        let selected_path = if cli.provider == "grok"
                            && method.id().to_string() == "xai.api_key"
                        {
                            AuthPath::GrokApiKeyEnv
                        } else if cli.provider == "grok"
                            && method.id().to_string() == "cached_token"
                        {
                            AuthPath::GrokCachedToken
                        } else {
                            AuthPath::AcpAgent
                        };
                        if let Ok(mut core) = callback_probe_core.lock() {
                            core.provider_auth_path = Some(selected_path.as_str().to_owned());
                        }
                        let request = if cli.provider == "grok" {
                            let mut meta = serde_json::Map::new();
                            meta.insert("headless".to_owned(), Value::Bool(true));
                            AuthenticateRequest::new(method.id().clone()).meta(meta)
                        } else {
                            AuthenticateRequest::new(method.id().clone())
                        };
                        connection.send_request(request).block_task().await?;
                        selected_path
                    } else {
                        cli.auth_path.unwrap_or_else(|| {
                            if cli.provider == "grok" {
                                AuthPath::GrokPreconfigured
                            } else {
                                AuthPath::ProviderManaged
                            }
                        })
                    };
                    if let Ok(mut core) = callback_probe_core.lock() {
                        core.provider_auth_path = Some(selected_auth_path.as_str().to_owned());
                    }

                    set_probe_stage(&callback_probe_stage, ProbeStage::SessionSetup);
                    let session_request =
                        NewSessionRequest::new(workspace.path.clone()).mcp_servers(vec![mcp]);
                    let setup = connection
                        .build_session_from(session_request)
                        .block_task()
                        .run_until(async |setup| {
                            let mut session = setup.session;
                            set_probe_stage(&callback_probe_stage, ProbeStage::Prompt);
                            session.send_prompt(
                                "Phase 0 synthetic interoperability check. If the read-only MCP tool \
                                 synthetic_record is available, call it once. Reply only with whether \
                                 that tool call succeeded and the fixed synthetic value. Do not read, \
                                 write, or inspect workspace files, use the network, or call other tools.",
                            )?;
                            let (streamed_turn_stop_reason, _) =
                                tokio::time::timeout(
                                    SESSION_TIMEOUT,
                                    read_turn(&mut session, None, "streamed turn"),
                                )
                                .await
                                .map_err(|_| {
                                    AcpError::internal_error().data("streamed turn timeout")
                                })??;

                            set_probe_stage(&callback_probe_stage, ProbeStage::Cancellation);
                            session.send_prompt(
                                "This is a harmless cancellation check. Begin a short explanation \
                                 about the synthetic record, then stop when cancelled. Do not use \
                                 any tools or access files or the network.",
                            )?;
                            let cancellation = tokio::time::timeout(
                                cli.cancel_after + CANCEL_REPLY_TIMEOUT,
                                read_turn(
                                    &mut session,
                                    Some(cli.cancel_after),
                                    "cancellation turn",
                                ),
                            )
                            .await;
                            let (cancellation_stop_reason, cancellation_sent) =
                                match cancellation {
                                    Ok(Ok((reason, sent))) => (reason, sent),
                                    Ok(Err(error)) => return Err(error),
                                    Err(_) => (None, true),
                                };

                            Ok((
                                streamed_turn_stop_reason,
                                cancellation_sent,
                                cancellation_stop_reason,
                            ))
                        })
                        .await?;

                    let permission = permission_observation
                        .lock()
                        .map(|observation| {
                            (
                                observation.requests,
                                observation.decision.clone(),
                            )
                        })
                        .unwrap_or_default();
                    let (streamed_turn_stop_reason, cancellation_sent, cancellation_stop_reason) =
                        setup;
                    if let Ok(mut core) = callback_probe_core.lock() {
                        core.permission_requests = permission.0;
                        core.permission_decision = permission.1;
                        core.streamed_turn_stop_reason = streamed_turn_stop_reason;
                        core.cancellation_sent = cancellation_sent;
                        core.cancellation_stop_reason = cancellation_stop_reason;
                    }
                    set_probe_stage(&callback_probe_stage, ProbeStage::Shutdown);
                    Ok(())
                })
                .await
            },
        )
        .await
    });
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);

    let (shutdown, operation_ok, failure, acp_error) = match connection_result {
        Ok(Ok(())) => ("sdk-bounded-shutdown-completed", true, None, None),
        Ok(Err(error)) => (
            "sdk-bounded-shutdown-with-connection-error",
            false,
            Some("ACP connection returned an error".to_owned()),
            Some(error),
        ),
        Err(_) => {
            eprintln!(
                "ACP probe exceeded its time budget; the SDK is dropping the process connection."
            );
            (
                "probe-deadline-forced-process-termination",
                false,
                Some("Probe deadline expired".to_owned()),
                Some(AcpError::internal_error().data("probe deadline expired")),
            )
        }
    };
    let core = probe_core
        .lock()
        .map(|core| ProbeCore {
            negotiated_protocol_version: core.negotiated_protocol_version.clone(),
            advertised_agent_capabilities: core.advertised_agent_capabilities.clone(),
            advertised_auth_methods: core.advertised_auth_methods.clone(),
            provider_auth_path: core.provider_auth_path.clone(),
            permission_requests: core.permission_requests,
            permission_decision: core.permission_decision.clone(),
            streamed_turn_stop_reason: core.streamed_turn_stop_reason.clone(),
            cancellation_sent: core.cancellation_sent,
            cancellation_stop_reason: core.cancellation_stop_reason.clone(),
        })
        .unwrap_or_default();
    let mcp_observation = read_mcp_observation(&workspace.report_path).unwrap_or_default();
    let auth_path = core.provider_auth_path.unwrap_or_else(|| {
        cli.auth_path
            .unwrap_or_else(|| {
                if cli.provider == "grok" {
                    AuthPath::GrokPreconfigured
                } else {
                    AuthPath::ProviderManaged
                }
            })
            .as_str()
            .to_owned()
    });
    let summary = ProbeSummary {
        provider: cli.provider.clone(),
        provider_auth_path: auth_path.clone(),
        acp_sdk: "agent-client-protocol 5.6.1",
        acp_protocol: "ACP v1",
        negotiated_protocol_version: core.negotiated_protocol_version,
        advertised_agent_capabilities: core.advertised_agent_capabilities,
        advertised_auth_methods: core.advertised_auth_methods,
        permission_requests: core.permission_requests,
        permission_decision: core.permission_decision,
        streamed_turn_stop_reason: core.streamed_turn_stop_reason,
        cancellation_sent: core.cancellation_sent,
        cancellation_stop_reason: core.cancellation_stop_reason,
        mcp: mcp_observation,
        shutdown,
    };
    print_summary(&summary);

    if operation_ok {
        Ok(())
    } else {
        let tail = stderr_tail
            .lock()
            .map(|tail| tail.snapshot())
            .ok()
            .filter(|tail| !tail.is_empty());
        let diagnostic = FailureDiagnostic {
            provider: cli.provider,
            provider_auth_path: auth_path,
            stage: probe_stage.lock().map(|stage| *stage).unwrap_or_default(),
            failure: failure.unwrap_or_else(|| "ACP probe failed".to_owned()),
            shutdown,
            acp_error: acp_error.map(|error| AcpErrorDiagnostic {
                code: i32::from(error.code),
                message: truncate_utf8(&error.message, MAX_ERROR_MESSAGE_BYTES),
                data: bounded_error_data(error.data),
            }),
            child_stderr_tail: tail,
            mcp: summary.mcp,
        };
        if cli.diagnostic_file {
            match write_failure_diagnostic(&diagnostic) {
                Ok(path) => eprintln!(
                    "ACP failure diagnostics saved to {}.",
                    escape_controls(&path.display().to_string())
                ),
                Err(_) => eprintln!("ACP failure diagnostics could not be saved."),
            }
        } else {
            let stderr = io::stderr();
            if write_failure_diagnostic_to(&mut stderr.lock(), &diagnostic).is_err() {
                eprintln!("ACP failure diagnostics could not be printed.");
            }
        }
        Err(())
    }
}

async fn read_turn(
    session: &mut agent_client_protocol::v1::ActiveSession<'_, Agent>,
    cancel_after: Option<Duration>,
    label: &str,
) -> Result<(Option<String>, bool), AcpError> {
    let mut cancellation_timer = Box::pin(tokio::time::sleep(
        cancel_after.unwrap_or(Duration::from_secs(86_400)),
    ));
    let mut cancellation_sent = false;
    let mut rendered_chars = 0usize;

    loop {
        tokio::select! {
            _ = &mut cancellation_timer, if cancel_after.is_some() && !cancellation_sent => {
                session.connection()
                    .send_notification_to(
                        Agent,
                        CancelNotification::new(session.session_id().clone()),
                    )?;
                cancellation_sent = true;
                eprintln!("Sent ACP session/cancel for the {label}.");
            }
            message = session.read_update() => {
                match message? {
                    SessionMessage::PromptResponse(Ok(response)) => {
                        eprintln!("{label} completed with stop reason {:?}.", response.stop_reason);
                        return Ok((Some(format!("{:?}", response.stop_reason)), cancellation_sent));
                    }
                    SessionMessage::PromptResponse(Err(error)) => {
                        eprintln!("{label} ended with an ACP prompt error.");
                        return Err(error);
                    }
                    SessionMessage::Message(dispatch) => {
                        if let Ok(Ok(notification)) =
                            dispatch.into_raw().into_notification::<SessionNotification>()
                            && let SessionUpdate::AgentMessageChunk(chunk) = notification.update
                            && let ContentBlock::Text(text) = chunk.content
                        {
                            rendered_chars = render_stream(&text.text, rendered_chars);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn render_stream(text: &str, rendered_chars: usize) -> usize {
    let mut output = io::stdout().lock();
    let mut count = rendered_chars;
    for character in text.chars() {
        if count >= MAX_RENDERED_CHARS {
            break;
        }
        if character.is_control() {
            let _ = write!(output, "\\u{{{:04x}}}", u32::from(character));
        } else {
            let _ = write!(output, "{character}");
        }
        count += 1;
    }
    let _ = output.flush();
    count
}

/// Say what is wrong with the command line. Only fixed text and the option's own name are printed, never a value.
fn usage<T>(message: &str) -> Result<T, ()> {
    eprintln!("{}", usage_text(message));
    Err(())
}

fn usage_text(message: &str) -> String {
    format!("ACP probe: {}.", escape_controls(message))
}

fn parse_args(args: Vec<String>) -> Result<Cli, ()> {
    // `--help` works without the `--` and agent command that everything else needs.
    if args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--help" || arg == "-h")
    {
        print_help();
        process::exit(0);
    }
    let Some(separator) = args.iter().position(|arg| arg == "--") else {
        return usage("missing `--` before the agent command");
    };
    let agent_args = args[separator + 1..].to_vec();
    if agent_args.is_empty() {
        return usage("no agent command after `--`");
    }

    let mut provider = "custom".to_owned();
    let mut auth_path = None;
    let mut auth_method_id = None;
    let mut permission = PermissionMode::AllowOnce;
    let mut cancel_after = Duration::from_secs(2);
    let mut diagnostic_file = false;
    let mut index = 0;
    while index < separator {
        let option = args[index].as_str();
        index += 1;
        let value = |index: &mut usize| -> Result<&str, ()> {
            let Some(value) = args.get(*index) else {
                return usage(&format!("{option} needs a value"));
            };
            *index += 1;
            Ok(value)
        };
        match option {
            "--help" | "-h" => {
                print_help();
                process::exit(0);
            }
            "--provider" => {
                provider = value(&mut index)?.to_owned();
                if !matches!(provider.as_str(), "grok" | "claude" | "codex" | "custom") {
                    return usage("--provider must be grok, claude, codex or custom");
                }
            }
            "--auth-path" => {
                auth_path = Some(match value(&mut index)? {
                    "grok-preconfigured" => AuthPath::GrokPreconfigured,
                    "provider-managed" => AuthPath::ProviderManaged,
                    "acp" => AuthPath::AcpAgent,
                    _ => {
                        return usage(
                            "--auth-path must be grok-preconfigured, provider-managed or acp",
                        );
                    }
                });
            }
            "--auth-method" => {
                auth_method_id = Some(value(&mut index)?.to_owned());
                auth_path = Some(AuthPath::AcpAgent);
            }
            "--permission" => {
                permission = match value(&mut index)? {
                    "allow-once" => PermissionMode::AllowOnce,
                    "reject-once" => PermissionMode::RejectOnce,
                    "cancel" => PermissionMode::Cancel,
                    _ => {
                        return usage("--permission must be allow-once, reject-once or cancel");
                    }
                };
            }
            "--cancel-after-ms" => {
                let Ok(millis) = value(&mut index)?.parse::<u64>() else {
                    return usage("--cancel-after-ms needs a number of milliseconds");
                };
                if millis > 60_000 {
                    return usage("--cancel-after-ms must be 0..60000");
                }
                cancel_after = Duration::from_millis(millis);
            }
            "--diagnostic-file" => diagnostic_file = true,
            _ => return usage(&format!("unknown option {option} (see --help)")),
        }
    }
    if matches!(auth_path, Some(AuthPath::AcpAgent)) && auth_method_id.is_none() {
        return usage("--auth-path acp needs --auth-method");
    }
    Ok(Cli {
        provider,
        auth_path,
        auth_method_id,
        permission,
        cancel_after,
        diagnostic_file,
        agent_args,
    })
}

fn print_help() {
    println!(
        "Usage: cargo run --example acp_probe --features acp-probe -- [OPTIONS] -- <agent-command> [agent-args...]\n\
         Options:\n\
           --provider <grok|claude|codex|custom>\n\
           --auth-path <grok-preconfigured|provider-managed|acp>\n\
           --auth-method <advertised-agent-auth-id>\n\
           --permission <allow-once|reject-once|cancel>\n\
           --cancel-after-ms <0..60000>\n\
           --diagnostic-file (save failures to a private temp file instead of stderr)\n\
         The working directory is a new temporary directory; no command or credential values are printed."
    );
}

fn print_initialize_observation(response: &agent_client_protocol::v1::schema::InitializeResponse) {
    let capabilities =
        serde_json::to_string(&response.agent_capabilities).unwrap_or_else(|_| "null".to_owned());
    let auth_methods = serde_json::to_string(&safe_auth_methods(&response.auth_methods))
        .unwrap_or_else(|_| "[]".to_owned());
    eprintln!(
        "ACP initialized: negotiated={:?}; capabilities={capabilities}; advertised_auth_methods={auth_methods}",
        response.protocol_version
    );
}

fn safe_auth_methods(methods: &[AuthMethod]) -> Value {
    Value::Array(
        methods
            .iter()
            .map(|method| {
                let kind = match method {
                    AuthMethod::Agent(_) => "agent",
                    AuthMethod::Terminal(_) => "terminal",
                    _ => "other",
                };
                json!({
                    "id": method.id().to_string(),
                    "name": escape_controls(method.name()),
                    "kind": kind,
                })
            })
            .collect(),
    )
}

fn print_summary(summary: &ProbeSummary) {
    match serde_json::to_string_pretty(summary) {
        Ok(json) => println!("{json}"),
        Err(_) => println!("{{\"probe_summary\":\"unavailable\"}}"),
    }
}

fn escape_controls(input: &str) -> String {
    let mut escaped = String::new();
    for character in input.chars().take(512) {
        if character.is_control() {
            use std::fmt::Write as _;
            let _ = write!(escaped, "\\u{{{:04x}}}", u32::from(character));
        } else {
            escaped.push(character);
        }
    }
    escaped
}

fn read_mcp_observation(path: &Path) -> io::Result<McpObservation> {
    let file = File::open(path)?;
    let mut bytes = Vec::with_capacity(MAX_MCP_OBSERVATION_BYTES.min(4096));
    file.take((MAX_MCP_OBSERVATION_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_MCP_OBSERVATION_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "MCP observation exceeds probe limit",
        ));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

fn set_probe_stage(stage: &Mutex<ProbeStage>, next: ProbeStage) {
    if let Ok(mut stage) = stage.lock() {
        *stage = next;
    }
}

fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_owned()
}

#[derive(Debug)]
struct BoundedJsonWriter {
    prefix: Vec<u8>,
    written: usize,
    max_bytes: usize,
    max_prefix_bytes: usize,
}

impl BoundedJsonWriter {
    fn new(max_bytes: usize, max_prefix_bytes: usize) -> Self {
        Self {
            prefix: Vec::with_capacity(max_prefix_bytes),
            written: 0,
            max_bytes,
            max_prefix_bytes,
        }
    }

    fn keep_prefix(&mut self, bytes: &[u8]) {
        let remaining = self.max_prefix_bytes.saturating_sub(self.prefix.len());
        self.prefix
            .extend_from_slice(&bytes[..bytes.len().min(remaining)]);
    }
}

impl Write for BoundedJsonWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let Some(total) = self.written.checked_add(bytes.len()) else {
            self.keep_prefix(bytes);
            self.written = self.max_bytes.saturating_add(1);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "serialized ACP error data exceeds probe limit",
            ));
        };
        if total > self.max_bytes {
            self.keep_prefix(bytes);
            self.written = self.max_bytes.saturating_add(1);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "serialized ACP error data exceeds probe limit",
            ));
        }
        self.keep_prefix(bytes);
        self.written = total;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn bounded_error_data(data: Option<Value>) -> Option<Value> {
    let data = data?;
    let mut serialized = BoundedJsonWriter::new(MAX_ERROR_DATA_BYTES, MAX_ERROR_DATA_PREVIEW_BYTES);
    if serde_json::to_writer(&mut serialized, &data).is_ok() {
        return Some(data);
    }
    if serialized.prefix.is_empty() {
        return Some(json!({ "truncated": true }));
    }
    Some(json!({
        "truncated": true,
        "serialized_prefix": String::from_utf8_lossy(&serialized.prefix)
    }))
}

fn serialize_failure_diagnostic(diagnostic: &FailureDiagnostic) -> io::Result<Vec<u8>> {
    let mut diagnostic = diagnostic.clone();
    let mut bytes = serde_json::to_vec_pretty(&diagnostic).map_err(io::Error::other)?;
    if bytes.len() > MAX_DIAGNOSTIC_BYTES {
        diagnostic.failure = truncate_utf8(&diagnostic.failure, 512);
        diagnostic.provider = truncate_utf8(&diagnostic.provider, 128);
        diagnostic.provider_auth_path = truncate_utf8(&diagnostic.provider_auth_path, 128);
        diagnostic.child_stderr_tail = diagnostic
            .child_stderr_tail
            .as_deref()
            .map(|tail| truncate_utf8(tail, 1024));
        if let Some(error) = diagnostic.acp_error.as_mut() {
            error.message = truncate_utf8(&error.message, 1024);
            error.data = None;
        }
        bytes = serde_json::to_vec_pretty(&diagnostic).map_err(io::Error::other)?;
    }
    if bytes.len() > MAX_DIAGNOSTIC_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ACP diagnostic exceeded its size limit",
        ));
    }
    Ok(bytes)
}

fn write_failure_diagnostic_to(
    writer: &mut impl Write,
    diagnostic: &FailureDiagnostic,
) -> io::Result<()> {
    writer.write_all(b"ACP failure diagnostics:\n")?;
    writer.write_all(&serialize_failure_diagnostic(diagnostic)?)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn write_failure_diagnostic(diagnostic: &FailureDiagnostic) -> io::Result<PathBuf> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("vtteams-acp-failure-{}-{nonce}", process::id()));
    create_private_dir(&directory)?;

    let path = directory.join("diagnostic.json");
    let result = (|| {
        let bytes = serialize_failure_diagnostic(diagnostic)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(&bytes)?;
        file.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&directory);
    }
    result.map(|()| path)
}

fn write_mcp_observation(path: &Path, observation: &McpObservation) -> io::Result<()> {
    let bytes = serde_json::to_vec(observation).map_err(io::Error::other)?;
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(&bytes)
}

fn run_mcp_server(report_path: &Path) -> io::Result<()> {
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = io::stdout();
    let mut writer = stdout.lock();
    let mut observation = McpObservation::default();
    let mut line = Vec::new();

    loop {
        if !read_bounded_line(&mut reader, &mut line, MAX_MCP_LINE_BYTES)? {
            break;
        }
        let request: Value = match serde_json::from_slice(&line) {
            Ok(value) => value,
            Err(_) => {
                eprintln!("Synthetic MCP stub received malformed JSON-RPC.");
                continue;
            }
        };
        let method = request.get("method").and_then(Value::as_str).unwrap_or("");
        let id = request.get("id").cloned();
        if method.is_empty() {
            continue;
        }

        observation.connected = true;
        observe_mcp_dialect(method, &request, &mut observation);
        let response = match method {
            "initialize" => {
                let version = request
                    .pointer("/params/protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2024-11-05");
                Some(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": MCP_SERVER_NAME, "version": "0.1.0" }
                }))
            }
            "notifications/initialized" => None,
            "server/discover" => Some(json!({
                "resultType": "complete",
                "supportedVersions": [MCP_PROTOCOL_VERSION],
                "capabilities": { "tools": { "listChanged": false } },
                "_meta": { "io.modelcontextprotocol/serverInfo": {
                    "name": MCP_SERVER_NAME, "version": "0.1.0"
                }},
                "instructions": "One read-only tool returns a fixed synthetic record.",
                "ttlMs": 0,
                "cacheScope": "public"
            })),
            "tools/list" => {
                observation.tools_list_seen = true;
                if is_stateless_dialect(&observation) {
                    Some(json!({
                        "resultType": "complete",
                        "tools": [{
                            "name": MCP_TOOL_NAME,
                            "title": "Synthetic record",
                            "description": "Return one fixed, non-sensitive synthetic record.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {},
                                "additionalProperties": false
                            },
                            "annotations": {
                                "readOnlyHint": true,
                                "openWorldHint": false
                            }
                        }],
                        "_meta": { "io.modelcontextprotocol/serverInfo": {
                            "name": MCP_SERVER_NAME, "version": "0.1.0"
                        }},
                        "ttlMs": 0,
                        "cacheScope": "public"
                    }))
                } else {
                    Some(json!({
                        "tools": [{
                            "name": MCP_TOOL_NAME,
                            "description": "Return one fixed, non-sensitive synthetic record.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {},
                                "additionalProperties": false
                            }
                        }]
                    }))
                }
            }
            "tools/call" => {
                let tool_name = request
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if tool_name == MCP_TOOL_NAME {
                    observation.tool_call_seen = true;
                    if is_stateless_dialect(&observation) {
                        Some(json!({
                            "resultType": "complete",
                            "content": [{ "type": "text", "text": SYNTHETIC_RECORD }],
                            "structuredContent": {
                                "id": "phase0-synthetic-record",
                                "status": "ok",
                                "value": "synthetic-only"
                            },
                            "isError": false,
                            "_meta": { "io.modelcontextprotocol/serverInfo": {
                                "name": MCP_SERVER_NAME, "version": "0.1.0"
                            }}
                        }))
                    } else {
                        Some(json!({
                            "content": [{ "type": "text", "text": SYNTHETIC_RECORD }],
                            "isError": false
                        }))
                    }
                } else {
                    if is_stateless_dialect(&observation) {
                        Some(json!({
                            "resultType": "complete",
                            "content": [{ "type": "text", "text": "Unknown synthetic tool." }],
                            "isError": true
                        }))
                    } else {
                        Some(json!({
                            "content": [{ "type": "text", "text": "Unknown synthetic tool." }],
                            "isError": true
                        }))
                    }
                }
            }
            "ping" => Some(json!({})),
            _ => {
                if let Some(id) = id {
                    let error = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": "Method not found" }
                    });
                    serde_json::to_writer(&mut writer, &error)?;
                    writer.write_all(b"\n")?;
                    writer.flush()?;
                }
                write_mcp_observation(report_path, &observation)?;
                continue;
            }
        };

        if let (Some(id), Some(result)) = (id, response) {
            let response = json!({ "jsonrpc": "2.0", "id": id, "result": result });
            serde_json::to_writer(&mut writer, &response)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
            if method == "tools/call"
                && request.pointer("/params/name").and_then(Value::as_str) == Some(MCP_TOOL_NAME)
            {
                observation.tool_result_written = true;
            }
        }
        write_mcp_observation(report_path, &observation)?;
    }
    Ok(())
}

fn observe_mcp_dialect(method: &str, request: &Value, observation: &mut McpObservation) {
    let version = request
        .pointer("/params/_meta/io.modelcontextprotocol~1protocolVersion")
        .and_then(Value::as_str)
        .or_else(|| {
            request
                .pointer("/_meta/io.modelcontextprotocol~1protocolVersion")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            request
                .pointer("/params/_meta/protocolVersion")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            request
                .pointer("/_meta/protocolVersion")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            request
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
        });
    if let Some(version) = version {
        let version = truncate_utf8(version, 128);
        if observation.observed_versions.len() < 8
            && !observation.observed_versions.contains(&version)
        {
            observation.observed_versions.push(version);
        }
        observation.dialect = Some("stateless-per-request-meta".to_owned());
    }
    if method == "server/discover" {
        observation.dialect = Some("stateless-discover-per-request-meta".to_owned());
    } else if method == "initialize" && observation.dialect.is_none() {
        observation.dialect = Some("legacy-initialize-handshake".to_owned());
    }
}

fn is_stateless_dialect(observation: &McpObservation) -> bool {
    observation
        .dialect
        .as_deref()
        .is_some_and(|dialect| dialect.starts_with("stateless"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_failure_diagnostic() -> FailureDiagnostic {
        FailureDiagnostic {
            provider: "codex".to_owned(),
            provider_auth_path: "provider-managed".to_owned(),
            stage: ProbeStage::Authenticate,
            failure: "ACP connection returned an error".to_owned(),
            shutdown: "sdk-bounded-shutdown-with-connection-error",
            acp_error: Some(AcpErrorDiagnostic {
                code: -32000,
                message: "authentication required".to_owned(),
                data: Some(json!({ "reason": "not signed in" })),
            }),
            child_stderr_tail: Some("provider stderr".to_owned()),
            mcp: McpObservation::default(),
        }
    }

    #[test]
    fn stderr_tail_keeps_only_the_newest_bounded_bytes() {
        let mut tail = BoundedTextTail::default();
        tail.push_line(&"x".repeat(MAX_STDERR_TAIL_BYTES + 32));

        let captured = tail.snapshot();
        assert_eq!(captured.len(), MAX_STDERR_TAIL_BYTES);
        assert!(captured.ends_with('\n'));
        assert!(
            captured[..captured.len() - 1]
                .bytes()
                .all(|byte| byte == b'x')
        );
    }

    #[test]
    fn diagnostics_default_to_stderr_and_file_saving_is_opt_in() -> io::Result<()> {
        let default_cli = parse_args(vec!["--".to_owned(), "fake-agent".to_owned()])
            .map_err(|()| io::Error::other("default diagnostic CLI args were rejected"))?;
        assert!(!default_cli.diagnostic_file);

        let file_cli = parse_args(vec![
            "--diagnostic-file".to_owned(),
            "--".to_owned(),
            "fake-agent".to_owned(),
        ])
        .map_err(|()| io::Error::other("diagnostic-file CLI args were rejected"))?;
        assert!(file_cli.diagnostic_file);

        let mut output = Vec::new();
        write_failure_diagnostic_to(&mut output, &sample_failure_diagnostic())?;
        let output = String::from_utf8(output).map_err(io::Error::other)?;
        assert!(output.starts_with("ACP failure diagnostics:\n"));
        assert!(output.contains("\"message\": \"authentication required\""));
        assert!(output.contains("\"child_stderr_tail\": \"provider stderr\""));
        assert!(!output.contains("saved to"));
        Ok(())
    }

    #[test]
    fn debug_capture_ignores_protocol_stdin_and_stdout() {
        let tail = Mutex::new(BoundedTextTail::default());
        capture_debug_line(&tail, "sensitive protocol line", LineDirection::Stdin);
        capture_debug_line(&tail, "sensitive protocol line", LineDirection::Stdout);
        assert!(tail.lock().expect("stderr tail lock").snapshot().is_empty());

        capture_debug_line(&tail, "diagnostic line", LineDirection::Stderr);
        assert_eq!(
            tail.lock().expect("stderr tail lock").snapshot(),
            "diagnostic line\n"
        );
    }

    #[test]
    fn large_error_data_is_marked_and_truncated() {
        let data = Some(json!({ "details": "x".repeat(MAX_ERROR_DATA_BYTES * 8) }));
        let bounded = bounded_error_data(data).expect("error data remains present");

        assert_eq!(bounded.get("truncated"), Some(&Value::Bool(true)));
        assert!(
            bounded["serialized_prefix"]
                .as_str()
                .is_some_and(|prefix| prefix.len() <= MAX_ERROR_DATA_PREVIEW_BYTES)
        );
    }

    #[test]
    fn error_json_writer_stops_at_the_serialized_data_limit() {
        let data = json!({ "details": "x".repeat(MAX_ERROR_DATA_BYTES * 8) });
        let mut writer = BoundedJsonWriter::new(MAX_ERROR_DATA_BYTES, MAX_ERROR_DATA_PREVIEW_BYTES);

        assert!(serde_json::to_writer(&mut writer, &data).is_err());
        assert_eq!(writer.written, MAX_ERROR_DATA_BYTES + 1);
        assert_eq!(writer.prefix.len(), MAX_ERROR_DATA_PREVIEW_BYTES);
    }

    #[test]
    fn unknown_option_usage_escapes_terminal_controls() {
        let output = usage_text("unknown option --bad\u{001b}[31m\nforged");

        assert!(output.chars().all(|character| !character.is_control()));
        assert!(output.contains("\\u{001b}"));
        assert!(output.contains("\\u{000a}"));
    }

    #[test]
    fn oversized_mcp_observation_is_rejected_before_json_parse() -> io::Result<()> {
        let workspace = DisposableWorkspace::create()?;
        fs::write(
            &workspace.report_path,
            format!(
                "{{\"padding\":\"{}\"",
                "x".repeat(MAX_MCP_OBSERVATION_BYTES)
            ),
        )?;

        let error = read_mcp_observation(&workspace.report_path)
            .expect_err("observation above limit must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "MCP observation exceeds probe limit");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn workspace_and_mcp_observation_are_created_private() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;

        let workspace = DisposableWorkspace::create()?;
        write_mcp_observation(&workspace.report_path, &McpObservation::default())?;

        assert_eq!(fs::metadata(&workspace.root)?.mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&workspace.path)?.mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&workspace.report_path)?.mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    fn failure_report_preserves_error_and_uses_private_files() -> io::Result<()> {
        let path = write_failure_diagnostic(&sample_failure_diagnostic())?;
        let bytes = fs::read(&path)?;
        let value: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        assert!(bytes.len() <= MAX_DIAGNOSTIC_BYTES);
        assert_eq!(value["stage"], "authenticate");
        assert_eq!(value["acp_error"]["code"], -32000);
        assert_eq!(value["acp_error"]["message"], "authentication required");
        assert_eq!(value["acp_error"]["data"]["reason"], "not signed in");
        assert_eq!(value["child_stderr_tail"], "provider stderr");

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let directory = path.parent().expect("diagnostic parent directory");
            assert_eq!(fs::metadata(directory)?.mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
        }

        let directory = path
            .parent()
            .ok_or_else(|| io::Error::other("diagnostic has no parent directory"))?;
        fs::remove_dir_all(directory)
    }
}
