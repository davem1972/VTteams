//! Typed, protocol-independent messages between the UI and a long-lived agent.

use chrono::{DateTime, Utc};
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

/// A local session identifier minted by vtteams. It is not the ACP session id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionId(u64);

impl SessionId {
    /// Make a local session identifier.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

/// An opaque handle for a reverse request that needs a reply.
///
/// The ACP request id and process generation remain private to the adapter. The UI can retain and return this handle,
/// but cannot inspect or construct one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RequestHandle {
    generation: u64,
    id: u64,
}

impl RequestHandle {
    pub(crate) const fn new(generation: u64, id: u64) -> Self {
        Self { generation, id }
    }

    pub(crate) const fn generation(self) -> u64 {
        self.generation
    }

    pub(crate) const fn id(self) -> u64 {
        self.id
    }
}

/// Process configuration. The child inherits the parent environment; no credential allowlist is installed here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    /// Executable path, resolved before the link is started.
    pub program: PathBuf,
    /// Explicit arguments, without shell parsing.
    pub args: Vec<OsString>,
    /// Absolute working directory.
    pub cwd: PathBuf,
}

/// Open a new ACP session under a local identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSession {
    /// Host-minted identifier used by subsequent requests and events.
    pub local_id: SessionId,
    /// Absolute working directory to send to the agent.
    pub cwd: PathBuf,
    /// Per-session MCP servers attached to the ACP session.
    pub mcp_servers: Vec<McpServer>,
    /// A model to ask the agent for once the session exists; `None` keeps the agent's default.
    pub model: Option<String>,
    /// A reasoning effort to ask the agent for, after the model; `None` keeps the agent's default.
    pub effort: Option<String>,
    /// A permission mode to ask the agent for, after the model and effort; `None` keeps the agent's default.
    pub mode: Option<String>,
    /// More folders the agent may work in besides `cwd` (`additionalDirectories`), all absolute.
    pub directories: Vec<PathBuf>,
    /// The agent's own id of an earlier session to load instead of creating one: the agent replays its history as
    /// updates, then answers. `None` opens a fresh session.
    pub restore: Option<String>,
}

/// A client-supplied stdio MCP server declaration for one ACP session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServer {
    /// Stable server name.
    pub name: String,
    /// Absolute executable path.
    pub command: PathBuf,
    /// Separate process arguments, without shell parsing.
    pub args: Vec<OsString>,
    /// Environment pairs passed only to this server process.
    pub env: Vec<(OsString, OsString)>,
}

/// How the agent says a prompt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptStop {
    /// The agent completed its turn.
    EndTurn,
    /// The agent reached its token limit.
    MaxTokens,
    /// The agent reached its turn-request limit.
    MaxTurnRequests,
    /// The agent refused the prompt.
    Refusal,
    /// The turn was cancelled.
    Cancelled,
    /// The peer returned a stop reason this client does not recognize.
    Unknown,
}

/// The kind of choice offered for an ACP permission request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionOptionKind {
    /// Allow this operation once.
    AllowOnce,
    /// Allow this operation and let the agent remember the decision.
    AllowAlways,
    /// Reject this operation once.
    RejectOnce,
    /// Reject this operation and let the agent remember the decision.
    RejectAlways,
    /// An option kind not recognized by this client.
    Unknown,
}

/// One advertised ACP permission option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionOption {
    /// Opaque id returned to the ACP peer.
    pub id: String,
    /// Cleanable label for the permission dialog.
    pub name: String,
    /// The protocol's decision category.
    pub kind: PermissionOptionKind,
}

/// A permission question from the agent. The UI must return one advertised option id or cancel it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionRequest {
    /// Agent-provided title for the operation.
    pub title: String,
    /// Other bounded operation fields the agent supplied, formatted for the permission dialog.
    pub details: Vec<String>,
    /// Whether all available operation and choice labels survived parsing and sanitization.
    ///
    /// An incomplete request may be rejected or cancelled, but must not be approved.
    pub reviewable: bool,
    /// Bounded choice labels and the exact opaque ids advertised by the agent.
    pub options: Vec<PermissionOption>,
}

/// The host's answer to an ACP permission request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionResult {
    /// Return this advertised option to the agent.
    Selected { option_id: String },
    /// Cancel the permission request without selecting an option.
    Cancelled,
}

/// A typed update used by the single-session transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionUpdate {
    /// A streamed assistant response chunk.
    AgentMessageChunk {
        /// Optional opaque ACP message id.
        message_id: Option<String>,
        /// Text chunk; the host cleans it before storage or drawing.
        text: String,
    },
    /// A streamed assistant thought chunk.
    AgentThoughtChunk {
        /// Optional opaque ACP message id.
        message_id: Option<String>,
        /// Text chunk; the host cleans it before storage or drawing.
        text: String,
    },
    /// A chunk of a user message. Only a session being loaded sends these: it is the agent replaying what was said.
    UserMessageChunk {
        /// Optional opaque ACP message id.
        message_id: Option<String>,
        /// Text chunk; the host cleans it before storage or drawing.
        text: String,
    },
    /// When the agent last touched the session (`session_info_update`'s `updatedAt`). It says when a conversation
    /// that was replayed without times was last had.
    SessionUpdated {
        /// The time the agent gave.
        at: DateTime<Utc>,
    },
    /// The agent started, or changed the state of, a tool call. Shown so a long turn is not silent.
    ToolCall {
        /// The agent's id for the call; later updates name the same one.
        id: String,
        /// What the agent calls it, when it says; the host cleans it before storage or drawing.
        title: Option<String>,
        /// Where the call has got to, when the agent says.
        status: Option<ToolStatus>,
        /// What sort of call it is, as the agent says (ACP's `kind`); only the announcement carries it reliably.
        kind: Option<ToolKind>,
        /// This is the announcement of the call (`tool_call`), not a later update of it (`tool_call_update`).
        announced: bool,
    },
}

/// What sort of thing an agent's tool call does, as ACP names it. The agent chooses it, and an unknown name is `Other`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    /// Reading files or data.
    Read,
    /// Changing files or content.
    Edit,
    /// Removing files or data.
    Delete,
    /// Moving or renaming files.
    Move,
    /// Searching for information.
    Search,
    /// Running commands or code.
    Execute,
    /// Internal reasoning or planning.
    Think,
    /// Retrieving external data.
    Fetch,
    /// Switching the session's mode.
    SwitchMode,
    /// Anything else, including a name this program does not know.
    Other,
}

impl ToolKind {
    /// The kind a protocol name stands for.
    pub fn parse(name: &str) -> Self {
        match name {
            "read" => Self::Read,
            "edit" => Self::Edit,
            "delete" => Self::Delete,
            "move" => Self::Move,
            "search" => Self::Search,
            "execute" => Self::Execute,
            "think" => Self::Think,
            "fetch" => Self::Fetch,
            "switch_mode" => Self::SwitchMode,
            _ => Self::Other,
        }
    }
}

/// How far an agent's tool call has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    /// Announced, not started.
    Pending,
    /// Running.
    InProgress,
    /// Finished successfully.
    Completed,
    /// Finished with an error.
    Failed,
}

/// ACP initialization metadata needed by the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentInfo {
    /// Negotiated stable ACP protocol version.
    pub protocol_version: u32,
    /// Agent name when supplied.
    pub name: Option<String>,
    /// Agent version when supplied.
    pub version: Option<String>,
    /// The agent takes pictures in a prompt (`agentCapabilities.promptCapabilities.image`). Every agent takes links to
    /// files.
    pub images: bool,
    /// The agent closes a session on request (`agentCapabilities.sessionCapabilities.close`), freeing what it holds
    /// while keeping the conversation to load again. Without it a session stays open until the agent ends.
    pub closes_sessions: bool,
}

/// Something sent with a prompt besides its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptAttachment {
    /// A picture, sent in the prompt itself (an ACP `image` block); only for an agent that takes them.
    Image {
        /// Its media type (`image/png`).
        mime: &'static str,
        /// The picture's bytes.
        data: std::sync::Arc<Vec<u8>>,
    },
    /// A file the agent may open itself, by its address (an ACP `resource_link` block).
    Link {
        /// A `file://` address.
        uri: String,
        /// The file's name.
        name: String,
        /// Its size in bytes, when known.
        size: Option<u64>,
    },
}

/// An error from the agent side, not a Teams backend error.
#[derive(Debug)]
#[non_exhaustive]
pub enum AgentError {
    /// The normal outbound queue is full.
    Busy,
    /// A request was made at an invalid point in the link lifecycle.
    InvalidState(&'static str),
    /// A process or pipe operation failed.
    Io {
        /// The operation, without a path or user-supplied text.
        operation: IoOperation,
        /// The operating-system error category.
        kind: std::io::ErrorKind,
        /// The original I/O error; do not log its display text.
        source: std::io::Error,
    },
    /// The peer returned an ACP/JSON-RPC protocol error.
    Protocol {
        /// JSON-RPC error code, if one was returned.
        code: Option<i64>,
    },
    /// The child exited before the request could be completed.
    Exited,
    /// The link is shutting down or has already stopped.
    Stopped,
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("agent request queue is full"),
            Self::InvalidState(reason) => write!(f, "agent link is in an invalid state: {reason}"),
            Self::Io {
                operation, kind, ..
            } => write!(f, "agent {operation:?} failed ({kind:?})"),
            Self::Protocol { code } => write!(f, "agent protocol error (code {code:?})"),
            Self::Exited => f.write_str("agent exited before completing the request"),
            Self::Stopped => f.write_str("agent link is stopped"),
        }
    }
}

impl std::error::Error for AgentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl AgentError {
    /// A log-safe description that contains no path, peer text, or I/O error message.
    pub fn for_log(&self) -> String {
        match self {
            Self::Busy => "agent request queue is full".into(),
            Self::InvalidState(_) => "agent link lifecycle error".into(),
            Self::Io {
                operation, kind, ..
            } => format!("agent {operation:?} failed ({kind:?})"),
            Self::Protocol { code } => format!("agent protocol error ({code:?})"),
            Self::Exited => "agent exited before completing the request".into(),
            Self::Stopped => "agent link is stopped".into(),
        }
    }
}

/// A process/pipe operation name safe to display and log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoOperation {
    Spawn,
    ReadStdout,
    WriteStdin,
    ReadStderr,
    Wait,
}

/// Work sent from vtteams to the agent transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outbound {
    /// Start one managed child process.
    Start(Launch),
    /// Open a fresh ACP session.
    NewSession(NewSession),
    /// Submit one prompt: its text, then what is attached to it.
    Prompt {
        session: SessionId,
        text: String,
        attachments: Vec<PromptAttachment>,
    },
    /// Change settings of a session that is open: the model, the reasoning effort and the permission mode, each only
    /// when `Some`. What the agent cannot take is told as a notice and skipped, as when a session is set up.
    Configure {
        session: SessionId,
        model: Option<String>,
        effort: Option<String>,
        mode: Option<String>,
    },
    /// Cancel the active prompt for a session.
    Cancel { session: SessionId },
    /// Close an open session that has no prompt running, so the agent frees what it holds for it. The conversation
    /// stays the agent's to load again. Refused when the agent cannot close sessions (`AgentInfo::closes_sessions`).
    CloseSession { session: SessionId },
    /// Answer an ACP reverse request.
    Reply {
        request: RequestHandle,
        result: PermissionResult,
    },
    /// Stop the managed process and the link.
    Stop,
}

/// One setting an agent offers (its model, reasoning effort or permission mode), as the agent describes it. The strings
/// are the agent's, cleaned and bounded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigChoice {
    /// The value the setting has now, with the agent's name for it when that differs ("default · Default").
    pub current: Option<String>,
    /// The values the setting accepts, as they are typed.
    pub values: Vec<String>,
}

/// Events delivered from the agent transport to the host.
#[derive(Debug)]
pub enum Inbound {
    /// ACP initialization completed.
    Initialized(AgentInfo),
    /// A local session was opened successfully (for a restored one, after its history was replayed). `remote_id` is the
    /// agent's own id for it, which a later run can ask to load.
    SessionOpened {
        local_id: SessionId,
        remote_id: String,
    },
    /// What the agent lists for a session's model, effort and mode once the session is set up, sent just before
    /// `SessionOpened`. For a session opened without a request this is the agent's own default.
    SessionConfig {
        session: SessionId,
        model: ConfigChoice,
        effort: ConfigChoice,
        mode: ConfigChoice,
    },
    /// The permission mode of a session changed, as the agent says (`current_mode_update`, or a changed mode option):
    /// the mode's id, cleaned and bounded.
    SessionMode { session: SessionId, mode: String },
    /// An earlier session could not be loaded (the agent no longer has it, or refused). The host decides what to do;
    /// nothing was opened.
    LoadFailed { local_id: SessionId },
    /// A typed transcript update arrived.
    Update {
        session: SessionId,
        update: SessionUpdate,
    },
    /// The agent is waiting for a user permission decision.
    NeedsReply {
        session: SessionId,
        request: RequestHandle,
        permission: PermissionRequest,
    },
    /// The prompt reached its terminal result.
    PromptFinished {
        session: SessionId,
        stop: PromptStop,
    },
    /// The agent produced a user-visible notice.
    Notice {
        session: Option<SessionId>,
        title: String,
    },
    /// A request or the link failed.
    Failed(AgentError),
    /// The child exited and was reaped.
    Exited { code: Option<i32> },
}

/// The small boundary implemented by ACP and deterministic test peers.
///
/// `request` must enqueue without waiting on process I/O. A normal request may return [`AgentError::Busy`] when its
/// bounded queue is full; reply, cancel, and stop traffic use reserved capacity. `poll` is non-blocking and returns no
/// more than `max` already-parsed events. `shutdown` is idempotent and bounded by the supplied budget.
pub trait AgentLink: Send {
    /// Enqueue one typed operation.
    fn request(&mut self, request: Outbound) -> Result<(), AgentError>;

    /// Drain up to `max` already-parsed events without blocking.
    fn poll(&mut self, max: usize) -> Vec<Inbound>;

    /// Stop the process and transport within `budget`; safe to call more than once.
    fn shutdown(&mut self, budget: Duration);
}
