//! Application coordination, background work and event routing.

mod agent_settings;
mod agent_write;
mod agent_write_edit;
pub(crate) mod attachments;
mod cache;
mod chat;
mod chats;
mod edit;
mod favorites;
mod gfx;
mod images;
mod input;
mod mention;
mod notify;
mod post;
mod presence;
mod reactions;
mod read;
mod reply;
mod roster;
pub(crate) mod saving;
mod search;
mod sign_in;
mod status;
mod teams;

use crate::agent::{
    AgentError, AgentGuardSignal, AgentLink, FocusTab, Inbound as AgentInbound, Launch, McpServer,
    NewSession, Outbound, PermissionRequest, PermissionResult, PromptStop, RequestHandle,
    SessionId, SessionKind, SessionUpdate,
    confirm::WriteGate,
    mcp::{McpEndpoint, McpMethod, McpRequest, McpResponse},
    permit::{PendingPermission, WritePermit},
    reads::SessionReads,
    tools::{self, LoadedData, Scope, ToolData, ToolJob, ToolRegistry, ToolResult},
    transcript::Transcript,
};
use crate::assistant_state::{Saved, SavedSession};
use crate::bell::Bell;
use crate::chat_settings::ChatSettings;
pub use chat::ChatState;
use chat::Fetch;
use chats::ChatList;
use edit::Editing;
use gfx::Gfx;
use images::Images;
use presence::Presences;
use reactions::Reactions;
use read::ReadState;
use reply::Replying;
pub use search::{SearchRow, SearchScope, find_matches, search_list_rows, search_time};
pub use sign_in::SignIn;
use status::Own;
pub use teams::{Opened, RowKey, TeamRow, Teams, favorite_count, favorite_label};

use crate::cadence;
use crate::clipboard::{self, Clipboard};
use crate::config;
use crate::convert;
use crate::editor::{Editor, Keymap};
use crate::imgart::ImgMode;
use crate::opener::{self, Opener};
use crate::render::{Ctx, ImgState};
use crate::view::{Tab, View};
use crate::workers::{Job, Lane, Workers};
use chrono::Utc;
use image::RgbImage;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use teams_client::{
    Backend, ChannelPost, Chat, Contact, Delivery, EmojiInfo, Error, Me, Msg, Page, PushHint,
};

/// Emoji per row in the emoji selector.
pub const EMOJI_COLUMNS: usize = 10;
/// The most rows of the emoji grid shown at once, and so how far PgUp/PgDn move.
pub const EMOJI_ROWS: usize = 8;
/// Longest search typed into the emoji selector.
const MAX_EMOJI_QUERY: usize = 32;
const OPEN_DWELL: Duration = Duration::from_millis(150);
/// The least time between two steps of the animation clock (`App::tick`). The loop wakes every 60 ms when idle, and sooner
/// when a key arrives or a picture is being encoded; the clock does not run faster for that.
const TICK_EVERY: Duration = Duration::from_millis(50);
/// How long a chat with a sleeping assistant must stay open before it is woken at the cost of another's sleep, so that
/// moving down the list does not start and stop an agent session for each chat passed.
const AGENT_WAKE_DWELL: Duration = Duration::from_millis(1000);
/// How many `teams_wait_for_messages` calls may be waiting at once.
const MAX_WATCHES: usize = 8;
/// How often a conversation an agent is watching is read, whoever is looking at it and however idle the person is. A
/// push hint from the service brings the read forward.
const WATCH_POLL: Duration = Duration::from_secs(15);
/// How often the log says a watch is still waiting.
const WATCH_HEARTBEAT: Duration = Duration::from_secs(30);

/// A `teams_wait_for_messages` call that is waiting for something to arrive. The agent's MCP request stays open, and
/// the app answers it from the polling it does anyway.
struct Watch {
    /// Numbers a watch in the log, so its lines can be followed from start to end.
    id: u64,
    session: SessionId,
    request: tools::WatchRequest,
    /// When the log last said this watch was still waiting.
    last_beat: Instant,
    /// The cursor: messages created after this are new. Set from the newest loaded message when the call gave none.
    since_ms: Option<i64>,
    started: Instant,
    response: SyncSender<McpResponse>,
}
/// The header's gradient moves once for this many ticks (240 ms: about four times a second at most).
const HEADER_EVERY: usize = 4;
/// How often to retry [`App::fetch_me`] while it has not yet succeeded; `Schedule::due` backs this off on repeated
/// failures the same way the chat list and message polls do.
const ME_RETRY: Duration = Duration::from_secs(20);
static NEXT_BACKEND_INSTANCE: AtomicU64 = AtomicU64::new(1);
static NEXT_AGENT_SESSION: AtomicU64 = AtomicU64::new(1);
/// How long the service asked us to wait, when `e` is a throttled answer (a missing hint counts as a default wait).
fn throttle_hold(e: &Error) -> Option<Duration> {
    match e {
        Error::Throttled { retry_after, .. } => {
            Some(retry_after.unwrap_or(cadence::THROTTLED_WAIT))
        }
        _ => None,
    }
}

fn throttle_hold_for_tool(job: &ToolJob, data: &ToolData) -> Option<Duration> {
    match data {
        ToolData::Messages(Err(error)) | ToolData::Search(Err(error))
            if job.conversation_id().is_some() =>
        {
            throttle_hold(error)
        }
        ToolData::Chats(Err(error)) | ToolData::Me(Err(error)) => throttle_hold(error),
        ToolData::Teams(Err(error)) => throttle_hold(error),
        _ => None,
    }
}

fn send_tool_response(response: SyncSender<McpResponse>, result: ToolResult) {
    deliver_tool_response(response, result);
}

/// Answer a tool call, and say whether the agent was still there to take the answer: it is not when its call was
/// abandoned, and nothing else says so.
fn deliver_tool_response(response: SyncSender<McpResponse>, result: ToolResult) -> bool {
    log::debug!(
        "assistant: tool answered {}",
        if result.is_error {
            "with an error"
        } else {
            "ok"
        }
    );
    response
        .send(McpResponse::Result(json!({
            "content": [{ "type": "text", "text": result.text }],
            "structuredContent": result.structured,
            "isError": result.is_error
        })))
        .is_ok()
}

/// End a watch with `result` and log how it went: how long it waited, why it ended, and whether the agent took the
/// answer. Counts, durations and a tagged id only; never a message, a name or a title.
fn finish_watch(watch: Watch, result: ToolResult, outcome: &str) {
    let tag = teams_client::id_tag(&watch.request.conversation);
    let waited = watch.started.elapsed().as_millis();
    let errored = result.is_error;
    let delivered = deliver_tool_response(watch.response, result);
    log::info!(
        "assistant: session {:?} watch #{} on {tag} ended after {waited} ms: {outcome}{}{}",
        watch.session,
        watch.id,
        if errored {
            " (answered with an error)"
        } else {
            ""
        },
        if delivered {
            ""
        } else {
            "; the agent had stopped listening, so nothing was delivered"
        }
    );
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Chats,
    Messages,
    Editor,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Overlay {
    None,
    /// The key reference, scrolled down by this many lines.
    Help(usize),
    Links(Vec<String>),
    /// Directory search results to choose from (`:new`).
    People {
        people: Vec<Contact>,
        sel: usize,
    },
    /// The emoji selector: type to search, arrows to move, Enter to choose.
    Emoji {
        target: EmojiTarget,
        query: String,
        sel: usize,
    },
    /// Choose your own status: the entries of `status::CHOICES`, `sel` the one under the cursor.
    Status {
        sel: usize,
    },
    /// Search the messages of the open chat; what is typed, found and selected is `App::search` (`app/search.rs`).
    Search,
    /// The sign-in has expired (or is being renewed): what happened, and buttons to sign in again, copy the details
    /// or close. It opens by itself, so keys are ignored for a moment after `since`; someone typing a message must not
    /// have the next letters taken as answers.
    SignIn {
        since: Instant,
    },
    /// A reverse ACP request that must be answered with an advertised option or cancelled.
    AgentPermission(PendingPermission),
    /// A prepared Teams write; distinct from an ACP permission request.
    AgentWrite(WritePermit),
    /// The settings of the open chat's assistant (`App::agent_settings`, `app/agent_settings.rs`).
    AgentSettings,
    /// The text of the assistant's draft being edited (`App::write_edit`, `app/agent_write_edit.rs`).
    AgentWriteEdit,
    /// The pictures and files of the selected message, to save, copy or open (`app/saving.rs`).
    Files(saving::FilesView),
}

/// What choosing an emoji in the selector does.
#[derive(Clone, PartialEq, Debug)]
pub enum EmojiTarget {
    /// Put it in the message box, at the cursor.
    Insert,
    /// React to a message with it; choosing one the user already reacted with takes the reaction back.
    React {
        chat_id: String,
        message_id: String,
        /// The emoji the user has already reacted with on that message.
        mine: Vec<String>,
    },
}

/// What a background job reports back. Errors stay typed here; they become text only when shown (see [`describe`]).
pub enum Ev {
    Me(Result<Me, Error>),
    Chats(Result<Vec<Chat>, Error>),
    People {
        query: String,
        result: Result<Vec<Contact>, Error>,
    },
    Opened(Result<Chat, Error>),
    /// The emoji the service accepts as reactions.
    ReactionEmoji(Result<Vec<EmojiInfo>, Error>),
    /// The teams the person is in, with their channels. A side call: never read as a lost sign-in.
    Teams(Result<Vec<teams_client::Team>, Error>),
    Messages {
        chat_id: String,
        fetch: Fetch,
        result: Result<Page, Error>,
    },
    Sent {
        chat_id: String,
        local_id: String,
        result: Result<Msg, Error>,
    },
    Image {
        url: String,
        result: Result<RgbImage, Error>,
    },
    /// A picture was encoded for the terminal's graphics protocol, or could not be (as text for the log).
    Encoded {
        key: gfx::EncodeKey,
        /// The request that was started. A newer encoding of the same picture keeps its own.
        generation: u64,
        result: Result<Arc<crate::gfx::encode::Encoded>, String>,
    },
    /// The service was told a chat is read up to a message.
    MarkedRead {
        chat_id: String,
        result: Result<(), Error>,
    },
    /// A chat was added to the favourites or taken out (`on`); `previous` is the place it had before, to put back if
    /// the service refuses.
    Favorited {
        chat_id: String,
        on: bool,
        previous: Option<u32>,
        result: Result<(), Error>,
    },
    /// Your edit of a message was saved, or refused.
    Edited {
        chat_id: String,
        message_id: String,
        /// The HTML that was sent, shown at once.
        html: String,
        /// Which attempt this is, so a confirmation for one cancelled locally and then redone is known to be stale.
        token: u64,
        result: Result<(), Error>,
    },
    /// How available the people asked about are (a person the service says nothing about is left out).
    Presence {
        asked: Vec<String>,
        result: Result<std::collections::HashMap<String, teams_client::Presence>, Error>,
    },
    /// Who is in a group or meeting chat whose list entry did not say.
    Roster {
        chat_id: String,
        result: Result<Vec<teams_client::Member>, Error>,
    },
    /// The service was told whether you are at the keyboard.
    Reported {
        active: bool,
        result: Result<(), Error>,
    },
    /// Your own status was set (`Some`) or given up (`None`).
    StatusSet {
        choice: Option<teams_client::Availability>,
        result: Result<(), Error>,
    },
    /// A page of the service's search results for `query` in `chat` (or, in the team scope, in the channels of its
    /// team), starting at `from`. `seq` says which search of the popup it answers: one that was typed over, closed,
    /// switched to the other scope or left behind by switching chats is not wanted any more.
    Searched {
        chat: String,
        scope: SearchScope,
        query: String,
        from: usize,
        seq: u64,
        result: Result<teams_client::SearchPage, Error>,
    },
    /// A reaction was added (`on`) or taken back.
    Reacted {
        chat_id: String,
        message_id: String,
        emoji: String,
        on: bool,
        result: Result<(), Error>,
    },
    /// A problem the backend wants the user to hear about that did not fail an operation.
    Warning(Error),
    /// The outcome of something done off the UI thread that is not a backend call (opening a browser).
    Notice {
        text: String,
        error: bool,
    },
    /// A file the person chose to save or copy could not be verified as from their organisation (`app/saving.rs`).
    DownloadOutside {
        row: saving::FileRow,
        intent: saving::Intent,
    },
    /// The browser sign-in that was started to replace an expired one ended.
    SignedIn(Result<(), Error>),
    /// The start-up cache was written (its size), or could not be. Only logged: nobody asked for it.
    CacheWritten(Result<usize, String>),
    /// A typed ACP event. This is intentionally not a Teams sign-in failure.
    Agent(AgentInbound),
    /// A read-only MCP job completed on a backend worker; this is never a sign-in-loss event.
    AgentTool {
        session: SessionId,
        result: Result<(ToolJob, ToolData), Error>,
        response: SyncSender<McpResponse>,
    },
    /// A confirmed assistant write finished on the interactive backend lane.
    AgentWriteFinished {
        session: SessionId,
        id: u64,
        action: String,
        conversation: String,
        fingerprints: Vec<String>,
        result: Result<Option<String>, Error>,
        response: SyncSender<McpResponse>,
        edited: Option<String>,
    },
    /// Reaction catalogue fetched before a reaction is shown for approval.
    AgentReactionCatalog {
        session: SessionId,
        name: String,
        arguments: Value,
        response: SyncSender<McpResponse>,
        result: Result<Vec<EmojiInfo>, Error>,
    },
}

impl Ev {
    /// The error of a call that can say the whole sign-in is gone: the ones that use the main chat credentials.
    /// A call that needs its own, separately granted permission (a picture from a shared drive, the people search, the
    /// favourites folder, the reaction list) can be refused on its own while ordinary chat reading still works, and
    /// must not be read as the session ending; the library says the same for its token requests.
    fn sign_in_error(&self) -> Option<&Error> {
        match self {
            Ev::Me(Err(e))
            | Ev::Chats(Err(e))
            | Ev::Opened(Err(e))
            | Ev::Messages { result: Err(e), .. }
            | Ev::Sent { result: Err(e), .. }
            | Ev::Edited { result: Err(e), .. } => Some(e),
            _ => None,
        }
    }
}

/// How a backend error reads when starting up or signing in: the library's message, plus what to do when the cure is
/// to sign in again.
pub fn describe(e: &Error) -> String {
    if e.needs_sign_in() {
        format!("{e}; run `vtteams logout`, then start vtteams to sign in again")
    } else {
        e.to_string()
    }
}

/// How a backend error reads once the program is running. A lost sign-in is short here, because the popup has the
/// whole story and F6 the cure (for a service that cannot sign in again from inside, F6 says what to do).
pub fn describe_running(e: &Error) -> String {
    if e.needs_sign_in() {
        "signed out: press F6 to sign in again".to_string()
    } else {
        e.to_string()
    }
}

/// How the failure of a call that does not decide whether the sign-in is intact reads (see [`Ev::sign_in_error`]): the
/// library's message as it is, never "signed out".
pub fn describe_side(e: &Error) -> String {
    e.to_string()
}

/// What the app uses of the machine around it, so tests can substitute all of it.
struct Desktop {
    clipboard: Arc<dyn Clipboard>,
    opener: Arc<dyn Opener>,
    image_dir: Result<PathBuf, String>,
    /// Where a file saved from a message goes (the person's Downloads folder; a scratch folder in tests).
    downloads_dir: Result<PathBuf, String>,
    /// What a file name typed or pasted is relative to (the person's home folder; a scratch folder in tests).
    home_dir: Option<PathBuf>,
    open_dwell: Duration,
}

struct AgentHost {
    /// Asked of the agent for every session (`assistant_profiles.NAME.model` and `.effort`).
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    /// What the main session reports for them (its own defaults where the profile asks for nothing), once it is set up.
    reported: agent_settings::Reported,
    /// The agent takes pictures in a prompt (said when it starts).
    takes_pictures: bool,
    /// The agent closes a session on request (said when it starts), which is what lets one go to sleep.
    closes_sessions: bool,
    /// What is attached to each session's prompt, not yet sent (`app/attachments.rs`).
    attachments: HashMap<SessionId, Vec<attachments::Attached>>,
    link: Box<dyn AgentLink>,
    launch: Launch,
    session_cwd: PathBuf,
    extra_mcp_servers: Vec<McpServer>,
    session: SessionId,
    mcp_requests_tx: Sender<McpRequest>,
    additional_mcp_endpoints: HashMap<SessionId, McpEndpoint>,
    additional_sessions: HashMap<SessionId, AgentSession>,
    session_order: Vec<SessionId>,
    bridge_executable: Option<PathBuf>,
    mcp_setup_error: Option<String>,
    mcp_endpoint: Option<McpEndpoint>,
    mcp_requests: Receiver<McpRequest>,
    tools: ToolRegistry,
    confirm: WriteGate,
    pending_writes: HashMap<u64, PendingAgentWrite>,
    signal: Option<AgentGuardSignal>,
    started: bool,
    ready: bool,
    dead: bool,
    /// The main session has had its briefing (`agent::briefing`) with a prompt.
    briefed: bool,
    /// Something was said in the main session. The agent keeps a session only once it is used, so an unused one is not
    /// asked for by a later run.
    used: bool,
    /// The agent's own id for the main session, which a later run can ask it to load.
    remote_id: Option<String>,
    /// The agent is replaying the main session's history into the transcript.
    restoring: bool,
    prompt_open: bool,
    cancel_requested: bool,
    composer: String,
    transcript: Transcript,
    permissions: VecDeque<PendingPermission>,
    /// Sessions whose current turn has called `teams_wait_for_messages`. The person asked for the watching, but what
    /// it brings in is written by others, and nobody is reading when the agent answers it, so an approval given
    /// earlier does not cover what the agent writes meanwhile. Cleared when the turn ends.
    watching_turns: HashSet<SessionId>,
    /// Sessions that came back from the agent's saved history. What that history holds, and which chats it read, is
    /// not known here, so an approval given in them covers one write only.
    restored_sessions: HashSet<SessionId>,
    /// What each session has read through vtteams's tools, and which calls of its own tools the agent reported
    /// (`agent::reads`). A write's dialog shows it, so the person sees what the draft may be built on.
    reads: HashMap<SessionId, SessionReads>,
    /// The permission mode each session is in, as the agent last said (an id; `agent::mode` says what it leaves unasked).
    modes: HashMap<SessionId, String>,
}

/// The fields of one assistant session that loading an earlier session changes, main or not.
struct SessionSlots<'a> {
    transcript: &'a mut Transcript,
    remote_id: &'a mut Option<String>,
    restoring: &'a mut bool,
    briefed: &'a mut bool,
    used: &'a mut bool,
    ready: &'a mut bool,
}

struct AgentSession {
    kind: SessionKind,
    ready: bool,
    dead: bool,
    briefed: bool,
    /// Something was said in this session (see `AgentHost::used`).
    used: bool,
    /// The agent's own id for this session, which a later run can ask it to load.
    remote_id: Option<String>,
    /// Not running in the agent: brought back from the last run and not asked for yet, or put to sleep to make room.
    /// It loads when it is next needed.
    unloaded: bool,
    /// Put to sleep in this run (`unloaded` too): its transcript is kept and shown greyed, and `shadow` holds it while
    /// the session loads again.
    asleep: bool,
    /// What a woken session showed when it went to sleep, kept on screen until the agent has replayed the history.
    shadow: Option<Transcript>,
    /// Which use of an assistant session this was (`App::agent_use_clock`), to find the one used longest ago.
    last_used: u64,
    /// The agent is replaying this session's history into the transcript.
    restoring: bool,
    prompt_open: bool,
    cancel_requested: bool,
    composer: String,
    transcript: Transcript,
    tools: ToolRegistry,
    /// What the person set for this chat's assistant: folders, instructions and its own model, effort and mode.
    settings: ChatSettings,
}

impl AgentSession {
    fn new(kind: SessionKind) -> Self {
        Self {
            kind,
            ready: false,
            dead: false,
            briefed: false,
            used: false,
            remote_id: None,
            unloaded: false,
            asleep: false,
            shadow: None,
            last_used: 0,
            restoring: false,
            prompt_open: false,
            cancel_requested: false,
            composer: String::new(),
            transcript: Transcript::default(),
            tools: ToolRegistry::new(),
            settings: ChatSettings::default(),
        }
    }
}

#[derive(Default)]
struct TeamsBox {
    text: String,
    editing: Option<Editing>,
    replying: Option<Replying>,
    subject: Option<String>,
}

impl TeamsBox {
    fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.editing.is_none()
            && self.replying.is_none()
            && self.subject.is_none()
    }
}

/// The stand-ins an app built by [`App::for_test`] uses, for a test to read and fill.
#[cfg(test)]
pub struct Fakes {
    pub clipboard: Arc<clipboard::Memory>,
    pub opener: Arc<opener::Recorder>,
}

struct PendingAgentWrite {
    session: SessionId,
    prepared: tools::PreparedWrite,
    response: SyncSender<McpResponse>,
    /// The Markdown the person changed the agent's draft to, when they did: the agent is told what was really sent.
    edited: Option<String>,
    /// What the person must be shown beside the write, from what the session has read. Worked out again when they
    /// press Allow, and the write goes only if it is unchanged.
    rows: Vec<String>,
    /// Made while the assistant was watching: it waits for `:agent drafts` instead of opening a dialog.
    parked: bool,
}
pub struct App {
    pub backend: Arc<dyn Backend>,
    pub me: Option<Me>,
    /// Timing for retrying [`App::fetch_me`] while [`App::me`] is still `None`: a flaky start, or a sign-in that was
    /// lost before the first answer arrived, must not leave `me_id()` empty (and reactions, edits and mention/self
    /// checks with it) for the rest of the session.
    me_sched: cadence::Schedule,
    me_fetching: bool,
    pub chats: ChatList,
    /// When a key, mouse or paste event last arrived; with `focused` and the open chat's recent traffic it sets how
    /// often to poll (see `cadence`).
    last_input: Instant,
    /// Whether the terminal is in front. Terminals that do not report focus are always treated as focused.
    focused: bool,
    workers: Workers,
    agent: Option<AgentHost>,
    /// The active assistant tab's lines, laid out by `ui::prepare`.
    /// Chats whose assistant is switched off: its turns are not shown, but it is still bound and its conversation kept.
    agent_hidden: HashSet<String>,
    /// Settings chosen in the dialog for a chat that has no assistant yet, given to it when it is made.
    pending_agent_settings: HashMap<String, ChatSettings>,
    /// The assistant's draft being edited in the message box (`app/agent_write_edit.rs`).
    write_edit: Option<agent_write_edit::WriteEdit>,
    /// The open assistant-settings dialog, while `overlay` is `Overlay::AgentSettings`.
    agent_settings: Option<Box<agent_settings::AgentSettingsDialog>>,
    assistant_mcp_servers: Vec<McpServer>,
    /// Model, effort and mode from the profile, held until the agent link is installed.
    assistant_session_options: (Option<String>, Option<String>, Option<String>),
    /// How many chat assistants may run at once (`assistant_profiles.NAME.live_sessions`); one more puts the one used
    /// longest ago to sleep.
    assistant_live_sessions: usize,
    /// How long a chat stays open before its sleeping assistant is woken at another's expense.
    agent_wake_dwell: Duration,
    /// The open chat's sleeping assistant, to be woken once the chat has stayed open for `agent_wake_dwell` (set only
    /// when waking it means putting another to sleep).
    agent_wake: Option<String>,
    /// Counts uses of assistant sessions, so the one used longest ago is the one with the lowest number.
    agent_use_clock: u64,
    /// Where the sessions of this run are remembered, and the agent profile they belong to.
    assistant_state: Option<(Arc<dyn teams_client::CredentialStore>, String)>,
    /// Sessions whose earlier history could not be loaded and which are being opened anew; told when they open.
    replaced_sessions: HashSet<SessionId>,
    /// Agent calls waiting for a conversation to say something (`teams_wait_for_messages`).
    watches: Vec<Watch>,
    /// Chat states created only to service agent watches, removed when no longer watched or adopted by the app.
    watch_states: HashSet<String>,
    next_watch_id: u64,
    /// Dispatched operations remain protected even if their originating ACP session is replaced.
    active_agent_writes: HashMap<(SessionId, u64), (String, Vec<String>)>,
    /// Exact writes whose delivery was ambiguous stay blocked even if the ACP session is replaced.
    uncertain_agent_writes: HashSet<(String, String)>,
    /// If the bounded exact-fingerprint set fills, reject every later write rather than evicting a block.
    uncertain_agent_writes_saturated: bool,
    backend_instance: u64,
    clipboard: Arc<dyn Clipboard>,
    opener: Arc<dyn Opener>,
    /// Where pictures are saved to be opened in the browser.
    image_dir: Result<PathBuf, String>,
    downloads_dir: Result<PathBuf, String>,
    /// See [`Desktop::home_dir`].
    home_dir: Option<PathBuf>,
    /// Removes a test app's picture directory when the app is dropped.
    #[cfg(test)]
    scratch: Option<crate::testdir::TestDir>,
    /// How long a chat must stay selected before its messages are fetched, so scrolling through the list does not
    /// fetch every chat it passes.
    open_dwell: Duration,
    pub current: Option<String>,
    selected_at: Instant,
    pub filter: String,
    pub filtering: bool,
    pub unread_only: bool,
    pub focus: Focus,
    /// Which assistant session (if any) is shown in the main pane.
    agent_tab: FocusTab,
    pub states: HashMap<String, ChatState>,
    read: ReadState,
    /// Chat and channel composer state parked while assistant sessions are enabled.
    boxes: HashMap<String, TeamsBox>,
    drafts: HashMap<String, String>,
    pub editor: Editor,
    /// How keys are read: vim's modes, or the standard keys of a text box (see `Keymap`).
    pub keymap: Keymap,
    /// Whether a plain Enter sends in the standard keymap (see Editor::set_enter_sends); the hints follow it.
    pub enter_sends: bool,
    images: Images,
    /// Pictures drawn with the terminal's graphics protocol (see pp/gfx.rs).
    gfx: Gfx,
    /// URLs the user explicitly requested to load (unverified images from outside the organisation).
    explicit_loads: HashSet<String>,
    /// vtteams runs on another machine than the person (SSH), so its Downloads and clipboard are not theirs.
    remote: bool,
    pub img_mode: ImgMode,
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
    pub status: Option<(String, Instant, bool)>,
    /// The animation clock: one step about every 60 ms while the loop runs (never faster, however often it wakes), which
    /// the spinners are drawn from (two steps to a frame of them).
    pub tick: usize,
    /// When `tick` last moved.
    tick_at: Instant,
    /// The step of `tick` the header's gradient is drawn at: it moves a few times a second, and not at all while nobody
    /// can see it (see [`App::animate`]).
    pub header_phase: usize,
    pub quit: bool,
    pub overlay: Overlay,
    /// Exact request, selection and layout recorded after a successful terminal frame.
    presented_agent_permission: Option<(
        RequestHandle,
        PermissionRequest,
        Option<usize>,
        crate::agent::permit::Plan,
    )>,
    pub cmdline: Option<String>,
    pending_g: bool,
    ctrl_w: bool,
    /// The message being edited, if one is.
    editing: Option<Editing>,
    /// The message the next one sent will quote, if any (see `docs/internals.md`, "Messages, mentions and replies").
    replying: Option<Replying>,
    /// The title the next post to a channel will have, set with `:subject` (see `app/post.rs`).
    subject: Option<String>,
    /// The channel whose first-post question was just asked, and when (see `app/post.rs`).
    post_asked: Option<(String, Instant)>,
    /// `post_asked` as it stood when the key now being handled arrived: only the very next key answers the question.
    post_armed: Option<(String, Instant)>,
    /// Channels this session has posted or replied to; the first-post question is not asked again for them.
    posted_channels: HashSet<String>,
    /// The token of the latest edit dispatched for a message, kept past cancellation so a confirmation for an
    /// abandoned attempt (cancelled locally while still in flight, then the same message edited again) is known to
    /// be stale instead of overwriting the newer one it lost the race with.
    edit_tokens: HashMap<String, u64>,
    edit_seq: u64,
    /// Whether favourite chats are listed first, under a divider (the default), or among the rest.
    pub pin_favorites: bool,
    /// Which list the left pane shows. `Teams` only when the backend can list teams (see `teams_available`).
    pub tab: Tab,
    /// The teams and channels, and how they are folded.
    pub teams: Teams,
    /// What the cursor of the teams list stands on (the first row when it is on nothing listed now).
    team_cursor: Option<RowKey>,
    local_n: u64,
    last_yank: Option<String>,
    /// Pictures attached to the message being written, by chat (see `attachments.rs`).
    message_attachments: HashMap<String, Vec<attachments::Attached>>,
    /// Pictures of messages being sent, by local id, to put back on the box if the send is refused.
    sending_attachments: HashMap<String, Vec<attachments::Attached>>,
    /// Where things were drawn and how far each pane is scrolled; mouse events are matched against it.
    pub view: View,
    /// Directory lookups / chat creations in flight.
    lookups: usize,
    reactions: Reactions,
    presences: Presences,
    rosters: roster::Rosters,
    mention: mention::MentionState,
    own: Own,
    /// The column Up and Down in the message box are keeping, and where the cursor was left by the move that kept it:
    /// valid only while the cursor is still there (see move_editor_by_rows).
    editor_goal: Option<(usize, (usize, usize))>,
    bell: Bell,
    /// Searching the open chat's messages: the popup's text and rows, and the hits to step through afterwards.
    search: search::Search,
    pub sign_in: SignIn,
    /// When F6 was pressed while the sign-in was fine; a second press soon after goes ahead (see `sign_in_again`).
    sign_in_asked: Option<Instant>,
    pub sending: usize,
    /// Never tell the service anything about what was read. Set for a one-frame `--dump`, which looks at the newest
    /// chat without anyone reading it and must not change what other devices show as unread.
    pub read_only: bool,
    /// Mark links as terminal hyperlinks when drawing (the `hyperlinks` setting; see `hyperlink.rs`). Off until `main` turns it
    /// on, so tests and `--dump`, whose frames are read as text, see none.
    pub hyperlinks: bool,
    /// A persistent security warning, rendered separately from replaceable status messages.
    startup_notice: Option<String>,
    /// The encrypted copy of the lists kept for the next start-up, if there is one (see `app/cache.rs`).
    cache: Option<Arc<crate::cache::Cache>>,
    /// The lists have been read from the service since the cache was last written.
    cache_dirty: bool,
    /// When the cache was last written.
    cache_last: Option<Instant>,
    /// The least time between two writes of the cache.
    cache_gap: Duration,
    /// How many chats the cache this run started from held, and until when a list shorter than that is not written
    /// over it (see `cache_would_lose_chats`).
    cache_hold: Option<(usize, Instant)>,
    /// Who is signed in, as the cache says, until the service has said so itself: it is what tells the person's own
    /// name in a chat's title from the others, and the bell's own messages from theirs, before `me` has arrived.
    account_hint: Option<String>,
    /// Confirmation policy for assistant-requested Teams writes.
    assistant_confirm: crate::settings::AssistantConfirm,
}

/// How many search results the picker offers: one for each of the keys 1-9 that jump to it.
pub(crate) const MAX_PEOPLE_SHOWN: usize = 9;

/// How long after the first F6 on a working sign-in a second one counts as meant.
const SIGN_IN_CONFIRM_WINDOW: Duration = Duration::from_secs(10);

fn open_url(opener: &dyn Opener, url: &str) -> Result<(), String> {
    if !["https://", "http://", "mailto:"]
        .iter()
        .any(|p| url.starts_with(p))
    {
        return Err("refusing to open a non-web link".into());
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("refusing to open a link with spaces or control characters".into());
    }
    // A mail link opens a new message to the address; the parameters some mail programs honour (subject, body,
    // attachments) are not the sender's to choose.
    match url.strip_prefix("mailto:") {
        Some(rest) => opener.open(&format!(
            "mailto:{}",
            rest.split(['?', '#']).next().unwrap_or("")
        )),
        None => opener.open(url),
    }
}

/// Write `bytes` to `path`, readable by the current user only on Unix (the directory is private too, but it may have
/// existed before with a looser mode).
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

/// How often `open_image` sweeps `dir` for files to clean up, rather than on every picture opened.
const IMAGE_SWEEP_INTERVAL: Duration = Duration::from_secs(3600);

/// Show a decoded image in the browser. The image's own URL needs our credentials, which a browser doesn't have, so it
/// is saved (as PNG, in the private `dir`) and opened from there. Files older than a day are cleaned up, at most once
/// an hour: someone opening several pictures in a row should not repeat a full directory sweep for each one.
fn open_image(opener: &dyn Opener, dir: &Path, img: &RgbImage) -> Result<(), String> {
    use std::hash::{Hash, Hasher};
    static LAST_SWEEP: Mutex<Option<Instant>> = Mutex::new(None);
    teams_client::create_private_dir(dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let due = {
        let mut last = LAST_SWEEP.lock().unwrap_or_else(PoisonError::into_inner);
        let due = last.is_none_or(|t| t.elapsed() > IMAGE_SWEEP_INTERVAL);
        if due {
            *last = Some(Instant::now());
        }
        due
    };
    if due {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(24 * 3600));
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| format!("cannot encode image: {e}"))?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    img.as_raw().hash(&mut hasher);
    let path = dir.join(format!("image-{:016x}.png", hasher.finish()));
    write_private_file(&path, png.get_ref())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let url = url::Url::from_file_path(&path).map_err(|()| "bad image path".to_string())?;
    opener.open(url.as_str())
}

impl App {
    pub fn new(backend: Arc<dyn Backend>) -> Self {
        let workers = Workers::new(&backend);
        let desktop = Desktop {
            clipboard: Arc::new(clipboard::System::new()),
            opener: Arc::new(opener::Browser),
            image_dir: config::images_dir(),
            downloads_dir: config::downloads_dir(),
            home_dir: crate::chat_settings::home_dir(),
            open_dwell: OPEN_DWELL,
        };
        Self::with_parts(backend, workers, desktop)
    }

    /// A successful frame establishes the current Teams-write layout and selection.
    pub(crate) fn agent_write_frame_succeeded(&mut self) {
        let Overlay::AgentWrite(snapshot) = self.overlay.clone() else {
            return;
        };
        let Some(plan) = self.view.geometry.agent_write_plan.clone() else {
            if let Overlay::AgentWrite(write) = &mut self.overlay {
                write.invalidate_preview_coverage();
                write.layout_stale = true;
            }
            return;
        };
        let expected = crate::agent::permit::write_plan(self.view.screen, &snapshot);
        if plan != expected {
            if let Overlay::AgentWrite(write) = &mut self.overlay {
                write.invalidate_preview_coverage();
                write.layout_stale = true;
            }
            return;
        }
        let total = self.write_preview_line_count(&snapshot, &plan);
        let preview_fits = self.write_preview_fits(&snapshot, &plan);
        if let Overlay::AgentWrite(write) = &mut self.overlay
            && write.id == snapshot.id
        {
            write.record_preview_frame(&plan, total, preview_fits);
            write.layout_stale = false;
        }
    }

    /// An app that touches nothing outside itself: background work runs on the calling thread, the clipboard is in
    /// memory, links are recorded instead of opened, and a chat opens as soon as it is selected. No threads, timers or
    /// system state, so a test's outcome does not depend on timing.
    #[cfg(test)]
    pub fn for_test(backend: Arc<dyn Backend>) -> (Self, Fakes) {
        let fakes = Fakes {
            clipboard: Arc::new(clipboard::Memory::default()),
            opener: Arc::new(opener::Recorder::default()),
        };
        // Each test app has a picture directory of its own, created only if a picture is opened and removed when the
        // app is dropped.
        let scratch = crate::testdir::TestDir::reserve("test-images");
        let desktop = Desktop {
            clipboard: fakes.clipboard.clone(),
            opener: fakes.opener.clone(),
            image_dir: Ok(scratch.to_path_buf()),
            downloads_dir: Ok(scratch.join("downloads")),
            home_dir: Some(scratch.join("home")),
            open_dwell: Duration::ZERO,
        };
        let mut app = Self::with_parts(backend, Workers::inline(), desktop);
        app.agent_wake_dwell = Duration::ZERO;
        app.scratch = Some(scratch);
        (app, fakes)
    }

    /// Say that vtteams runs on another machine than the person (`config::runs_remotely`).
    pub fn set_remote(&mut self, remote: bool) {
        self.remote = remote;
    }

    /// Use `clipboard` for copying and pasting (the one `App::new` starts with is the system clipboard alone).
    pub fn set_clipboard(&mut self, clipboard: Arc<dyn Clipboard>) {
        self.clipboard = clipboard;
    }

    /// Set how often prepared assistant Teams writes require a UI confirmation.
    pub fn set_assistant_confirm(&mut self, policy: crate::settings::AssistantConfirm) {
        self.assistant_confirm = policy;
    }

    /// Set the selected profile's extra stdio MCP servers before installing its ACP link.
    /// The model, effort and mode the selected profile asks for; `None` keeps the agent's default.
    pub fn set_assistant_session_options(
        &mut self,
        model: Option<String>,
        effort: Option<String>,
        mode: Option<String>,
    ) {
        if let Some(agent) = self.agent.as_mut() {
            agent.model = model;
            agent.effort = effort;
            agent.mode = mode;
        } else {
            self.assistant_session_options = (model, effort, mode);
        }
    }

    /// How many chat assistants may run at once (`1` to `settings::MAX_LIVE_SESSIONS`).
    pub fn set_assistant_live_sessions(&mut self, count: usize) {
        self.assistant_live_sessions = count.clamp(1, crate::settings::MAX_LIVE_SESSIONS);
    }

    pub fn set_assistant_mcp_servers(&mut self, servers: Vec<McpServer>) {
        if let Some(agent) = self.agent.as_mut() {
            agent.extra_mcp_servers = servers;
        } else {
            self.assistant_mcp_servers = servers;
        }
    }

    /// Install an ACP link and its already-resolved command. The child is not launched until `start_agent`.
    pub fn set_agent_link(
        &mut self,
        link: Box<dyn AgentLink>,
        launch: Launch,
        session_cwd: PathBuf,
        signal: Option<AgentGuardSignal>,
    ) {
        let pending_sessions = self
            .agent
            .as_ref()
            .map(|agent| {
                agent
                    .pending_writes
                    .values()
                    .map(|pending| pending.session)
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        for session in pending_sessions {
            self.cancel_agent_writes(
                session,
                "assistant session was replaced before dispatch; no Teams write was sent",
            );
        }
        self.shutdown_agent(Duration::from_millis(200));
        self.presented_agent_permission = None;
        let session = SessionId::new(NEXT_AGENT_SESSION.fetch_add(1, Ordering::Relaxed));
        let (requests, mcp_requests) = channel();
        let (bridge_executable, mcp_endpoint, mcp_setup_error) = match std::env::current_exe()
            .and_then(|executable| {
                McpEndpoint::spawn(session, requests.clone()).map(|endpoint| (executable, endpoint))
            }) {
            Ok((executable, endpoint)) => (Some(executable), Some(endpoint), None),
            Err(error) => (
                None,
                None,
                Some(format!(
                    "assistant MCP endpoint unavailable ({:?})",
                    error.kind()
                )),
            ),
        };
        let extra_mcp_servers = std::mem::take(&mut self.assistant_mcp_servers);
        let (model, effort, mode) = std::mem::take(&mut self.assistant_session_options);
        self.agent = Some(AgentHost {
            model,
            effort,
            mode,
            reported: agent_settings::Reported::default(),
            takes_pictures: false,
            closes_sessions: false,
            attachments: HashMap::new(),
            link,
            launch,
            session_cwd,
            extra_mcp_servers,
            session,
            mcp_requests_tx: requests,
            additional_mcp_endpoints: HashMap::new(),
            additional_sessions: HashMap::new(),
            session_order: Vec::new(),
            bridge_executable,
            mcp_setup_error,
            mcp_endpoint,
            mcp_requests,
            tools: ToolRegistry::new(),
            confirm: WriteGate::default(),
            pending_writes: HashMap::new(),
            signal,
            started: false,
            ready: false,
            dead: false,
            briefed: false,
            used: false,
            remote_id: None,
            restoring: false,
            prompt_open: false,
            cancel_requested: false,
            composer: String::new(),
            transcript: Transcript::default(),
            permissions: VecDeque::new(),
            watching_turns: HashSet::new(),
            restored_sessions: HashSet::new(),
            reads: HashMap::new(),
            modes: HashMap::new(),
        });
        for (chat_id, draft) in self.drafts.drain() {
            self.boxes.entry(chat_id).or_default().text = draft;
        }
        if matches!(
            self.overlay,
            Overlay::AgentPermission(_) | Overlay::AgentWrite(_)
        ) {
            self.overlay = Overlay::None;
        }
        self.agent_tab = FocusTab::Teams;
    }

    /// The lock-free process cleanup signal for the panic hook, if an ACP link is installed.
    pub fn agent_guard_signal(&self) -> Option<AgentGuardSignal> {
        self.agent.as_ref()?.signal.clone()
    }

    /// Queue process launch and the single Phase 1 ACP session. The transport owns all process I/O.
    pub fn start_agent(&mut self) {
        if let Some(error) = self
            .agent
            .as_ref()
            .and_then(|agent| agent.mcp_setup_error.clone())
        {
            self.set_status(error, true);
        }
        // What the last run left for this agent and folder: the main session is loaded in place of a new one, and the
        // other tabs come back unloaded, to be loaded when they are first shown.
        let saved = self.saved_agent_sessions();
        let started = if let Some(agent) = self.agent.as_mut() {
            if agent.started {
                return;
            }
            agent.started = true;
            agent.link.request(Outbound::Start(agent.launch.clone()))
        } else {
            return;
        };
        let main = self.agent.as_ref().map(|agent| agent.session);
        let result = started.and_then(|()| {
            let main = main.ok_or(AgentError::InvalidState("the assistant is not enabled"))?;
            // Only a main session that was used has anything for the agent to load; an unused one was never kept.
            let restore = saved
                .as_ref()
                .and_then(|saved| saved.sessions().first())
                .filter(|session| session.used())
                .map(|session| session.remote_id.clone());
            if let Some(agent) = self.agent.as_mut() {
                agent.remote_id = restore.clone();
                agent.used = restore.is_some();
                if restore.is_some()
                    && let Some(saved) = saved.as_ref().and_then(|saved| saved.sessions().first())
                {
                    agent.transcript.expect_turn_times(saved.turn_times());
                }
            }
            self.request_agent_session(main, restore)
        });
        if let Err(error) = result {
            self.set_status(format!("assistant did not start: {error}"), true);
            self.shutdown_agent(Duration::from_millis(200));
        } else if let Some(saved) = saved {
            self.install_restored_sessions(&saved);
        }
    }

    /// What an earlier run saved for this agent profile and working folder, if anything usable.
    fn saved_agent_sessions(&self) -> Option<Saved> {
        let (store, profile) = self.assistant_state.as_ref()?;
        let agent = self.agent.as_ref()?;
        Saved::load(
            store.as_ref(),
            profile,
            &agent.session_cwd.to_string_lossy(),
        )
    }

    /// Bring back the assistants after the main one as they were left: bound the same, in the same order, each asleep
    /// until it is first needed (loading replays its whole history). However many there are, none runs yet, so none
    /// takes one of the live sessions.
    fn install_restored_sessions(&mut self, saved: &Saved) {
        let Some(agent) = self.agent.as_mut() else {
            return;
        };
        for session in saved.sessions().iter().skip(1) {
            let Some(kind) = session.kind() else {
                continue;
            };
            let id = SessionId::new(NEXT_AGENT_SESSION.fetch_add(1, Ordering::Relaxed));
            let mut state = AgentSession::new(kind);
            // An unused tab comes back as a tab only: its old id has nothing behind it, so a new session is started
            // when it is first shown, and nobody is told that a load failed.
            state.used = session.used();
            state.remote_id = session.used().then(|| session.remote_id.clone());
            state.unloaded = true;
            state.settings = session.settings().clone();
            state.transcript.expect_turn_times(session.turn_times());
            agent.additional_sessions.insert(id, state);
            agent.session_order.push(id);
        }
    }

    /// Ask the agent for the session `session`: a new one, or with `restore` the agent's own earlier session of that
    /// id, whose history it replays into the transcript before the session opens.
    fn request_agent_session(
        &mut self,
        session: SessionId,
        restore: Option<String>,
    ) -> Result<(), AgentError> {
        let agent = self
            .agent
            .as_mut()
            .ok_or(AgentError::InvalidState("the assistant is not enabled"))?;
        let main = session == agent.session;
        if !main
            && !agent.additional_mcp_endpoints.contains_key(&session)
            && agent.bridge_executable.is_some()
            && let Ok(endpoint) = McpEndpoint::spawn(session, agent.mcp_requests_tx.clone())
        {
            agent.additional_mcp_endpoints.insert(session, endpoint);
        }
        let endpoint = if main {
            agent.mcp_endpoint.as_ref()
        } else {
            agent.additional_mcp_endpoints.get(&session)
        };
        let mut mcp_servers = endpoint
            .zip(agent.bridge_executable.as_ref())
            .map(|(endpoint, executable)| vec![endpoint.declaration(executable.clone())])
            .unwrap_or_default();
        mcp_servers.extend(agent.extra_mcp_servers.iter().cloned());
        let restoring = restore.is_some();
        if restoring {
            if main {
                agent.restoring = true;
                agent.transcript.begin_replay();
            } else if let Some(state) = agent.additional_sessions.get_mut(&session) {
                state.restoring = true;
                state.transcript.begin_replay();
            }
        }
        // A chat's own settings come before the profile's.
        let own = agent
            .additional_sessions
            .get(&session)
            .map(|state| state.settings.clone())
            .unwrap_or_default();
        let result = agent.link.request(Outbound::NewSession(NewSession {
            local_id: session,
            cwd: agent.session_cwd.clone(),
            mcp_servers,
            model: own.model.clone().or_else(|| agent.model.clone()),
            effort: own.effort.clone().or_else(|| agent.effort.clone()),
            mode: own.mode.clone().or_else(|| agent.mode.clone()),
            directories: own.directory_paths(),
            restore,
        }));
        if result.is_err() && restoring {
            self.stop_restoring(session);
        }
        result
    }

    /// Leave replay mode and forget what had been replayed.
    fn stop_restoring(&mut self, session: SessionId) {
        let Some(agent) = self.agent.as_mut() else {
            return;
        };
        if session == agent.session {
            agent.restoring = false;
            agent.transcript = Transcript::default();
        } else if let Some(state) = agent.additional_sessions.get_mut(&session) {
            state.restoring = false;
            state.transcript = Transcript::default();
        }
    }

    /// Write down which sessions this run has, for the next one to load. Only the ids and bindings, never text.
    fn save_agent_sessions(&self) {
        let (Some((store, profile)), Some(agent)) =
            (self.assistant_state.as_ref(), self.agent.as_ref())
        else {
            return;
        };
        let Some(main) = agent.remote_id.clone() else {
            return;
        };
        let mut sessions = vec![
            SavedSession::new(main, &SessionKind::Main, agent.used)
                .with_turn_times(&agent.transcript.turn_times()),
        ];
        for id in &agent.session_order {
            let Some(state) = agent.additional_sessions.get(id) else {
                continue;
            };
            // A tab nobody has used is kept as a tab, with or without an id; a used one cannot be loaded without it.
            let remote = state.remote_id.clone().unwrap_or_default();
            if state.used && remote.is_empty() {
                continue;
            }
            sessions.push(
                SavedSession::new(remote, &state.kind, state.used)
                    .with_turn_times(&state.transcript.turn_times())
                    .with_settings(&state.settings),
            );
        }
        Saved::new(profile, &agent.session_cwd.to_string_lossy(), sessions).save(store.as_ref());
    }

    /// Start an assistant that is not running (one restored from the last run, or put to sleep) when it is needed: a
    /// used one loads its history, and one nobody used (which the agent never kept, so there is nothing to load) starts
    /// a new session without a word about it. When the live sessions are all taken, the one used longest ago goes to
    /// sleep first; if none can, this one stays asleep and the person is told why.
    fn load_restored_session(&mut self, session: SessionId) {
        if !self
            .agent
            .as_ref()
            .and_then(|agent| agent.additional_sessions.get(&session))
            .is_some_and(|state| state.unloaded)
        {
            return;
        }
        if let Err(why) = self.free_agent_slot(Some(session)) {
            self.set_status(why, true);
            return;
        }
        self.touch_agent_session(session);
        let Some(state) = self
            .agent
            .as_mut()
            .and_then(|agent| agent.additional_sessions.get_mut(&session))
        else {
            return;
        };
        let was_asleep = state.asleep;
        state.unloaded = false;
        state.asleep = false;
        let restore = if state.used {
            state.remote_id.clone()
        } else {
            state.remote_id = None;
            None
        };
        if was_asleep && restore.is_some() {
            // The replay adds to what a transcript has, so it starts empty (keeping the times), and what was shown
            // stays on screen until the replay has made it again.
            let old = std::mem::take(&mut state.transcript);
            state.transcript.expect_turn_times(old.turn_times());
            state.shadow = Some(old);
        }
        if let Err(error) = self.request_agent_session(session, restore) {
            self.set_status(format!("assistant session did not load: {error}"), true);
            // Nothing was asked of the agent, so it is as asleep as it was.
            if let Some(state) = self
                .agent
                .as_mut()
                .and_then(|agent| agent.additional_sessions.get_mut(&session))
            {
                state.unloaded = true;
                state.asleep = was_asleep;
                if let Some(old) = state.shadow.take() {
                    state.transcript = old;
                }
            }
        }
    }

    /// The sessions of chats and channels that are running in the agent, or starting there.
    fn live_agent_sessions(&self) -> Vec<SessionId> {
        self.agent
            .as_ref()
            .map(|agent| {
                agent
                    .additional_sessions
                    .iter()
                    .filter(|(_, state)| !state.unloaded && !state.dead)
                    .map(|(id, _)| *id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether another assistant can start without putting one to sleep.
    fn agent_slot_is_free(&self) -> bool {
        self.live_agent_sessions().len() < self.assistant_live_sessions
    }

    /// Note that `session` is in use now, so it is the last to be put to sleep.
    fn touch_agent_session(&mut self, session: SessionId) {
        self.agent_use_clock = self.agent_use_clock.wrapping_add(1);
        let clock = self.agent_use_clock;
        if let Some(state) = self
            .agent
            .as_mut()
            .and_then(|agent| agent.additional_sessions.get_mut(&session))
        {
            state.last_used = clock;
        }
    }

    /// Whether `session` can be put to sleep now: it is running, nothing is being said in it or asked of the person for
    /// it, nobody is looking at it, and nothing it was told to watch for is waiting.
    fn agent_session_can_sleep(&self, session: SessionId) -> bool {
        let Some(agent) = self.agent.as_ref() else {
            return false;
        };
        let Some(state) = agent.additional_sessions.get(&session) else {
            return false;
        };
        state.ready
            && !state.dead
            && !state.unloaded
            && !state.restoring
            && !state.prompt_open
            && self.active_agent_session() != Some(session)
            && !agent.watching_turns.contains(&session)
            && !agent.permissions.iter().any(|p| p.session == session)
            && !agent
                .pending_writes
                .values()
                .any(|write| write.session == session)
    }

    /// Make room for one more running assistant (`wanted`, if it is one that exists already): while the live sessions
    /// are all taken, put to sleep the one used longest ago that can be. The reason it cannot is returned as text for
    /// the person.
    fn free_agent_slot(&mut self, wanted: Option<SessionId>) -> Result<(), String> {
        loop {
            let live: Vec<SessionId> = self
                .live_agent_sessions()
                .into_iter()
                .filter(|id| Some(*id) != wanted)
                .collect();
            if live.len() < self.assistant_live_sessions {
                return Ok(());
            }
            // An agent that cannot close a session has none to put to sleep: the limit is a limit.
            let closes = self
                .agent
                .as_ref()
                .is_some_and(|agent| agent.closes_sessions);
            let victim = live
                .iter()
                .copied()
                .filter(|id| closes && self.agent_session_can_sleep(*id))
                .min_by_key(|id| {
                    self.agent
                        .as_ref()
                        .and_then(|agent| agent.additional_sessions.get(id))
                        .map_or(0, |state| state.last_used)
                });
            let Some(victim) = victim else {
                return Err(self.no_room_for_an_assistant(&live));
            };
            self.put_agent_session_to_sleep(victim)?;
        }
    }

    /// Why one more assistant cannot run: which chats hold the places, and what to do about it.
    fn no_room_for_an_assistant(&self, live: &[SessionId]) -> String {
        let can_close = self
            .agent
            .as_ref()
            .is_some_and(|agent| agent.closes_sessions);
        let names = live
            .iter()
            .filter_map(|id| {
                let agent = self.agent.as_ref()?;
                match &agent.additional_sessions.get(id)?.kind {
                    SessionKind::Chat(chat) | SessionKind::Channel(chat) => {
                        Some(self.chat_name_for_agent(chat))
                    }
                    SessionKind::Main | SessionKind::Workspace => None,
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let held = if names.is_empty() {
            format!("{} assistants are running", live.len())
        } else {
            format!("{} assistants are running ({names})", live.len())
        };
        if can_close {
            format!("{held} and none can sleep now: let one finish, or end it with :agent unbind")
        } else {
            format!(
                "{held} and this agent cannot close a session: end one with :agent unbind, or raise live_sessions"
            )
        }
    }

    /// A chat's title for a message about its assistant, short and safe to show.
    fn chat_name_for_agent(&self, id: &str) -> String {
        let title = self
            .chats
            .items()
            .iter()
            .find(|chat| chat.id == id)
            .map(|chat| chat.title(self.me_id()))
            .unwrap_or_else(|| "a chat".to_owned());
        let title = crate::inline_style::strip(&teams_client::clean(&title));
        let mut short: String = title.chars().take(24).collect();
        if title.chars().count() > 24 {
            short.push('…');
        }
        short
    }

    /// Put a running assistant to sleep: the agent closes its session and frees what it holds, the conversation stays
    /// the agent's to load again, and what the chat showed of it stays on screen, greyed, until it is woken.
    fn put_agent_session_to_sleep(&mut self, session: SessionId) -> Result<(), String> {
        let Some(agent) = self.agent.as_mut() else {
            return Err("the assistant is not enabled".to_owned());
        };
        if !agent.closes_sessions {
            return Err("this agent cannot close a session, so none can sleep".to_owned());
        }
        agent
            .link
            .request(Outbound::CloseSession { session })
            .map_err(|error| format!("an assistant could not be put to sleep: {error}"))?;
        if let Some(state) = agent.additional_sessions.get_mut(&session) {
            state.ready = false;
            state.unloaded = true;
            state.asleep = true;
        }
        agent.restored_sessions.remove(&session);
        if let Some(mut endpoint) = agent.additional_mcp_endpoints.remove(&session) {
            endpoint.shutdown();
        }
        log::info!(
            "assistant: session {session:?} put to sleep ({} of {} running)",
            self.live_agent_sessions().len(),
            self.assistant_live_sessions
        );
        Ok(())
    }

    /// Install where the sessions of this run are remembered, and the agent profile they belong to.
    pub fn set_assistant_state(
        &mut self,
        store: Arc<dyn teams_client::CredentialStore>,
        profile: String,
    ) {
        self.assistant_state = Some((store, profile));
    }

    /// The parts of a session that restoring touches, whether it is the main session or one of the others.
    fn agent_slots(&mut self, session: SessionId) -> Option<SessionSlots<'_>> {
        let agent = self.agent.as_mut()?;
        if session == agent.session {
            Some(SessionSlots {
                transcript: &mut agent.transcript,
                remote_id: &mut agent.remote_id,
                restoring: &mut agent.restoring,
                briefed: &mut agent.briefed,
                used: &mut agent.used,
                ready: &mut agent.ready,
            })
        } else {
            let state = agent.additional_sessions.get_mut(&session)?;
            Some(SessionSlots {
                transcript: &mut state.transcript,
                remote_id: &mut state.remote_id,
                restoring: &mut state.restoring,
                briefed: &mut state.briefed,
                used: &mut state.used,
                ready: &mut state.ready,
            })
        }
    }

    /// Whether the agent is replaying this session's history.
    fn agent_session_restoring(&self, session: SessionId) -> bool {
        let Some(agent) = self.agent.as_ref() else {
            return false;
        };
        if session == agent.session {
            agent.restoring
        } else {
            agent
                .additional_sessions
                .get(&session)
                .is_some_and(|state| state.restoring)
        }
    }

    fn agent_session_dead(&self, session: SessionId) -> bool {
        let Some(agent) = self.agent.as_ref() else {
            return true;
        };
        if session == agent.session {
            agent.dead
        } else {
            agent
                .additional_sessions
                .get(&session)
                .is_none_or(|state| state.dead)
        }
    }

    /// Stop the agent link within `budget`; safe to call again from `Drop`.
    pub fn shutdown_agent(&mut self, budget: Duration) {
        if let Some(agent) = self.agent.as_mut() {
            agent.link.shutdown(budget);
            if let Some(mut endpoint) = agent.mcp_endpoint.take() {
                endpoint.shutdown();
            }
            for (_, mut endpoint) in agent.additional_mcp_endpoints.drain() {
                endpoint.shutdown();
            }
        }
    }

    /// Ask the ACP supervisor to stop without blocking the UI thread.
    pub fn stop_agent(&mut self) {
        // Stopping the assistant ends this agent's conversations: its next run starts fresh. Another agent's saved
        // sessions are left alone. Quitting does not come through here.
        if let (Some((store, profile)), Some(agent)) =
            (self.assistant_state.as_ref(), self.agent.as_ref())
        {
            Saved::forget(
                store.as_ref(),
                profile,
                &agent.session_cwd.to_string_lossy(),
            );
        }
        let result = self
            .agent
            .as_mut()
            .and_then(|agent| agent.started.then(|| agent.link.request(Outbound::Stop)));
        if let Some(Err(error)) = result {
            self.set_status(format!("assistant did not stop cleanly: {error}"), true);
        }
    }

    /// Whether an assistant tab is installed, including while its child is starting or has exited.
    pub fn assistant_available(&self) -> bool {
        self.agent.is_some()
    }

    /// Whether an assistant session is currently shown.
    pub fn assistant_tab_active(&self) -> bool {
        self.assistant_available() && matches!(self.agent_tab, FocusTab::Session(_))
    }

    fn active_agent_session(&self) -> Option<SessionId> {
        match self.agent_tab {
            FocusTab::Teams => None,
            FocusTab::Session(session) => Some(session),
        }
    }

    /// Whether the chat or channel list says `id` has a message newer than any this app holds for it, or holds none
    /// yet. A conversation the lists do not know is treated as having news, so it is never read less than before.
    fn list_has_news_for(&self, id: &str) -> bool {
        let listed = self
            .chats
            .items()
            .iter()
            .find(|chat| chat.id == id)
            .map(|chat| chat.preview.as_ref().map(|preview| preview.created))
            .or_else(|| {
                self.teams
                    .channel(id)
                    .map(|(_, channel)| channel.last.as_ref().map(|last| last.created))
            });
        let Some(listed) = listed else {
            return true;
        };
        let held = self.states.get(id).and_then(|state| {
            state
                .messages()
                .iter()
                .filter(|message| !message.id.starts_with("local-"))
                .map(|message| message.created)
                .max()
        });
        match (listed, held) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(listed), Some(held)) => listed > held,
        }
    }

    fn bound_agent_conversations(&self) -> Vec<String> {
        self.agent
            .as_ref()
            .into_iter()
            .flat_map(|agent| agent.additional_sessions.values())
            .filter_map(|state| match &state.kind {
                SessionKind::Chat(id) | SessionKind::Channel(id) => Some(id.clone()),
                SessionKind::Main | SessionKind::Workspace => None,
            })
            .collect()
    }

    #[cfg(test)]
    /// The assistant session currently displayed, if any.
    pub fn active_agent_session_id(&self) -> Option<SessionId> {
        self.active_agent_session()
    }

    #[cfg(test)]
    /// The primary assistant session id, if installed.
    pub fn main_agent_session_id(&self) -> Option<SessionId> {
        self.agent.as_ref().map(|agent| agent.session)
    }

    fn agent_session_ready(&self, session: SessionId) -> bool {
        let Some(agent) = self.agent.as_ref() else {
            return false;
        };
        if session == agent.session {
            agent.ready && !agent.dead
        } else {
            agent
                .additional_sessions
                .get(&session)
                .is_some_and(|state| state.ready && !state.dead)
        }
    }

    fn agent_session_prompt_open(&self, session: SessionId) -> bool {
        let Some(agent) = self.agent.as_ref() else {
            return false;
        };
        if session == agent.session {
            agent.prompt_open
        } else {
            agent
                .additional_sessions
                .get(&session)
                .is_some_and(|state| state.prompt_open)
        }
    }

    fn agent_session_kind(&self, session: SessionId) -> Option<SessionKind> {
        let agent = self.agent.as_ref()?;
        if session == agent.session {
            Some(SessionKind::Main)
        } else {
            agent
                .additional_sessions
                .get(&session)
                .map(|state| state.kind.clone())
        }
    }

    fn add_agent_session(&mut self, kind: SessionKind) -> Option<SessionId> {
        let Some(agent) = self.agent.as_ref() else {
            self.set_status("the assistant is not enabled", true);
            return None;
        };
        // Started first: starting brings back the tabs of the last run, and one of them may be this one.
        if !agent.started {
            self.start_agent();
        }
        let agent = self.agent.as_ref()?;
        if let Some(existing) = agent
            .additional_sessions
            .iter()
            .find_map(|(id, state)| (state.kind == kind).then_some(*id))
        {
            return Some(existing);
        }
        // Every chat can have an assistant; only so many run at once, and one over that puts another to sleep.
        if let Err(why) = self.free_agent_slot(None) {
            self.set_status(why, true);
            return None;
        }
        let session = SessionId::new(NEXT_AGENT_SESSION.fetch_add(1, Ordering::Relaxed));
        // What was set in the dialog before the session existed (a chat being given its assistant) is its from the start.
        let mut state = AgentSession::new(kind.clone());
        if let SessionKind::Chat(id) | SessionKind::Channel(id) = &kind
            && let Some(settings) = self.pending_agent_settings.remove(id)
        {
            state.settings = settings;
        }
        let agent = self.agent.as_mut()?;
        agent.additional_sessions.insert(session, state);
        agent.session_order.push(session);
        self.touch_agent_session(session);
        if let Err(error) = self.request_agent_session(session, None) {
            if let Some(agent) = self.agent.as_mut() {
                agent.additional_sessions.remove(&session);
                agent.session_order.retain(|id| *id != session);
                agent.additional_mcp_endpoints.remove(&session);
                agent.watching_turns.remove(&session);
                agent.restored_sessions.remove(&session);
                agent.reads.remove(&session);
                agent.modes.remove(&session);
            }
            self.set_status(format!("assistant session did not open: {error}"), true);
            return None;
        }
        Some(session)
    }

    fn switch_to_agent_session(&mut self, session: SessionId) {
        if self.active_agent_session() == Some(session) {
            return;
        }
        // An assistant that is asleep (restored from the last run, or put to sleep) is woken now.
        self.load_restored_session(session);
        // No room for it (every running assistant is busy): the person has been told, and the prompt stays closed.
        if self
            .agent
            .as_ref()
            .and_then(|agent| agent.additional_sessions.get(&session))
            .is_some_and(|state| state.unloaded)
        {
            return;
        }
        self.touch_agent_session(session);
        let mut carried: Option<String> = None;
        if let Some(previous) = self.active_agent_session() {
            let composer = self.editor.text();
            if let Some(agent) = self.agent.as_mut() {
                if previous == agent.session {
                    agent.composer = composer;
                } else if let Some(state) = agent.additional_sessions.get_mut(&previous) {
                    state.composer = composer;
                }
            }
        } else {
            // What is in the message box goes with the person into the prompt (unless it is an edit of a sent message,
            // which is not theirs to turn into a prompt): they decide where text is going as they type it.
            carried = (self.editing.is_none())
                .then(|| self.editor.text())
                .filter(|text| !text.trim().is_empty());
            self.park_current_teams_box();
            self.editing = None;
            self.replying = None;
            self.subject = None;
        }
        self.agent_tab = FocusTab::Session(session);
        let composer = self.agent.as_ref().and_then(|agent| {
            if session == agent.session {
                Some(agent.composer.clone())
            } else {
                agent
                    .additional_sessions
                    .get(&session)
                    .map(|state| state.composer.clone())
            }
        });
        if let Some(composer) = composer {
            self.editor.set_text(&composer);
        }
        if let Some(text) = carried {
            self.editor.set_text(&text);
            // It has moved: the message box does not keep a second copy to bring back.
            if let Some(chat) = self.current.clone() {
                if let Some(parked) = self.boxes.get_mut(&chat) {
                    parked.text.clear();
                }
                if self.boxes.get(&chat).is_some_and(TeamsBox::is_empty) {
                    self.boxes.remove(&chat);
                }
            }
        }
        self.focus = Focus::Editor;
        self.editor.set_mode(crate::editor::Mode::Insert);
    }

    fn park_current_teams_box(&mut self) {
        if !self.assistant_available() || self.assistant_tab_active() {
            return;
        }
        let Some(chat_id) = self.current.clone() else {
            return;
        };
        let state = TeamsBox {
            text: self.editor.text(),
            editing: self.editing.take(),
            replying: self.replying.take(),
            subject: self.subject.take(),
        };
        self.drafts.remove(&chat_id);
        if state.is_empty() {
            self.boxes.remove(&chat_id);
        } else {
            self.boxes.insert(chat_id, state);
        }
    }

    fn load_current_teams_box(&mut self) {
        let Some(chat_id) = self.current.clone() else {
            self.editor.clear();
            self.editing = None;
            self.replying = None;
            self.subject = None;
            return;
        };
        if self.assistant_available() {
            if let Some(state) = self.boxes.remove(&chat_id) {
                self.editor.set_text(&state.text);
                self.editing = state.editing;
                self.replying = state.replying;
                self.subject = state.subject;
            } else {
                self.editor.clear();
                self.editing = None;
                self.replying = None;
                self.subject = None;
            }
        } else {
            match self.drafts.get(&chat_id) {
                Some(draft) => self.editor.set_text(draft),
                None => self.editor.clear(),
            }
            self.editing = None;
            self.replying = None;
            self.subject = None;
        }
    }

    #[cfg(test)]
    /// The currently selected assistant transcript, if an ACP session is installed.
    pub fn agent_transcript(&self) -> Option<&Transcript> {
        let session = self.active_agent_session()?;
        let agent = self.agent.as_ref()?;
        if session == agent.session {
            Some(&agent.transcript)
        } else {
            Some(&agent.additional_sessions.get(&session)?.transcript)
        }
    }

    /// Whether the ACP session has opened and can accept prompts.
    pub fn agent_ready(&self) -> bool {
        self.active_agent_session()
            .is_some_and(|session| self.agent_session_ready(session))
    }

    /// Whether a prompt is waiting for its terminal event.
    pub fn agent_prompt_open(&self) -> bool {
        self.active_agent_session()
            .is_some_and(|session| self.agent_session_prompt_open(session))
    }

    #[cfg(test)]
    /// Switch to the main assistant tab, parking the selected Teams chat's draft.
    pub fn show_agent_tab(&mut self) {
        if self.agent.is_none() {
            self.set_status("the assistant is not enabled", true);
            return;
        }
        let Some(session) = self.agent.as_ref().map(|agent| agent.session) else {
            return;
        };
        self.switch_to_agent_session(session);
    }

    /// The session bound to the chat or channel `id`, if there is one.
    fn bound_session_of(&self, id: &str) -> Option<SessionId> {
        self.agent
            .as_ref()?
            .additional_sessions
            .iter()
            .find_map(|(session, state)| match &state.kind {
                SessionKind::Chat(bound) | SessionKind::Channel(bound) if bound == id => {
                    Some(*session)
                }
                _ => None,
            })
    }

    /// Whether the open chat has an assistant that is on: one is bound to it, and it has not been hidden.
    pub fn agent_on_here(&self) -> bool {
        self.current.as_deref().is_some_and(|id| {
            self.bound_session_of(id).is_some() && !self.agent_hidden.contains(id)
        })
    }

    /// What the open chat's assistant is doing while a turn runs, for the row above the message box: thinking, working
    /// (nothing said yet, or a tool running) or replying. `None` when it is off, idle or hidden.
    pub fn agent_activity(&self) -> Option<&'static str> {
        use crate::agent::transcript::RowKind;
        if !self.agent_on_here() {
            return None;
        }
        let session = self.bound_session_of(self.current.as_deref()?)?;
        if !self.agent_session_prompt_open(session) {
            return None;
        }
        let agent = self.agent.as_ref()?;
        let transcript = if session == agent.session {
            &agent.transcript
        } else {
            &agent.additional_sessions.get(&session)?.transcript
        };
        Some(match transcript.newest_row_of_turn().map(|row| row.kind) {
            Some(RowKind::Thought) => "thinking",
            Some(RowKind::Assistant) => "replying",
            _ => "working",
        })
    }

    /// The permission mode of the open chat's assistant, in the words for its title and whether it leaves some of the
    /// agent's own work unasked. `None` before the agent has said, or when the assistant is off here.
    pub fn agent_mode_pill(&self) -> Option<(String, bool)> {
        if !self.agent_on_here() {
            return None;
        }
        let session = self.bound_session_of(self.current.as_deref()?)?;
        let mode = self.agent.as_ref()?.modes.get(&session)?;
        let words =
            crate::agent::mode::pill(&crate::inline_style::strip(&teams_client::clean(mode)));
        Some((words, crate::agent::mode::oversight(mode).skips_asking()))
    }

    /// Whether the assistant of session `session` is not running in the agent: asleep until it is next needed.
    fn agent_session_asleep(&self, session: SessionId) -> bool {
        self.agent.as_ref().is_some_and(|agent| {
            agent
                .additional_sessions
                .get(&session)
                .is_some_and(|state| state.unloaded && !state.dead)
        })
    }

    /// Whether the open chat's assistant is on and asleep, which its title and its turns show by being greyed.
    pub fn agent_asleep_here(&self) -> bool {
        self.agent_on_here()
            && self
                .current
                .as_deref()
                .and_then(|id| self.bound_session_of(id))
                .is_some_and(|session| self.agent_session_asleep(session))
    }

    /// What the open chat's title says of its assistant ("agent", "agent offline"), when it is on. What it is doing in a
    /// turn is said above the message box instead (`agent_activity`).
    pub fn agent_chat_status(&self) -> Option<String> {
        if !self.agent_on_here() {
            return None;
        }
        let session = self.bound_session_of(self.current.as_deref()?)?;
        let spinner = crate::theme::SPINNER[(self.tick / 2) % crate::theme::SPINNER.len()];
        Some(if self.agent_session_dead(session) {
            "agent offline".to_owned()
        } else if self.agent_session_restoring(session) {
            format!("agent {spinner} restoring")
        } else if self.agent_session_asleep(session) {
            "agent asleep".to_owned()
        } else if !self.agent_session_ready(session) {
            "agent starting".to_owned()
        } else {
            "agent".to_owned()
        })
    }

    /// Turn the assistant on for the open chat: bind one if the chat has none, show its turns among the messages and
    /// make the box a prompt to it. Nothing the chat has said to the assistant is lost by turning it off and on.
    pub fn agent_on(&mut self) {
        if self.agent.is_none() {
            self.set_status("the assistant is not enabled", true);
            return;
        }
        let Some(id) = self.current.clone() else {
            self.set_status("open a chat or channel first", true);
            return;
        };
        self.agent_hidden.remove(&id);
        self.show_bound_agent_tab();
    }

    /// Hide the assistant's turns in the open chat and make the box a message again. Its conversation is kept.
    pub fn agent_off(&mut self) {
        let Some(id) = self.current.clone() else {
            return;
        };
        if self.bound_session_of(&id).is_none() {
            self.set_status("no assistant is bound to this chat", true);
            return;
        }
        self.show_teams_tab();
        self.agent_hidden.insert(id);
    }

    /// Remove the assistant from the open chat for good: its session is forgotten and what it said goes from the chat's
    /// timeline. Nothing else removes a bound assistant.
    pub fn agent_unbind(&mut self) {
        let Some(id) = self.current.clone() else {
            return;
        };
        let Some(session) = self.bound_session_of(&id) else {
            self.set_status("no assistant is bound to this chat", true);
            return;
        };
        if self.agent_session_prompt_open(session) {
            self.set_status(
                "wait for the assistant to finish or cancel it with Esc first",
                true,
            );
            return;
        }
        if self.active_agent_session() == Some(session) {
            self.show_teams_tab();
        }
        // A session still running in the agent is closed, so it stops holding what the agent keeps for it (and one of the
        // places for running assistants).
        if let Some(agent) = self.agent.as_mut()
            && agent.closes_sessions
            && agent
                .additional_sessions
                .get(&session)
                .is_some_and(|state| state.ready && !state.unloaded && !state.prompt_open)
            && let Err(error) = agent.link.request(Outbound::CloseSession { session })
        {
            log::warn!(
                "assistant: session {session:?} was not closed: {}",
                error.for_log()
            );
        }
        if let Some(agent) = self.agent.as_mut() {
            agent.additional_sessions.remove(&session);
            agent.watching_turns.remove(&session);
            agent.restored_sessions.remove(&session);
            agent.reads.remove(&session);
            agent.modes.remove(&session);
            agent
                .session_order
                .retain(|candidate| *candidate != session);
            if let Some(mut endpoint) = agent.additional_mcp_endpoints.remove(&session) {
                endpoint.shutdown();
            }
        }
        self.agent_hidden.remove(&id);
        self.save_agent_sessions();
        self.set_status("the assistant was removed from this chat", false);
    }

    /// Ctrl-G: turn the box from a message into a prompt for the chat's assistant, or back. In a chat with no assistant
    /// it turns one on first.
    pub fn toggle_prompt_mode(&mut self) {
        if self.write_edit.is_some() {
            self.set_status(
                "finish editing the assistant's draft first: Enter or Esc",
                true,
            );
            return;
        }
        if self.assistant_tab_active() {
            // What was typed as a prompt stays in the box as a message.
            let (session, carried) = (self.active_agent_session(), self.editor.text());
            self.show_teams_tab();
            if !carried.trim().is_empty() {
                self.editor.set_text(&carried);
                if let (Some(agent), Some(session)) = (self.agent.as_mut(), session) {
                    if session == agent.session {
                        agent.composer.clear();
                    } else if let Some(state) = agent.additional_sessions.get_mut(&session) {
                        state.composer.clear();
                    }
                }
            }
        } else {
            self.start_assistant_here();
        }
    }

    /// Open or focus a session bound to the selected chat or channel.
    pub fn show_bound_agent_tab(&mut self) {
        let Some(id) = self.current.clone() else {
            self.set_status("open a chat or channel first", true);
            return;
        };
        let kind = if self.current_channel().is_some() {
            SessionKind::Channel(id.clone())
        } else {
            SessionKind::Chat(id.clone())
        };
        if let Some(session) = self.add_agent_session(kind) {
            self.states
                .entry(id)
                .or_insert_with(ChatState::new)
                .sched
                .refresh_soon();
            self.switch_to_agent_session(session);
        }
    }

    /// Switch back to the Teams chat, restoring its draft without overwriting the assistant composer.
    pub fn show_teams_tab(&mut self) {
        if !self.assistant_tab_active() {
            return;
        }
        let session = self.active_agent_session();
        let composer = self.editor.text();
        if let Some(agent) = self.agent.as_mut()
            && let Some(session) = session
        {
            if session == agent.session {
                agent.composer = composer;
            } else if let Some(state) = agent.additional_sessions.get_mut(&session) {
                state.composer = composer;
            }
        }
        self.agent_tab = FocusTab::Teams;
        self.load_current_teams_box();
        self.focus = Focus::Editor;
        self.editor.set_mode(crate::editor::Mode::Insert);
    }

    /// Submit the assistant composer. A user transcript row is created only after the transport accepts the prompt.
    pub fn submit_agent_prompt(&mut self) {
        let Some(session) = self.active_agent_session() else {
            self.set_status("press Ctrl-G to prompt this chat's assistant", true);
            return;
        };
        let text = teams_client::clean(&self.editor.text());
        if text.trim().is_empty() && self.prompt_attachments().is_empty() {
            self.set_status("nothing to send to the assistant", true);
            return;
        }
        if text.len() > crate::agent::transcript::MAX_TEXT_BYTES {
            self.set_status(
                "assistant prompts are limited to 1 MiB of cleaned text",
                true,
            );
            return;
        }
        let Some(agent) = self.agent.as_ref() else {
            self.set_status("the assistant is not enabled", true);
            return;
        };
        let session_dead = if session == agent.session {
            agent.dead
        } else {
            agent
                .additional_sessions
                .get(&session)
                .is_none_or(|state| state.dead)
        };
        if session_dead {
            self.set_status(
                "the assistant has exited; restart vtteams to launch it again",
                true,
            );
            return;
        }
        if !self.agent_session_ready(session) {
            self.set_status("the assistant session is still starting", false);
            return;
        }
        if self.agent_session_prompt_open(session) {
            self.set_status(
                "wait for the assistant turn to finish or cancel it with Esc",
                true,
            );
            return;
        }
        // The first prompt of a session carries the briefing; the transcript shows only what the person typed.
        let briefing = self.agent.as_ref().and_then(|agent| {
            let (kind, briefed, instructions, all_chats) = if session == agent.session {
                (SessionKind::Main, agent.briefed, String::new(), false)
            } else {
                let state = agent.additional_sessions.get(&session)?;
                (
                    state.kind.clone(),
                    state.briefed,
                    state.settings.instructions.clone(),
                    state.settings.all_chats,
                )
            };
            (!briefed).then(|| crate::agent::briefing::briefing(&kind, &instructions, all_chats))
        });
        let wire_text = match &briefing {
            Some(briefing) => format!("{briefing}{text}"),
            None => text.clone(),
        };
        let attached = self.take_attachments(session);
        // What the transcript shows of the prompt: what was typed, then what went with it.
        let shown = if attached.is_empty() {
            text.clone()
        } else {
            let names = attached
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("{text}\n\n📎 {names}").trim_start().to_owned()
        };
        let result = self.agent.as_mut().map(|agent| {
            agent.link.request(Outbound::Prompt {
                session,
                text: wire_text,
                attachments: attached.iter().map(|a| a.what.clone()).collect(),
            })
        });
        if !matches!(result, Some(Ok(()))) {
            self.restore_attachments(session, attached);
        }
        let text = shown;
        match result {
            Some(Ok(())) => {
                self.touch_agent_session(session);
                // The first prompt makes the session one the agent keeps, so it is worth loading next time.
                let mut newly_used = false;
                if let Some(agent) = self.agent.as_mut() {
                    if session == agent.session {
                        agent.transcript.begin_turn(&text);
                        agent.briefed = true;
                        newly_used = !std::mem::replace(&mut agent.used, true);
                        agent.prompt_open = true;
                        agent.cancel_requested = false;
                    } else if let Some(state) = agent.additional_sessions.get_mut(&session) {
                        state.transcript.begin_turn(&text);
                        state.briefed = true;
                        newly_used = !std::mem::replace(&mut state.used, true);
                        state.prompt_open = true;
                        state.cancel_requested = false;
                    }
                }
                if newly_used {
                    self.save_agent_sessions();
                }
                self.editor.clear();
                // The prompt is the newest thing in the chat: show it.
                if let Some(state) = self.current.clone().and_then(|id| self.states.get_mut(&id)) {
                    state.follow = true;
                }
                self.set_status("assistant prompt sent", false);
            }
            Some(Err(error)) => {
                self.set_status(
                    format!("assistant did not accept the prompt: {error}"),
                    true,
                );
            }
            None => self.set_status("the assistant is not enabled", true),
        }
    }

    /// Cancel the active assistant turn without clearing the transcript or composer.
    pub fn cancel_agent_prompt(&mut self) {
        let Some(session) = self.active_agent_session() else {
            return;
        };
        let open = self.agent_session_prompt_open(session);
        let already_requested = self.agent.as_ref().is_some_and(|agent| {
            if session == agent.session {
                agent.cancel_requested
            } else {
                agent
                    .additional_sessions
                    .get(&session)
                    .is_some_and(|state| state.cancel_requested)
            }
        });
        if !open || already_requested {
            return;
        }
        let result = self
            .agent
            .as_mut()
            .map(|agent| agent.link.request(Outbound::Cancel { session }));
        match result {
            Some(Ok(())) => {
                if let Some(agent) = self.agent.as_mut() {
                    if session == agent.session {
                        agent.cancel_requested = true;
                    } else if let Some(state) = agent.additional_sessions.get_mut(&session) {
                        state.cancel_requested = true;
                    }
                }
                self.set_status("assistant cancellation requested", false);
            }
            Some(Err(error)) => {
                self.set_status(format!("assistant could not be cancelled: {error}"), true);
            }
            None => {}
        }
    }

    /// Move the selected permission option.
    pub(super) fn move_agent_permission_selection(&mut self, delta: isize) {
        let Overlay::AgentPermission(mut pending) = self.overlay.clone() else {
            return;
        };
        let visible = self
            .agent_permission_plan(&pending.permission)
            .options
            .len();
        pending.selected = if visible == 0 {
            None
        } else {
            let last = visible - 1;
            Some(match pending.selected.filter(|index| *index < visible) {
                Some(current) => (current as isize + delta).clamp(0, last as isize) as usize,
                None if delta < 0 => last,
                None => 0,
            })
        };
        self.overlay = Overlay::AgentPermission(pending);
    }

    /// The permission layout from the last prepared frame, or a fail-closed layout before the first frame.
    pub(super) fn agent_permission_plan(
        &self,
        permission: &crate::agent::PermissionRequest,
    ) -> crate::agent::permit::Plan {
        self.view
            .geometry
            .agent_permission_plan
            .clone()
            .unwrap_or_else(|| crate::agent::permit::plan(self.view.screen, permission))
    }

    /// Select one advertised permission option without answering yet.
    pub(super) fn select_agent_permission(&mut self, index: usize) {
        let Overlay::AgentPermission(mut pending) = self.overlay.clone() else {
            return;
        };
        let visible = self
            .agent_permission_plan(&pending.permission)
            .options
            .len();
        pending.selected = (index < visible).then_some(index);
        self.overlay = Overlay::AgentPermission(pending);
    }

    /// Invalidate the proof before a new frame or resize.
    pub(crate) fn begin_agent_permission_frame(&mut self) {
        self.presented_agent_permission = None;
        if let Overlay::AgentWrite(write) = &mut self.overlay {
            write.layout_stale = true;
        }
    }

    /// Record a successfully displayed request, including its selected option.
    pub(crate) fn agent_permission_frame_succeeded(&mut self) {
        self.presented_agent_permission =
            match (&self.overlay, &self.view.geometry.agent_permission_plan) {
                (Overlay::AgentPermission(pending), Some(plan)) => Some((
                    pending.request,
                    pending.permission.clone(),
                    pending.selected,
                    plan.clone(),
                )),
                _ => None,
            };
    }

    /// Answer the visible permission request, returning the exact advertised option id or cancellation.
    pub(super) fn answer_agent_permission(&mut self, cancel: bool) {
        self.answer_agent_permission_inner(cancel, false);
    }

    /// A click explicitly selects and confirms a visible option in one event.
    pub(super) fn answer_agent_permission_from_click(&mut self, index: usize) {
        self.select_agent_permission(index);
        self.answer_agent_permission_inner(false, true);
    }

    fn answer_agent_permission_inner(&mut self, cancel: bool, clicked_option: bool) {
        let Overlay::AgentPermission(pending) = self.overlay.clone() else {
            return;
        };
        let visible = self
            .agent_permission_plan(&pending.permission)
            .options
            .len();
        let result = if cancel {
            PermissionResult::Cancelled
        } else if let Some(option) = pending
            .selected
            .filter(|index| *index < visible)
            .and_then(|index| pending.permission.options.get(index))
        {
            let proof =
                self.presented_agent_permission
                    .as_ref()
                    .filter(|(request, permission, _, _)| {
                        *request == pending.request && permission == &pending.permission
                    });
            let selection_visible = proof.is_some_and(|(_, _, selected, plan)| {
                *selected == pending.selected
                    || (clicked_option
                        && pending
                            .selected
                            .is_some_and(|index| plan.options.get(index).is_some()))
            });
            let layout_reviewable =
                proof.is_some_and(|(_, _, _, plan)| plan.reviewable && selection_visible);
            if !pending.can_answer_selected(layout_reviewable) {
                self.set_status(
                    if option.kind == crate::agent::PermissionOptionKind::Unknown {
                        "unknown permission choice cannot be approved; reject it or press Esc to cancel"
                    } else if !pending.permission.reviewable {
                        "permission details were incomplete; reject it or press Esc to cancel"
                    } else if proof.is_none() {
                        "permission request has not been displayed yet; wait for its review screen, reject, or press Esc to cancel"
                    } else if !selection_visible {
                        "selected permission choice has not been displayed yet; wait for its review screen, reject, or press Esc to cancel"
                    } else {
                        "permission details do not fit the screen; resize it, reject, or press Esc to cancel"
                    },
                    true,
                );
                return;
            }
            PermissionResult::Selected {
                option_id: option.id.clone(),
            }
        } else {
            self.set_status(
                "choose a visible permission option, or press Esc to cancel",
                true,
            );
            return;
        };
        let queued = self.agent.as_mut().map(|agent| {
            agent.link.request(Outbound::Reply {
                request: pending.request,
                result,
            })
        });
        match queued {
            Some(Ok(())) => {
                if let Some(agent) = self.agent.as_mut()
                    && agent
                        .permissions
                        .front()
                        .is_some_and(|front| front.request == pending.request)
                {
                    agent.permissions.pop_front();
                }
                self.presented_agent_permission = None;
                self.overlay = Overlay::None;
                self.restore_agent_modal();
                self.set_status(
                    if cancel {
                        "assistant permission request cancelled"
                    } else {
                        "assistant permission response sent"
                    },
                    false,
                );
            }
            Some(Err(error)) => {
                self.set_status(
                    format!("assistant did not accept the permission response: {error}"),
                    true,
                );
            }
            None => self.set_status("the assistant is not enabled", true),
        }
    }

    fn present_next_agent_permission(&mut self) {
        self.restore_agent_modal();
    }

    #[cfg(test)]
    pub fn for_test_with_agent(
        backend: Arc<dyn Backend>,
        link: Box<dyn AgentLink>,
        launch: Launch,
        session_cwd: PathBuf,
    ) -> (Self, Fakes) {
        let (mut app, fakes) = Self::for_test(backend);
        app.set_agent_link(link, launch, session_cwd, None);
        (app, fakes)
    }

    fn with_parts(backend: Arc<dyn Backend>, workers: Workers, desktop: Desktop) -> Self {
        let (tx, rx) = channel();
        let backend_instance = NEXT_BACKEND_INSTANCE.fetch_add(1, Ordering::Relaxed);
        Self {
            workers,
            agent: None,
            agent_hidden: HashSet::new(),
            pending_agent_settings: HashMap::new(),
            write_edit: None,
            agent_settings: None,
            assistant_mcp_servers: Vec::new(),
            assistant_session_options: (None, None, None),
            assistant_live_sessions: crate::settings::DEFAULT_LIVE_SESSIONS,
            agent_wake_dwell: AGENT_WAKE_DWELL,
            agent_wake: None,
            agent_use_clock: 0,
            assistant_state: None,
            replaced_sessions: HashSet::new(),
            watches: Vec::new(),
            watch_states: HashSet::new(),
            next_watch_id: 1,
            active_agent_writes: HashMap::new(),
            uncertain_agent_writes: HashSet::new(),
            uncertain_agent_writes_saturated: false,
            backend_instance,
            clipboard: desktop.clipboard,
            opener: desktop.opener,
            image_dir: desktop.image_dir,
            downloads_dir: desktop.downloads_dir,
            home_dir: desktop.home_dir,
            #[cfg(test)]
            scratch: None,
            open_dwell: desktop.open_dwell,
            backend,
            me: None,
            me_sched: cadence::Schedule::new(),
            me_fetching: false,
            chats: ChatList::new(),
            last_input: Instant::now(),
            focused: true,
            current: None,
            selected_at: Instant::now(),
            filter: String::new(),
            filtering: false,
            unread_only: false,
            focus: Focus::Chats,
            agent_tab: FocusTab::Teams,
            states: HashMap::new(),
            read: ReadState::default(),
            boxes: HashMap::new(),
            drafts: HashMap::new(),
            editor: Editor::with_keymap(Keymap::default()),
            keymap: Keymap::default(),
            enter_sends: true,
            images: Images::default(),
            gfx: Gfx::default(),
            explicit_loads: HashSet::new(),
            remote: false,
            img_mode: ImgMode::DEFAULT,
            tx,
            rx,
            status: None,
            tick: 0,
            tick_at: Instant::now(),
            header_phase: 0,
            quit: false,
            overlay: Overlay::None,
            presented_agent_permission: None,
            cmdline: None,
            pending_g: false,
            ctrl_w: false,
            editing: None,
            replying: None,
            subject: None,
            post_asked: None,
            post_armed: None,
            posted_channels: HashSet::new(),
            edit_tokens: HashMap::new(),
            edit_seq: 0,
            pin_favorites: true,
            tab: Tab::Chats,
            teams: Teams::new(),
            team_cursor: None,
            local_n: 0,
            last_yank: None,
            message_attachments: HashMap::new(),
            sending_attachments: HashMap::new(),
            view: View::default(),
            lookups: 0,
            reactions: Reactions::new(),
            presences: Presences::new(),
            rosters: roster::Rosters::new(),
            mention: mention::MentionState::default(),
            own: Own::new(),
            editor_goal: None,
            bell: Bell::default(),
            search: search::Search::default(),
            sign_in: SignIn::Fine,
            sign_in_asked: None,
            sending: 0,
            read_only: false,
            hyperlinks: false,
            startup_notice: None,
            cache: None,
            cache_dirty: false,
            cache_last: None,
            cache_gap: cache::WRITE_GAP,
            cache_hold: None,
            account_hint: None,
            assistant_confirm: crate::settings::AssistantConfirm::Always,
        }
    }

    /// Whether the backend is renewing its sign-in by itself just now: requests wait for it, so the footer says why
    /// nothing is happening instead of leaving a quiet screen.
    pub fn renewing_sign_in(&self) -> bool {
        self.backend.renewing_sign_in()
    }

    pub fn me_id(&self) -> &str {
        match &self.me {
            Some(me) => me.id.as_str(),
            None => self.account_hint.as_deref().unwrap_or(""),
        }
    }

    // -----------------------------------------------------------------------
    // Background work
    // -----------------------------------------------------------------------

    /// Run `call` on a background worker and deliver `wrap(result)` to the event loop: polling, lookups, pictures and
    /// anything that may take long (see [`Lane`]). A panic inside `call` is contained and becomes an error result, so
    /// whatever flag marks the request as in flight is always cleared.
    fn spawn_call<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn Backend) -> Result<T, Error> + Send + 'static,
        wrap: impl FnOnce(Result<T, Error>) -> Ev + Send + 'static,
    ) {
        self.spawn_call_in(Lane::Background, call, wrap);
    }

    /// [`App::spawn_call`] for what a person has just asked for and is waiting on (a send, an edit, a reaction, a
    /// search, opening a chat): it runs on the interactive lane, so it never queues behind eight slow background calls.
    /// Only for a call that ends after about one request. Nothing that can run for minutes (signing in again in a
    /// browser) belongs here, since two of those would take the whole lane.
    fn spawn_action<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn Backend) -> Result<T, Error> + Send + 'static,
        wrap: impl FnOnce(Result<T, Error>) -> Ev + Send + 'static,
    ) {
        self.spawn_call_in(Lane::Interactive, call, wrap);
    }

    fn spawn_call_in<T: Send + 'static>(
        &self,
        lane: Lane,
        call: impl FnOnce(&dyn Backend) -> Result<T, Error> + Send + 'static,
        wrap: impl FnOnce(Result<T, Error>) -> Ev + Send + 'static,
    ) {
        let tx = self.tx.clone();
        let job: Job = Box::new(move |backend| {
            let result = catch_unwind(AssertUnwindSafe(|| call(backend))).unwrap_or(Err(
                Error::Unexpected {
                    operation: "background task",
                    detail: "panicked; this is a bug (see vtteams.log)",
                },
            ));
            // A closed channel means the UI is shutting down, so there is nobody left to tell.
            let _ = tx.send(wrap(result));
            for warning in backend.take_warnings() {
                let _ = tx.send(Ev::Warning(warning));
            }
        });
        self.run(lane, job);
    }

    /// Run something that is not a backend call (opening a browser, writing a file) off the UI thread.
    fn spawn_task(&self, task: impl FnOnce() -> Ev + Send + 'static) {
        let tx = self.tx.clone();
        let job: Job = Box::new(move |_| {
            let ev = catch_unwind(AssertUnwindSafe(task)).unwrap_or(Ev::Notice {
                text: "a background task panicked; this is a bug (see vtteams.log)".into(),
                error: true,
            });
            let _ = tx.send(ev);
        });
        self.run(Lane::Background, job);
    }

    /// Run CPU-bound work that is not a backend call (encoding a picture) off the UI thread, on a thread of its own, so
    /// that it never waits in the pool's queue behind calls that sit on the network for seconds. Where the pool runs
    /// jobs on the calling thread (tests), so does this.
    fn spawn_cpu_task(&self, task: impl FnOnce() -> Ev + Send + 'static) {
        if self.workers.is_inline() {
            return self.spawn_task(task);
        }
        let tx = self.tx.clone();
        let slot = Arc::new(Mutex::new(Some(task)));
        let taken = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("vtteams-encode".into())
            .spawn(move || {
                let task = taken.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(task) = task {
                    let ev = catch_unwind(AssertUnwindSafe(task)).unwrap_or(Ev::Notice {
                        text: "a background task panicked; this is a bug (see vtteams.log)".into(),
                        error: true,
                    });
                    let _ = tx.send(ev);
                }
            });
        if spawned.is_err() {
            // No thread to be had: the pool, then, as before.
            let task = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(task) = task {
                self.spawn_task(task);
            }
        }
    }

    fn run(&self, lane: Lane, job: Job) {
        // If no worker could be started at all, degrade to running on this thread rather than never running.
        if let Err(job) = self.workers.submit(lane, job) {
            job(self.backend.as_ref());
        }
    }

    pub fn start(&mut self) {
        self.fetch_me();
        // A list the cache has put on screen is replaced quietly: the "cached" marker says it is old.
        self.refresh_chats_as(self.chats.loaded());
    }

    /// Ask the backend who is signed in, if that is not already known. Safe to call while one is already in flight
    /// or already known; it does nothing then. Retried from [`App::on_tick`] (see [`App::me_sched`]) until it
    /// succeeds, because without it reactions, editing and mention/self checks silently do nothing.
    fn fetch_me(&mut self) {
        if self.me.is_some() || self.me_fetching {
            return;
        }
        self.me_fetching = true;
        self.me_sched.started();
        self.spawn_call(|b| b.me(), Ev::Me);
    }

    pub fn refresh_chats(&mut self) {
        self.refresh_chats_as(false);
    }

    /// Refresh the chat list; `quiet` for the scheduled refresh of a list that is already showing, which has no
    /// spinner: it would flash every few seconds for nothing anyone asked for.
    fn refresh_chats_as(&mut self, quiet: bool) {
        if !self.chats.start_refresh(quiet) {
            return;
        }
        log::debug!(
            "chat list: refresh started ({:?}, {} failure(s) in a row)",
            cadence::engagement(&self.cadence_facts()),
            self.chats.sched.fails()
        );
        self.spawn_call(|b| b.chats(), Ev::Chats);
    }

    /// Fetch history on request, or visibly refresh the newest page.
    fn load_messages(&mut self, chat_id: &str, older: bool) -> bool {
        let fetch = if older {
            Fetch::Older { automatic: false }
        } else {
            Fetch::Newest { quiet: false }
        };
        self.start_message_fetch(chat_id, fetch)
    }

    fn start_message_fetch(&mut self, chat_id: &str, fetch: Fetch) -> bool {
        // Without a sign-in nothing is asked for (see `on_tick`): every request would fail, and scrolling or
        // selecting a message can reach here directly, unlike the scheduled poll and `:refresh`, which check first.
        if !self.sign_in.is_online() {
            return false;
        }
        // Asking again does not make a service that said "wait" answer sooner; it makes it say so again. The scheduled
        // poll checks this through `Schedule::due`; scrolling back, filling up a chat and opening one come here
        // directly. Only what someone asked for is told about it.
        if let Some(left) = self.states.get(chat_id).and_then(|st| st.sched.held_for()) {
            let unasked = matches!(
                fetch,
                Fetch::Older { automatic: true } | Fetch::Newest { quiet: true }
            );
            if !unasked {
                self.set_status(
                    format!(
                        "the service asked us to wait; try again in {} s",
                        left.as_secs() + 1
                    ),
                    true,
                );
            }
            return false;
        }
        let st = self
            .states
            .entry(chat_id.to_string())
            .or_insert_with(ChatState::new);
        if !st.start_fetch(fetch) {
            return false;
        }
        let cursor = if fetch.is_older() {
            st.older.clone()
        } else {
            None
        };
        log::debug!(
            "chat {}: {} started ({} failure(s) in a row)",
            teams_client::id_tag(chat_id),
            fetch.label(),
            st.sched.fails()
        );
        let id = chat_id.to_string();
        let chat_id = id.clone();
        self.spawn_call_in(
            fetch.lane(),
            move |b| b.messages(&id, cursor.as_deref()),
            move |result| Ev::Messages {
                chat_id,
                fetch,
                result,
            },
        );
        true
    }

    /// What the polling policy needs to know right now.
    fn cadence_facts(&self) -> cadence::Facts {
        let exchange = self
            .current
            .as_ref()
            .and_then(|id| self.states.get(id))
            .and_then(|st| st.last_exchange);
        cadence::Facts {
            since_input: self.last_input.elapsed(),
            focused: self.focused,
            since_exchange: exchange.map(|t| t.elapsed()),
        }
    }

    /// Choose whether a plain Enter sends (the default) or adds a line in the standard keymap's message box.
    pub fn set_enter_sends(&mut self, sends: bool) {
        self.enter_sends = sends;
        self.editor.set_enter_sends(sends);
    }

    /// Choose how keys are read. The editor follows, so call it before the first key.
    pub fn set_keymap(&mut self, keymap: Keymap) {
        self.keymap = keymap;
        self.editor.set_keymap(keymap);
        self.ctrl_w = false;
        self.pending_g = false;
    }

    /// The terminal was brought to the front or sent behind other windows. Coming back counts as input and fetches
    /// the chat list and the open chat at once, so what happened while away is on screen as you arrive.
    pub fn set_focused(&mut self, focused: bool) {
        if focused != self.focused {
            log::debug!(
                "terminal {}",
                if focused {
                    "in front: refreshing now"
                } else {
                    "behind other windows"
                }
            );
        }
        if focused && !self.focused {
            self.last_input = Instant::now();
            self.refresh_soon();
        }
        self.focused = focused;
    }

    /// Fetch the chat list and the open chat at the next tick, whatever their intervals say.
    fn refresh_soon(&mut self) {
        self.chats.sched.refresh_soon();
        self.presences.refresh_soon();
        if let Some(st) = self.current.as_ref().and_then(|id| self.states.get_mut(id)) {
            st.sched.refresh_soon();
        }
    }

    pub fn is_busy(&self) -> bool {
        self.chats.shows_loading()
            || self.teams.shows_loading()
            || self.sending > 0
            || self.lookups > 0
            || self
                .current
                .as_ref()
                .and_then(|c| self.states.get(c))
                .is_some_and(ChatState::shows_loading)
    }

    /// Nothing in flight: all loads and image downloads have finished, and no job of either worker lane is queued or
    /// running (a call nothing else tracks, an interactive one included, would otherwise end a `--dump` early).
    pub fn settled(&self) -> bool {
        self.workers.in_flight() == 0
            && !self.is_busy()
            && !self.chats.is_fetching()
            && !self.teams.is_fetching()
            && !self.states.values().any(ChatState::is_fetching)
            && !self.images.is_busy()
            && !self.search.is_busy()
            && !self.presences.in_flight
    }

    /// A backend call ended in an error: if it means the sign-in is gone and this service can sign in again while
    /// running, say so (the banner) and stop fetching until it is done.
    fn note_sign_in_lost(&mut self, e: &Error) {
        if self.sign_in.note_lost(e, self.backend.can_sign_in_again()) {
            log::warn!("the sign-in is gone ({}); waiting for F6", e.for_log());
            self.open_sign_in_popup();
        }
    }

    /// Show the sign-in popup, unless the person is in the middle of something else in a popup. Already showing it
    /// (a retry just failed) leaves it alone rather than rearming its "ignore accidental keys" grace window right
    /// when someone reacts to the failure and presses Enter or clicks again.
    fn open_sign_in_popup(&mut self) {
        if matches!(self.overlay, Overlay::None) {
            self.overlay = Overlay::SignIn {
                since: Instant::now(),
            };
        }
    }

    /// Sign in again in the browser, without leaving the program: what is being typed stays where it is.
    pub fn sign_in_again(&mut self) {
        if !self.backend.can_sign_in_again() {
            self.set_status(
                "this service cannot sign in again from here; run `vtteams logout`, then start vtteams",
                true,
            );
            return;
        }
        // Nothing is wrong as far as vtteams knows: opening a browser window on a working session is almost always an
        // accidental key, so ask once. Pressing it again within the window means it.
        if self.sign_in.is_online() {
            let confirmed = self
                .sign_in_asked
                .take()
                .is_some_and(|at| at.elapsed() < SIGN_IN_CONFIRM_WINDOW);
            if !confirmed {
                self.sign_in_asked = Some(Instant::now());
                self.set_status(
                    "you are signed in; press F6 again to sign in anyway (a browser window opens)",
                    false,
                );
                return;
            }
        }
        if !self.sign_in.begin() {
            self.set_status("the sign-in is waiting in your browser", false);
            return;
        }
        // Background, never the interactive lane: this waits for a person in a browser for up to half an hour.
        self.spawn_call(|b| b.sign_in_again(), Ev::SignedIn);
    }

    pub fn set_status(&mut self, msg: impl Into<String>, err: bool) {
        self.status = Some((msg.into(), Instant::now(), err));
    }

    /// Keep a startup warning visible instead of allowing an assistant event to replace it.
    pub fn set_startup_notice(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        let normalized: String = msg
            .chars()
            .take(512)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let normalized = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
        self.startup_notice = Some(normalized);
    }

    pub(crate) fn startup_notice(&self) -> Option<&str> {
        self.startup_notice.as_deref()
    }

    /// Move the header's gradient on, as often as `HEADER_EVERY` ticks allow, while someone can see it: the terminal in
    /// front (a terminal that never says it is behind other windows counts as in front) and the person not away. While
    /// nobody can the gradient stands still, so an idle app that is not looked at sends the terminal nothing.
    pub(crate) fn animate(&mut self) {
        let seen = self.focused && !cadence::is_away(&self.cadence_facts());
        if seen {
            self.header_phase = self.tick / HEADER_EVERY * HEADER_EVERY;
        }
    }

    /// Say when a key was last pressed, to put the person at the keyboard or far from it.
    #[cfg(test)]
    pub fn set_last_input(&mut self, at: Instant) {
        self.last_input = at;
    }

    pub fn on_tick(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.tick_at) >= TICK_EVERY {
            self.tick = self.tick.wrapping_add(1);
            self.tick_at = now;
        }
        self.animate();
        while let Ok(ev) = self.rx.try_recv() {
            self.on_event(ev);
        }
        let agent_events = self
            .agent
            .as_mut()
            .map_or_else(Vec::new, |agent| agent.link.poll(32));
        for event in agent_events {
            self.on_event(Ev::Agent(event));
        }
        self.wake_agent_after_dwell();
        let mcp_requests = self.agent.as_mut().map_or_else(Vec::new, |agent| {
            let mut requests = Vec::new();
            while let Ok(request) = agent.mcp_requests.try_recv() {
                requests.push(request);
            }
            requests
        });
        for request in mcp_requests {
            self.on_mcp_request(request);
        }
        // A hint from a backend's own push channel, if it has one (Trouter, for Teams web): make the one resource
        // it is about due soon, so the existing poll-and-merge path picks it up sooner rather than waiting out
        // its normal interval. Not a second way to apply an update -- an empty result either way is business as
        // usual for a purely poll-based backend.
        for hint in self.backend.poll_pushes() {
            match hint {
                // The open chat polls itself, so waking its schedule is enough. Any other chat -- one never opened this
                // session, or one visited earlier whose state is kept but is no longer polled -- has nothing of its
                // own to wake, so its preview, unread mark and place in the list are refreshed instead.
                //
                // A hint only brings a read forward, and never closer to the last one than its floor: they can come
                // in a stream (a burst of events when the connection opens, the backend's own work on titles), and a
                // read for each would be a request for each.
                PushHint::Chat(id) => {
                    if let Some(st) = self.states.get_mut(&id) {
                        st.sched.hint(cadence::HINT_FLOOR_MESSAGES);
                    }
                    if self.current.as_deref() != Some(id.as_str()) {
                        self.chats.sched.hint(cadence::HINT_FLOOR_CHATS);
                    }
                }
                // The backend's own work made a better title possible: only the list has anything new.
                PushHint::Titles => self.chats.sched.hint(cadence::HINT_FLOOR_CHATS),
                // `PushHint::Unknown`, and anything a later library version adds: refresh broadly rather than
                // risk silently ignoring a hint `PushHint` is `#[non_exhaustive]` for exactly this reason.
                _ => {
                    self.chats.sched.hint(cadence::HINT_FLOOR_CHATS);
                    self.presences.hint(cadence::HINT_FLOOR_PRESENCE);
                    if let Some(st) = self.current.as_ref().and_then(|id| self.states.get_mut(id)) {
                        st.sched.hint(cadence::HINT_FLOOR_MESSAGES);
                    }
                }
            }
        }
        if self
            .status
            .as_ref()
            .is_some_and(|(_, t, err)| t.elapsed() > Duration::from_secs(if *err { 12 } else { 4 }))
        {
            self.status = None;
        }
        let facts = self.cadence_facts();
        // Without a sign-in nothing is asked for: every request would fail, and the person is told what to do.
        let online = self.sign_in.is_online();
        if online && self.me.is_none() && !self.me_fetching && self.me_sched.due(ME_RETRY) {
            self.fetch_me();
        }
        // Also before the first list has arrived: a first load that failed is tried again on the schedule.
        if online
            && !self.chats.is_fetching()
            && self.chats.sched.due(cadence::chats_refresh(&facts))
        {
            self.refresh_chats_as(self.chats.loaded());
        }
        if online {
            self.refresh_presence(&facts);
            self.refresh_roster();
            self.report_activity_if_due(&facts);
            self.refresh_teams_if_due();
        }
        self.save_cache_if_due();
        // What the chat list said about channels costs no request, so it is merged over the teams list on every tick.
        self.merge_channel_activity();
        if let Some(id) = self.current.clone() {
            // A search hit being reached by fetching older pages carries on when the request slot is free.
            self.drive_seek(&id, false);
            self.keep_search_rows_current();
            let (loaded, loading, scheduled, failed) = match self.states.get(&id) {
                Some(s) => (
                    s.loaded,
                    s.is_fetching(),
                    s.sched.due(cadence::messages_poll(&facts)),
                    s.sched.fails() > 0,
                ),
                None => (false, false, false, false),
            };
            // The first attempt waits for the selection to settle; every later one, including a retry after a failed
            // first load, is fetched when the chat's schedule says (see `Schedule`).
            let due = if loaded || failed {
                scheduled
            } else {
                self.selected_at.elapsed() >= self.open_dwell
            };
            if due && !loading && online {
                self.start_message_fetch(&id, Fetch::Newest { quiet: loaded });
            }
            // Messages that arrive while the terminal is in the background are not read yet.
            if loaded && self.focused && online && !self.assistant_tab_active() {
                self.mark_current_read();
                self.mark_current_read_on_the_service(&facts);
            }
        }
        if online {
            // A conversation an agent is watching is read on its own schedule, open or not, busy or away.
            for id in self.watched_conversations() {
                let due = self
                    .states
                    .get(&id)
                    .is_none_or(|state| !state.is_fetching() && state.sched.due(WATCH_POLL));
                if due {
                    log::debug!(
                        "assistant: reading {}, watched by {} call(s)",
                        teams_client::id_tag(&id),
                        self.watches
                            .iter()
                            .filter(|watch| watch.request.conversation == id)
                            .count()
                    );
                    self.start_message_fetch(&id, Fetch::Newest { quiet: true });
                }
            }
        }
        self.service_watches();
        if online {
            for id in self.bound_agent_conversations() {
                if self.current.as_deref() == Some(id.as_str()) {
                    continue;
                }
                let every = cadence::background_chat_poll(&facts, self.list_has_news_for(&id));
                let due = self
                    .states
                    .get(&id)
                    .is_none_or(|state| !state.is_fetching() && state.sched.due(every));
                if due {
                    self.start_message_fetch(&id, Fetch::Newest { quiet: true });
                }
            }
        }
        if online {
            while let Some(url) = self.images.next_download() {
                let wanted = url.clone();
                let is_explicit = self.explicit_loads.contains(&url);
                // A picture someone asked to load (Ctrl-L / L) is waited on; one fetched because it scrolled into
                // view is not.
                self.spawn_call_in(
                    if is_explicit {
                        Lane::Interactive
                    } else {
                        Lane::Background
                    },
                    move |b| {
                        if is_explicit {
                            b.image_from_outside(&wanted)
                        } else {
                            b.image(&wanted)
                        }
                    },
                    move |result| Ev::Image { url, result },
                );
            }
        }
        self.dispatch_encodes();
    }

    /// Tell the service that the open chat is read up to its newest message, once per message, while the person is
    /// actually here (the terminal is in front and they have used it within the last half hour). Their other apps
    /// then stop showing the chat as unread.
    fn mark_current_read_on_the_service(&mut self, facts: &cadence::Facts) {
        // Messages arriving in the open chat keep it a "conversation", which would hide that nobody has touched the
        // keyboard for hours: marking read tells every other device the messages were seen, so only input counts.
        if self.read_only || !self.backend.marks_read() || cadence::is_away(facts) {
            return;
        }
        let Some(chat_id) = self.current.clone() else {
            return;
        };
        let Some(newest) = self.states.get(&chat_id).and_then(|st| {
            st.messages()
                .iter()
                .rev()
                .find(|m| m.delivery == Delivery::Sent && !m.id.starts_with("local-"))
        }) else {
            return;
        };
        let (message_id, arrived) = (newest.id.clone(), newest.created);
        // A channel has no read marker to compare with: when the service does not call it unread, it has read it up to
        // its newest message already.
        let server_read = match self.teams.channel(&chat_id) {
            Some((_, ch)) => ch.last.as_ref().map(|p| p.created).filter(|_| !ch.unread),
            None => self
                .chats
                .items()
                .iter()
                .find(|c| c.id == chat_id)
                .and_then(|c| c.last_read),
        };
        if !self
            .read
            .begin_service_mark(&chat_id, arrived, server_read, Instant::now())
        {
            return;
        }
        log::debug!(
            "chat {}: marking read up to a message",
            teams_client::id_tag(&chat_id)
        );
        let chat = chat_id.clone();
        self.spawn_call(
            move |b| b.mark_read(&chat, &message_id, arrived),
            move |result| Ev::MarkedRead { chat_id, result },
        );
    }

    fn mark_current_read(&mut self) {
        let Some(id) = self.current.clone() else {
            return;
        };
        if self.current_channel().is_some() {
            self.mark_current_channel_read();
            return;
        }
        if let Some(created) = self
            .chats
            .items()
            .iter()
            .find(|c| c.id == id)
            .and_then(|c| c.preview.as_ref())
            .map(|p| p.created)
        {
            self.read.mark_local(id, created);
        }
    }

    fn on_event(&mut self, ev: Ev) {
        if let Some(e) = ev.sign_in_error() {
            self.note_sign_in_lost(e);
        }
        match ev {
            Ev::SignedIn(result) => match result {
                Ok(()) => {
                    log::info!("signed in again");
                    self.sign_in.succeed();
                    self.forget_reported_activity();
                    // Pictures that failed while the sign-in was lost (or on a permission it has now) get another go.
                    self.images.retry_failed();
                    if matches!(self.overlay, Overlay::SignIn { .. }) {
                        self.overlay = Overlay::None;
                    }
                    // Everything waited for the sign-in; fetch it all now.
                    self.chats.sched.refresh_soon();
                    self.teams.sched.refresh_soon();
                    for st in self.states.values_mut() {
                        st.sched.refresh_soon();
                    }
                    self.fetch_me();
                    self.set_status("signed in again", false);
                }
                Err(e) => {
                    log::warn!("signing in again failed: {}", e.for_log());
                    self.sign_in.fail(&e);
                    self.open_sign_in_popup();
                }
            },
            Ev::Me(r) => {
                self.me_fetching = false;
                match r {
                    Ok(me) => {
                        self.me = Some(me);
                        self.me_sched.succeeded();
                    }
                    Err(e) => {
                        self.me_sched.failed(throttle_hold(&e));
                        self.set_status(format!("profile: {}", describe_running(&e)), true);
                    }
                }
            }
            Ev::Chats(r) => {
                match r {
                    Ok(chats) => {
                        log::debug!(
                            "chat list: {} chat(s) in {} ms",
                            chats.len(),
                            self.chats.sched.since_last().as_millis()
                        );
                        self.chats.receive(chats);
                        self.mark_cache_dirty();
                        self.bell_for_list();
                        // An open channel is not in the chat list and is not gone because of that.
                        let current_gone = self.current.is_some()
                            && self.current_channel().is_none()
                            && !self
                                .chats
                                .items()
                                .iter()
                                .any(|c| Some(&c.id) == self.current.as_ref());
                        // A chat dropping out of a refreshed list (the `max_chats` cap, or it was left or hidden
                        // elsewhere) must not silently pull someone away, mid-draft, into sending the wrong chat:
                        // a scheduled refresh runs every 20-180 s even while nobody asked for one. Move on only when
                        // there is nothing of theirs that a silent switch could lose.
                        let move_on = self.current.is_none()
                            || (current_gone
                                && if self.assistant_tab_active() {
                                    self.current
                                        .as_ref()
                                        .and_then(|id| self.boxes.get(id))
                                        .is_none_or(|state| {
                                            state.text.trim().is_empty()
                                                && state.editing.is_none()
                                                && state.replying.is_none()
                                                && state.subject.is_none()
                                        })
                                } else {
                                    self.editor.is_empty() && self.focus != Focus::Editor
                                });
                        if move_on {
                            // The conversation with the latest activity, not the top of the list: that may be a
                            // favourite from long ago.
                            let newest = self
                                .visible_chats()
                                .into_iter()
                                .max_by_key(|&i| self.chats.items()[i].updated)
                                .map(|i| self.chats.items()[i].id.clone());
                            if let Some(id) = newest {
                                self.select_chat(&id);
                            }
                        }
                    }
                    Err(e) => {
                        let hold = throttle_hold(&e);
                        log::warn!(
                            "chat list: refresh failed after {} ms ({} in a row){}: {}",
                            self.chats.sched.since_last().as_millis(),
                            self.chats.sched.fails() + 1,
                            hold.map_or_else(String::new, |h| format!(
                                ", throttled for {} s",
                                h.as_secs()
                            )),
                            e.for_log()
                        );
                        self.chats.fail(&e);
                        let text = describe_running(&e);
                        if self.chats.loaded() {
                            // The list is on screen already, so the failure would otherwise go unseen.
                            self.set_status(format!("cannot refresh chats: {text}"), true);
                        }
                    }
                }
            }
            Ev::Teams(result) => self.on_teams(result),
            Ev::People { query, result } => {
                self.lookups = self.lookups.saturating_sub(1);
                match result {
                    Err(e) => {
                        self.set_status(format!("search failed: {}", describe_side(&e)), true)
                    }
                    Ok(people) if people.is_empty() => {
                        self.set_status(format!("no one found for '{query}'"), true)
                    }
                    Ok(mut people) if people.len() == 1 => self.open_contact(people.remove(0)),
                    Ok(mut people) => {
                        // The picker draws nine, jumps with 1-9; the rest would be selectable but never seen.
                        people.truncate(MAX_PEOPLE_SHOWN);
                        self.status = None;
                        self.overlay = Overlay::People { people, sel: 0 };
                        // How available they are is part of choosing: asked for at once, not at the next round.
                        self.presences.refresh_soon();
                    }
                }
            }
            Ev::Opened(result) => {
                self.lookups = self.lookups.saturating_sub(1);
                match result {
                    Ok(chat) => self.show_chat(chat),
                    Err(e) => {
                        self.set_status(format!("cannot open chat: {}", describe_running(&e)), true)
                    }
                }
            }
            Ev::Messages {
                chat_id,
                fetch,
                result,
            } => self.on_messages(chat_id, fetch, result),
            Ev::Sent {
                chat_id,
                local_id,
                result,
            } => {
                self.sending = self.sending.saturating_sub(1);
                let me_id = self.me_id().to_string();
                let assistant_active = self.assistant_tab_active();
                let assistant_available = self.assistant_available();
                let teams_active_for_chat =
                    !assistant_active && self.current.as_deref() == Some(chat_id.as_str());
                // A refusal restores text only if the originating Teams box has not been reused meanwhile.
                let editor_available = if assistant_available {
                    let active_box_available = teams_active_for_chat
                        && self.editor.is_empty()
                        && self.editing.is_none()
                        && self.replying.is_none();
                    let parked_box_available = self.boxes.get(&chat_id).is_none_or(|state| {
                        state.text.is_empty() && state.editing.is_none() && state.replying.is_none()
                    });
                    if teams_active_for_chat {
                        active_box_available
                    } else {
                        parked_box_available
                    }
                } else {
                    self.current.as_deref() == Some(chat_id.as_str())
                        && !assistant_active
                        && self.editor.is_empty()
                        && self.editing.is_none()
                        && self.replying.is_none()
                };
                // The pictures the message carried: they come back with its text, or not at all.
                let pictures = self
                    .sending_attachments
                    .remove(&local_id)
                    .unwrap_or_default();
                let Some(st) = self.states.get_mut(&chat_id) else {
                    return;
                };
                match result {
                    Ok(sent) => {
                        st.confirm_send(&local_id, sent.clone(), &me_id);
                        self.chats.record_sent(&chat_id, &sent);
                    }
                    Err(e) => {
                        // A refusal means nothing was sent. A dropped connection or an unreadable answer means the
                        // message may have been delivered, so it must not be offered for an easy resend.
                        let unconfirmed = e.delivery_unknown();
                        let reason = describe_running(&e);
                        let subject = st.take_pending_subject(&local_id);
                        let restored = if let Some((md, reply_to)) =
                            st.fail_send(&local_id, &reason, unconfirmed, editor_available)
                        {
                            Some((md, reply_to, subject))
                        } else {
                            None
                        };
                        if let Some((md, reply_to, subject)) = restored {
                            if assistant_available && !teams_active_for_chat {
                                let state = self.boxes.entry(chat_id.clone()).or_default();
                                state.text = md;
                                state.replying = reply_to.map(|target| Replying { target });
                                if state.subject.is_none() {
                                    state.subject = subject;
                                }
                            } else {
                                self.editor.set_text(&md);
                                self.replying = reply_to.map(|target| Replying { target });
                                // A title typed meanwhile is the newer one.
                                if self.subject.is_none() {
                                    self.subject = subject;
                                }
                            }
                            self.restore_message_attachments(&chat_id, pictures);
                        }

                        let what = if unconfirmed {
                            "send not confirmed"
                        } else {
                            "send failed"
                        };
                        self.set_status(format!("{what}: {reason}"), true);
                    }
                }
            }
            // The backend has logged the warning itself; this puts it in front of the user.
            Ev::Edited {
                chat_id,
                message_id,
                html,
                token,
                result,
            } => self.on_edited(chat_id, message_id, html, token, result),
            Ev::Favorited {
                chat_id,
                on,
                previous,
                result,
            } => self.on_favorited(&chat_id, on, previous, result),
            Ev::Searched {
                chat,
                scope,
                query,
                from,
                seq,
                result,
            } => self.on_searched(&chat, scope, &query, from, seq, result),
            Ev::Presence { asked, result } => self.on_presence(&asked, result),
            Ev::Roster { chat_id, result } => self.on_roster(chat_id, result),
            Ev::Reported { active, result } => self.on_reported(active, result),
            Ev::StatusSet { choice, result } => self.on_status_set(choice, result),
            Ev::Warning(e) => self.set_status(describe_side(&e), true),
            Ev::Notice { text, error } => self.set_status(text, error),
            Ev::DownloadOutside { row, intent } => self.on_download_outside(row, intent),
            Ev::CacheWritten(result) => match result {
                Ok(bytes) => log::debug!("start-up cache: written ({bytes} bytes)"),
                Err(why) => log::warn!("start-up cache: not written: {why}"),
            },
            Ev::Agent(event) => self.on_agent_event(event),
            Ev::AgentTool {
                session,
                result,
                response,
            } => self.on_agent_tool(session, result, response),
            Ev::AgentWriteFinished {
                session,
                id,
                action,
                conversation,
                fingerprints,
                result,
                response,
                edited,
            } => self.on_agent_write_finished(agent_write::FinishedAgentWrite {
                session,
                id,
                action,
                conversation,
                fingerprints,
                result,
                response,
                edited,
            }),
            Ev::AgentReactionCatalog {
                session,
                name,
                arguments,
                response,
                result,
            } => self.on_agent_reaction_catalog(session, name, arguments, response, result),
            Ev::MarkedRead { chat_id, result } => {
                if let Err(e) = result {
                    // Not worth interrupting anyone for; the chat is tried again after a pause.
                    log::warn!(
                        "chat {}: could not mark it read: {}",
                        teams_client::id_tag(&chat_id),
                        e.for_log()
                    );
                    self.read.fail_service_mark(&chat_id, &e, Instant::now());
                }
            }
            Ev::ReactionEmoji(result) => match result {
                Ok(offered) => {
                    self.reactions.receive_catalog(offered);
                }
                Err(e) => {
                    log::warn!("reaction list unavailable: {}", e.for_log());
                    if self.reactions.fail_catalog() {
                        self.set_status(
                            format!(
                                "only the classic reactions are offered: {}",
                                describe_side(&e)
                            ),
                            true,
                        );
                    }
                }
            },
            Ev::Reacted {
                chat_id,
                message_id,
                emoji,
                on,
                result,
            } => {
                self.reactions.complete(&chat_id, &message_id);
                match result {
                    Ok(()) => self.set_status(
                        format!("{} {emoji}", if on { "reacted" } else { "took back" }),
                        false,
                    ),
                    Err(e) => {
                        log::warn!("reaction failed: {}", e.for_log());
                        self.apply_reaction(&chat_id, &message_id, &emoji, !on);
                        self.set_status(format!("reaction failed: {}", describe_side(&e)), true);
                    }
                }
                if let Some(st) = self.states.get_mut(&chat_id) {
                    st.sched.refresh_soon();
                }
            }
            Ev::Image { url, result } => {
                let state = match result {
                    Ok(img) => {
                        log::debug!("image ready: {}x{}", img.width(), img.height());
                        ImgState::Ready(Arc::new(img))
                    }
                    Err(Error::UnverifiedContent {
                        url: unverified_url,
                        ..
                    }) => {
                        log::debug!(
                            "image not loaded: from outside organisation: {}",
                            teams_client::id_tag(&unverified_url)
                        );
                        ImgState::Unverified(unverified_url)
                    }
                    Err(e) => {
                        log::warn!("image failed: {}", e.for_log());
                        ImgState::Failed(describe_side(&e).chars().take(60).collect())
                    }
                };
                self.forget_encodings(&url);
                if matches!(state, ImgState::Ready(_)) {
                    self.note_decoded(&url);
                }
                self.images.complete(&url, state);
            }
            Ev::Encoded {
                key,
                generation,
                result,
            } => self.on_encoded(key, generation, result),
        }
    }

    fn on_agent_event(&mut self, event: AgentInbound) {
        match event {
            AgentInbound::Initialized(info) => {
                if let Some(agent) = self.agent.as_mut() {
                    agent.takes_pictures = info.images;
                    agent.closes_sessions = info.closes_sessions;
                }
                self.set_status(
                    format!(
                        "assistant connected{}",
                        info.name.map_or_else(String::new, |name| {
                            format!(": {}", teams_client::clean(&name))
                        })
                    ),
                    false,
                );
            }
            AgentInbound::SessionOpened {
                local_id,
                remote_id,
            } => {
                let mcp_setup_error = self
                    .agent
                    .as_ref()
                    .filter(|agent| agent.session == local_id)
                    .and_then(|agent| agent.mcp_setup_error.clone());
                let Some(slots) = self.agent_slots(local_id) else {
                    return;
                };
                // A restored session comes back under the id it was asked for. Another id means the agent gave a new
                // session instead, which has not had the briefing and has nothing to show.
                let was_restoring = *slots.restoring;
                let restored =
                    was_restoring && slots.remote_id.as_deref() == Some(remote_id.as_str());
                if was_restoring {
                    slots.transcript.finish_replay();
                    *slots.restoring = false;
                }
                if was_restoring && !restored {
                    *slots.transcript = Transcript::default();
                }
                *slots.remote_id = Some(remote_id);
                *slots.briefed = restored;
                if was_restoring {
                    // What came back had been said; what replaced it has not.
                    *slots.used = restored;
                }
                *slots.ready = true;
                if let Some(agent) = self.agent.as_mut() {
                    // The replay has made the turns again, so what stood in for them is not needed.
                    if let Some(state) = agent.additional_sessions.get_mut(&local_id) {
                        state.shadow = None;
                    }
                    if restored {
                        agent.restored_sessions.insert(local_id);
                    } else {
                        agent.restored_sessions.remove(&local_id);
                    }
                }
                self.save_agent_sessions();
                // Either the agent gave a different session for the id (it cannot load), or it refused the load and
                // this is the replacement: in both the person is told, because the screen is empty.
                let replaced =
                    self.replaced_sessions.remove(&local_id) || (was_restoring && !restored);
                if let Some(error) = mcp_setup_error {
                    self.set_status(error, true);
                } else if replaced {
                    self.set_status(
                        "the earlier assistant session could not be loaded; this one is new",
                        true,
                    );
                } else if restored {
                    self.set_status("assistant session restored", false);
                } else {
                    self.set_status("assistant session ready", false);
                }
            }
            AgentInbound::SessionMode { session, mode } => {
                if let Some(agent) = self.agent.as_mut() {
                    agent
                        .modes
                        .insert(session, crate::agent::mode::id_of(&mode).to_owned());
                }
            }
            AgentInbound::SessionConfig {
                session,
                model,
                effort,
                mode,
            } => {
                // Every session has a mode of its own, and the title says which.
                if let Some((agent, current)) = self.agent.as_mut().zip(mode.current.as_deref()) {
                    agent
                        .modes
                        .insert(session, crate::agent::mode::id_of(current).to_owned());
                }
                // Only the main session: it has the profile's settings and nothing chosen for one chat.
                if let Some(agent) = self.agent.as_mut().filter(|a| a.session == session) {
                    agent.reported = agent_settings::Reported {
                        model,
                        effort,
                        mode,
                    };
                }
            }
            AgentInbound::LoadFailed { local_id } => {
                // The agent no longer has the session, or would not load it: start a new one in its place.
                self.stop_restoring(local_id);
                if let Some(state) = self
                    .agent
                    .as_mut()
                    .and_then(|agent| agent.additional_sessions.get_mut(&local_id))
                {
                    // What it said before is gone with the session, and the person is told so below.
                    state.shadow = None;
                }
                self.replaced_sessions.insert(local_id);
                if let Some(slots) = self.agent_slots(local_id) {
                    *slots.remote_id = None;
                    *slots.used = false;
                }
                self.set_status(
                    "the earlier assistant session could not be loaded; starting a new one",
                    true,
                );
                if let Err(error) = self.request_agent_session(local_id, None) {
                    self.set_status(format!("assistant session did not open: {error}"), true);
                }
            }
            AgentInbound::Update { session, update } if self.agent_session_restoring(session) => {
                // The agent is replaying what was said before: rebuild the transcript from it.
                if let Some(slots) = self.agent_slots(session) {
                    slots.transcript.replay(update);
                }
            }
            AgentInbound::Update { session, update } => {
                if let Some(agent) = self.agent.as_mut() {
                    // The agent's own tools run where vtteams cannot see them. It can only note that a call of some
                    // kind was announced; what the call read stays unknown.
                    if let SessionUpdate::ToolCall {
                        id,
                        kind: Some(kind),
                        announced: true,
                        ..
                    } = &update
                    {
                        agent.reads.entry(session).or_default().own_call(id, *kind);
                    }
                    if session == agent.session && agent.prompt_open {
                        agent.transcript.append(update);
                    } else if let Some(state) = agent.additional_sessions.get_mut(&session)
                        && state.prompt_open
                    {
                        state.transcript.append(update);
                    }
                }
            }
            AgentInbound::NeedsReply {
                session,
                request,
                permission,
            } => {
                let queued = if let Some(agent) = self.agent.as_mut()
                    && (agent.session == session
                        || agent.additional_sessions.contains_key(&session))
                {
                    let pending = PendingPermission::new(session, request, permission);
                    agent.permissions.push_back(pending);
                    true
                } else {
                    false
                };
                if queued {
                    self.present_next_agent_permission();
                    self.set_status("assistant is waiting for permission", false);
                }
            }
            AgentInbound::PromptFinished { session, stop } => {
                // A turn that is over is not waiting for anything, whatever its tool call was told.
                self.end_watches(Some(session), "the assistant's turn ended");
                if let Some(agent) = self.agent.as_mut() {
                    agent.watching_turns.remove(&session);
                }
                if stop == PromptStop::Cancelled {
                    self.cancel_agent_writes(
                        session,
                        "assistant turn cancelled before dispatch; no Teams write was sent",
                    );
                }
                if let Some(agent) = self.agent.as_mut()
                    && agent.session == session
                {
                    agent.transcript.finish_turn(stop);
                    agent.prompt_open = false;
                    agent.cancel_requested = false;
                } else if let Some(state) = self
                    .agent
                    .as_mut()
                    .and_then(|agent| agent.additional_sessions.get_mut(&session))
                {
                    state.transcript.finish_turn(stop);
                    state.prompt_open = false;
                    state.cancel_requested = false;
                }
                let status = match stop {
                    PromptStop::EndTurn => "assistant turn finished",
                    PromptStop::MaxTokens => "assistant turn reached its token limit",
                    PromptStop::MaxTurnRequests => "assistant turn reached its request limit",
                    PromptStop::Refusal => "assistant declined the prompt",
                    PromptStop::Cancelled => "assistant turn cancelled",
                    PromptStop::Unknown => "assistant turn ended",
                };
                self.set_status(
                    status,
                    matches!(stop, PromptStop::Refusal | PromptStop::Unknown),
                );
            }
            AgentInbound::Notice { session, title } => {
                if session.is_none_or(|session| {
                    self.agent.as_ref().is_some_and(|agent| {
                        agent.session == session || agent.additional_sessions.contains_key(&session)
                    })
                }) {
                    self.set_status(teams_client::clean(&title), true);
                }
            }
            AgentInbound::Failed(error) => {
                log::warn!("assistant link failed: {}", error.for_log());
                self.set_status(format!("assistant: {error}"), true);
            }
            AgentInbound::Exited { code } => {
                let sessions = self.agent.as_ref().map(|agent| {
                    std::iter::once(agent.session)
                        .chain(agent.session_order.iter().copied())
                        .collect::<Vec<_>>()
                });
                if let Some(sessions) = sessions {
                    for session in sessions {
                        self.cancel_agent_writes(
                            session,
                            "assistant session ended before dispatch; no Teams write was sent",
                        );
                    }
                }
                if let Some(agent) = self.agent.as_mut() {
                    agent.dead = true;
                    agent.ready = false;
                    agent.prompt_open = false;
                    agent.cancel_requested = false;
                    agent.permissions.clear();
                    if let Some(mut endpoint) = agent.mcp_endpoint.take() {
                        endpoint.shutdown();
                    }
                    for state in agent.additional_sessions.values_mut() {
                        state.dead = true;
                        state.ready = false;
                        state.prompt_open = false;
                        state.cancel_requested = false;
                    }
                    agent.additional_mcp_endpoints.clear();
                }
                if matches!(self.overlay, Overlay::AgentPermission(_)) {
                    self.overlay = Overlay::None;
                }
                let failed = code != Some(0);
                log::info!("assistant: exited (code {code:?})");
                self.end_watches(None, "the assistant exited");
                let status = code.map_or_else(
                    || "assistant exited".to_owned(),
                    |code| format!("assistant exited (code {code})"),
                );
                self.set_status(status, failed);
            }
        }
    }

    /// Take a `teams_wait_for_messages` call. It is not answered here: the request stays open and `service_watches`
    /// answers it when another person posts in the conversation, or when the time is up.
    fn start_watch(
        &mut self,
        session: SessionId,
        arguments: &Value,
        response: SyncSender<McpResponse>,
    ) {
        let refuse = |response: SyncSender<McpResponse>, why: &str| {
            log::info!("assistant: session {session:?} watch refused: {why}");
            send_tool_response(response, ToolResult::error(why));
        };
        if !self.agent_session_ready(session) {
            refuse(response, "assistant ACP session is not ready");
            return;
        }
        // Marked even if the call is refused below: the agent is following a standing request either way.
        if let Some(agent) = self.agent.as_mut() {
            agent.watching_turns.insert(session);
        }
        if !self.sign_in.is_online() {
            refuse(response, "Teams is signed out; wait for sign-in to recover");
            return;
        }
        let request = match tools::parse_watch(arguments) {
            Ok(request) => request,
            Err(error) => {
                // The refusal texts are fixed wording about the arguments, never the arguments themselves.
                log::info!(
                    "assistant: session {session:?} watch refused: {}",
                    error.text
                );
                send_tool_response(response, error);
                return;
            }
        };
        if self.watches.len() >= MAX_WATCHES {
            refuse(
                response,
                "too many watches are waiting; let one finish first",
            );
            return;
        }
        let id = self.next_watch_id;
        self.next_watch_id = self.next_watch_id.saturating_add(1);
        let loaded = self
            .states
            .get(&request.conversation)
            .filter(|state| state.loaded)
            .map(|state| state.messages().len());
        log::info!(
            "assistant: session {session:?} watch #{id} on {} started: up to {} s, {}, own messages {}, \
             conversation {}, {} watch(es) waiting",
            teams_client::id_tag(&request.conversation),
            request.timeout.as_secs(),
            if request.since_ms.is_some() {
                "continuing from a cursor"
            } else {
                "from now on"
            },
            if request.include_own {
                "counted"
            } else {
                "ignored"
            },
            loaded.map_or_else(
                || "not loaded yet".to_owned(),
                |count| format!("loaded ({count} message(s))")
            ),
            self.watches.len() + 1
        );
        // Read it now, whoever is looking: a watch on a conversation nobody has open still has to be fed.
        if !self.states.contains_key(&request.conversation) {
            self.states
                .insert(request.conversation.clone(), ChatState::new());
            self.watch_states.insert(request.conversation.clone());
        }
        if let Some(state) = self.states.get_mut(&request.conversation) {
            state.sched.refresh_soon();
        }
        self.watches.push(Watch {
            id,
            session,
            since_ms: request.since_ms,
            request,
            last_beat: Instant::now(),
            started: Instant::now(),
            response,
        });
    }

    /// Answer the watches that have something to say, or have run out of time. Called on every tick; nothing is done
    /// while none is waiting.
    fn service_watches(&mut self) {
        if self.watches.is_empty() {
            return;
        }
        let online = self.sign_in.is_online();
        let me = self.me_id().to_owned();
        let now = Instant::now();
        let mut waiting = Vec::new();
        for mut watch in std::mem::take(&mut self.watches) {
            // Whoever asked has gone: the answer cannot be taken, but the request is still closed properly.
            if self.agent_session_dead(watch.session) {
                finish_watch(
                    watch,
                    ToolResult::error("the assistant session has ended"),
                    "the agent session is gone",
                );
                continue;
            }
            if !online {
                finish_watch(
                    watch,
                    ToolResult::error("Teams is signed out; wait for sign-in to recover"),
                    "Teams is signed out",
                );
                continue;
            }
            let timed_out = now >= watch.started + watch.request.timeout;
            let state = self.states.get(&watch.request.conversation);
            let messages = state.filter(|state| state.loaded).map(ChatState::messages);
            let Some(messages) = messages else {
                // Nothing to compare with yet. A conversation that never loads is reported, not read as silence: a
                // cursor made from nothing would hand the whole history over as new.
                if timed_out {
                    finish_watch(
                        watch,
                        ToolResult::error("the conversation could not be read; try again"),
                        "the conversation never loaded",
                    );
                } else {
                    Self::beat(
                        &mut watch,
                        now,
                        None,
                        state.map(|state| state.sched.since_last()),
                    );
                    waiting.push(watch);
                }
                continue;
            };
            let newest = tools::newest_created_ms(messages);
            if watch.since_ms.is_none() {
                log::debug!(
                    "assistant: watch #{} baseline set from {} loaded message(s), {} ms after the call",
                    watch.id,
                    messages.len(),
                    watch.started.elapsed().as_millis()
                );
            }
            let since = *watch.since_ms.get_or_insert(newest.unwrap_or(0));
            let new = tools::new_messages(messages, since, &me, watch.request.include_own);
            if new.is_empty() && !timed_out {
                Self::beat(
                    &mut watch,
                    now,
                    Some(messages.len()),
                    state.map(|state| state.sched.since_last()),
                );
                waiting.push(watch);
                continue;
            }
            let result = tools::watch_result(
                &watch.request.conversation,
                &new,
                since,
                newest.unwrap_or(since),
                watch.started.elapsed(),
            );
            let more = result.structured["more"].as_bool().unwrap_or(false);
            let outcome = if new.is_empty() {
                "timed out with nothing new".to_owned()
            } else {
                format!(
                    "{} new message(s) of {} loaded{}",
                    result.structured["messages"].as_array().map_or(0, Vec::len),
                    messages.len(),
                    if more { ", more to fetch" } else { "" }
                )
            };
            finish_watch(watch, result, &outcome);
        }
        self.watches = waiting;
        self.cleanup_watch_states();
    }

    /// Say now and then, quietly, that a watch is still waiting and what it is waiting on, so a long silence in the log is
    /// not read as a hang. `loaded` is how many messages the conversation holds, `read` how long ago it was last read.
    fn beat(watch: &mut Watch, now: Instant, loaded: Option<usize>, read: Option<Duration>) {
        if now.duration_since(watch.last_beat) < WATCH_HEARTBEAT {
            return;
        }
        watch.last_beat = now;
        log::debug!(
            "assistant: watch #{} on {} still waiting after {} s: conversation {}, last read {}",
            watch.id,
            teams_client::id_tag(&watch.request.conversation),
            watch.started.elapsed().as_secs(),
            loaded.map_or_else(
                || "not loaded".to_owned(),
                |count| format!("loaded ({count} message(s))")
            ),
            read.map_or_else(
                || "never".to_owned(),
                |read| format!("{} s ago", read.as_secs())
            )
        );
    }

    /// End the watches of `session` (or all of them), telling each agent why, because its turn is over.
    fn end_watches(&mut self, session: Option<SessionId>, why: &str) {
        let (ended, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.watches)
            .into_iter()
            .partition(|watch| session.is_none_or(|session| watch.session == session));
        self.watches = kept;
        for watch in ended {
            finish_watch(watch, ToolResult::error(why), why);
        }
        self.cleanup_watch_states();
    }

    /// Drop states made only for watches once their last watch ends, unless the app has since adopted the chat.
    fn cleanup_watch_states(&mut self) {
        let bound = self
            .bound_agent_conversations()
            .into_iter()
            .collect::<HashSet<_>>();
        let owned = self.watch_states.iter().cloned().collect::<Vec<_>>();
        for id in owned {
            if self
                .watches
                .iter()
                .any(|watch| watch.request.conversation == id)
            {
                continue;
            }
            if self.current.as_deref() == Some(id.as_str()) || bound.contains(&id) {
                self.watch_states.remove(&id);
                continue;
            }
            self.states.remove(&id);
            self.watch_states.remove(&id);
        }
    }

    /// The conversations agents are watching, which are read on their own schedule.
    fn watched_conversations(&self) -> Vec<String> {
        let mut ids = self
            .watches
            .iter()
            .map(|watch| watch.request.conversation.clone())
            .collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Why `session` may not make this call, when the conversation it is bound to is all it may reach. The main session
    /// and a workspace are bound to nothing, and a chat's assistant may be allowed every chat in its settings.
    fn reach_refusal(
        &self,
        session: SessionId,
        tool: &str,
        arguments: &Value,
    ) -> Option<&'static str> {
        let state = self.agent.as_ref()?.additional_sessions.get(&session)?;
        crate::agent::scope::Reach::of(&state.kind, state.settings.all_chats)
            .refusal(tool, arguments)
    }

    /// Record what a Teams tool call is about to read, once it has passed the reach check. A call that goes on to fail
    /// still counts: whether any of it was delivered is not worth betting on.
    fn note_read(&mut self, session: SessionId, tool: &str, arguments: &Value) {
        let Some(agent) = self.agent.as_mut() else {
            return;
        };
        match tool {
            "teams_read_messages" | "teams_search" | "teams_wait_for_messages" => {
                if let Some(id) = arguments.get("conversation_id").and_then(Value::as_str) {
                    agent
                        .reads
                        .entry(session)
                        .or_default()
                        .read_conversation(id);
                }
            }
            "teams_list_chats" | "teams_list_teams" => {
                agent
                    .reads
                    .entry(session)
                    .or_default()
                    .listed_conversations();
            }
            _ => {}
        }
    }

    fn on_mcp_request(&mut self, request: McpRequest) {
        if request.protocol_version.is_some() {
            log::debug!("assistant MCP request included per-request protocol version metadata");
        }
        let Some(agent) = self.agent.as_ref() else {
            let _ = request.response.send(McpResponse::Error {
                code: -32000,
                message: "assistant session is unavailable".to_owned(),
            });
            return;
        };
        if request.session != agent.session
            && !agent.additional_sessions.contains_key(&request.session)
        {
            let _ = request.response.send(McpResponse::Error {
                code: -32000,
                message: "MCP request is outside its ACP session".to_owned(),
            });
            return;
        }
        match request.method {
            McpMethod::ListTools => {
                let definitions =
                    tools::definitions(tools::Capabilities::of(self.backend.as_ref()));
                log::info!(
                    "assistant: session {:?} listed {} Teams tool(s)",
                    request.session,
                    definitions.len()
                );
                let definitions = definitions
                    .iter()
                    .map(tools::ToolDefinition::to_mcp)
                    .collect::<Vec<_>>();
                let _ = request
                    .response
                    .send(McpResponse::Result(json!({ "tools": definitions })));
            }
            McpMethod::Call { name, arguments } => {
                // The agent picks the name, so only one of ours is logged.
                let known = tools::definitions(tools::Capabilities::of(self.backend.as_ref()))
                    .iter()
                    .any(|tool| tool.name == name);
                log::info!(
                    "assistant: session {:?} calls tool {}",
                    request.session,
                    if known { name.as_str() } else { "(unknown)" }
                );
                if let Some(refusal) = self.reach_refusal(request.session, &name, &arguments) {
                    log::info!(
                        "assistant: session {:?} call refused: outside the conversation it is bound to",
                        request.session
                    );
                    send_tool_response(request.response, ToolResult::error(refusal));
                    return;
                }
                self.note_read(request.session, &name, &arguments);
                if name == "teams_wait_for_messages" {
                    self.start_watch(request.session, &arguments, request.response);
                    return;
                }
                if tools::is_write_tool(&name) {
                    let ready = self.agent_session_ready(request.session);
                    if !ready {
                        send_tool_response(
                            request.response,
                            ToolResult::error("assistant ACP session is not ready"),
                        );
                        return;
                    }
                    if !self.sign_in.is_online() {
                        send_tool_response(
                            request.response,
                            ToolResult::error("Teams is signed out; wait for sign-in to recover"),
                        );
                        return;
                    }
                    let input = match tools::parse_write(
                        &name,
                        &arguments,
                        tools::Capabilities::of(self.backend.as_ref()),
                    ) {
                        Ok(input) => input,
                        Err(error) => {
                            send_tool_response(request.response, error);
                            return;
                        }
                    };
                    if matches!(&input.intent, tools::WriteIntent::React { .. }) {
                        if let Err(error) = self.validate_agent_reaction_target(&input) {
                            send_tool_response(request.response, error);
                            return;
                        }
                        if let Some(catalog) =
                            self.reactions.catalog_entries().map(<[EmojiInfo]>::to_vec)
                        {
                            match self.prepare_agent_write_input(input, Some(&catalog)) {
                                Ok(prepared) => self.queue_agent_write(
                                    request.session,
                                    prepared,
                                    request.response,
                                ),
                                Err(error) => send_tool_response(request.response, error),
                            }
                        } else {
                            let session = request.session;
                            self.spawn_action(
                                |backend| backend.reaction_emoji(),
                                move |result| Ev::AgentReactionCatalog {
                                    session,
                                    name,
                                    arguments,
                                    response: request.response,
                                    result,
                                },
                            );
                        }
                    } else {
                        match self.prepare_agent_write_input(input, None) {
                            Ok(prepared) => {
                                self.queue_agent_write(request.session, prepared, request.response)
                            }
                            Err(error) => send_tool_response(request.response, error),
                        }
                    }
                    return;
                }
                let ready = self.agent_session_ready(request.session);
                if !ready {
                    send_tool_response(
                        request.response,
                        ToolResult::error("assistant ACP session is not ready"),
                    );
                    return;
                }
                if !self.sign_in.is_online() {
                    send_tool_response(
                        request.response,
                        ToolResult::error("Teams is signed out; wait for sign-in to recover"),
                    );
                    return;
                }
                let conversation = arguments.get("conversation_id").and_then(Value::as_str);
                let capabilities = tools::Capabilities::of(self.backend.as_ref());
                let held = match name.as_str() {
                    "teams_list_chats" if !self.chats.loaded() => self.chats.sched.held_for(),
                    "teams_me" => self.me_sched.held_for(),
                    "teams_list_teams" if capabilities.list_teams => self.teams.sched.held_for(),
                    "teams_read_messages" => conversation
                        .and_then(|id| self.states.get(id))
                        .and_then(|state| state.sched.held_for()),
                    "teams_search" if capabilities.search_messages => conversation
                        .and_then(|id| self.states.get(id))
                        .and_then(|state| state.sched.held_for()),
                    _ => None,
                };
                if let Some(wait) = held {
                    send_tool_response(
                        request.response,
                        ToolResult::error(&format!(
                            "Teams asked vtteams to wait {} seconds before reading this resource",
                            wait.as_secs().max(1)
                        )),
                    );
                    return;
                }
                let messages = conversation
                    .and_then(|id| self.states.get(id))
                    .map(|state| state.messages().to_vec())
                    .unwrap_or_default();
                let loaded = LoadedData {
                    chats: self.chats.loaded().then(|| self.chats.items().to_vec()),
                    messages,
                };
                let scope = Scope {
                    session: request.session,
                    backend_instance: self.backend_instance,
                    account: self.me_id().to_owned(),
                };
                let prepared = self.agent.as_mut().and_then(|agent| {
                    if request.session == agent.session {
                        Some(
                            agent
                                .tools
                                .prepare(&name, &arguments, scope, capabilities, loaded),
                        )
                    } else {
                        agent
                            .additional_sessions
                            .get_mut(&request.session)
                            .map(|state| {
                                state
                                    .tools
                                    .prepare(&name, &arguments, scope, capabilities, loaded)
                            })
                    }
                });
                let Some(prepared) = prepared else {
                    send_tool_response(
                        request.response,
                        ToolResult::error("assistant session is unavailable"),
                    );
                    return;
                };
                let job = match prepared {
                    Ok(job) => job,
                    Err(result) => {
                        send_tool_response(request.response, result);
                        return;
                    }
                };
                let session = request.session;
                if job.uses_background_lane() {
                    self.spawn_call(
                        move |backend| Ok(ToolRegistry::run(job, backend)),
                        move |result| Ev::AgentTool {
                            session,
                            result,
                            response: request.response,
                        },
                    );
                } else {
                    self.spawn_action(
                        move |backend| Ok(ToolRegistry::run(job, backend)),
                        move |result| Ev::AgentTool {
                            session,
                            result,
                            response: request.response,
                        },
                    );
                }
            }
        }
    }

    fn on_agent_tool(
        &mut self,
        session: SessionId,
        result: Result<(ToolJob, ToolData), Error>,
        response: SyncSender<McpResponse>,
    ) {
        let ready = self.agent_session_ready(session);
        if !ready {
            send_tool_response(
                response,
                ToolResult::error("assistant ACP session ended before the tool completed"),
            );
            return;
        }
        if !self.sign_in.is_online() {
            send_tool_response(
                response,
                ToolResult::error("Teams is signed out; the delayed tool result was discarded"),
            );
            return;
        }
        let (job, data) = match result {
            Ok(result) => result,
            Err(error) => {
                send_tool_response(response, ToolResult::error(&describe_side(&error)));
                return;
            }
        };
        let hold = throttle_hold_for_tool(&job, &data);
        if let Some(wait) = hold {
            match (&data, job.conversation_id()) {
                (ToolData::Messages(Err(_)) | ToolData::Search(Err(_)), Some(conversation)) => {
                    self.states
                        .entry(conversation.to_owned())
                        .or_insert_with(ChatState::new)
                        .sched
                        .failed(Some(wait));
                }
                (ToolData::Chats(Err(_)), _) => self.chats.sched.failed(Some(wait)),
                (ToolData::Me(Err(_)), _) => self.me_sched.failed(Some(wait)),
                (ToolData::Teams(Err(_)), _) => self.teams.sched.failed(Some(wait)),
                _ => {}
            }
        }
        if let ToolData::Me(Ok(me)) = &data {
            self.me = Some(me.clone());
            self.me_sched.succeeded();
        }
        if let Some(conversation) = job.conversation_id()
            && let Some(wait) = self
                .states
                .get(conversation)
                .and_then(|state| state.sched.held_for())
        {
            send_tool_response(
                response,
                ToolResult::error(&format!(
                    "Teams asked vtteams to wait {} seconds before returning this conversation result",
                    wait.as_secs().max(1)
                )),
            );
            return;
        }
        if matches!(&data, ToolData::Chats(Ok(_)))
            && job.uses_background_lane()
            && self.chats.sched.held()
        {
            let wait = self.chats.sched.held_for().unwrap_or_default();
            send_tool_response(
                response,
                ToolResult::error(&format!(
                    "Teams asked vtteams to wait {} seconds before returning the chat list",
                    wait.as_secs().max(1)
                )),
            );
            return;
        }
        if matches!(&data, ToolData::Me(Ok(_))) && self.me_sched.held() {
            let wait = self.me_sched.held_for().unwrap_or_default();
            send_tool_response(
                response,
                ToolResult::error(&format!(
                    "Teams asked vtteams to wait {} seconds before returning the profile",
                    wait.as_secs().max(1)
                )),
            );
            return;
        }
        if matches!(&data, ToolData::Teams(Ok(_)))
            && let Some(wait) = self.teams.sched.held_for()
        {
            send_tool_response(
                response,
                ToolResult::error(&format!(
                    "Teams asked vtteams to wait {} seconds before returning the team list",
                    wait.as_secs().max(1)
                )),
            );
            return;
        }
        let result = self
            .agent
            .as_mut()
            .and_then(|agent| {
                if session == agent.session {
                    Some(agent.tools.finish(job, data))
                } else {
                    agent
                        .additional_sessions
                        .get_mut(&session)
                        .map(|state| state.tools.finish(job, data))
                }
            })
            .unwrap_or_else(|| ToolResult::error("assistant session is unavailable"));
        send_tool_response(response, result);
    }

    fn on_messages(&mut self, chat_id: String, fetch: Fetch, result: Result<Page, Error>) {
        let me_id = self.me_id().to_string();
        let is_current = self.current.as_deref() == Some(chat_id.as_str());
        let Some(st) = self.states.get_mut(&chat_id) else {
            return;
        };
        let (was_loaded, received) = (st.loaded, result.is_ok());
        let fetch_more = match result {
            Err(e) => {
                let hold = throttle_hold(&e);
                log::warn!(
                    "chat {}: {} failed after {} ms ({} in a row){}: {}",
                    teams_client::id_tag(&chat_id),
                    fetch.label(),
                    st.sched.since_last().as_millis(),
                    st.sched.fails() + 1,
                    hold.map_or_else(String::new, |h| format!(
                        ", throttled for {} s",
                        h.as_secs()
                    )),
                    e.for_log()
                );
                st.fail_fetch(&e);
                // An automatic autofill page is a background mechanism nobody asked for; a quiet poll or a page
                // someone scrolled to still surfaces its own failure. A page fetched to reach a search hit says so
                // itself (`drive_seek`).
                if is_current && !matches!(fetch, Fetch::Older { automatic: true } | Fetch::Seek) {
                    self.set_status(describe_running(&e), true);
                }
                false
            }
            Ok(page) => {
                log::debug!(
                    "chat {}: {} returned {} message(s) in {} ms",
                    teams_client::id_tag(&chat_id),
                    fetch.label(),
                    page.messages.len(),
                    st.sched.since_last().as_millis()
                );
                st.receive_page(fetch, page, &me_id)
            }
        };
        if received {
            self.bell_for_chat(&chat_id, was_loaded);
        }
        if fetch_more && is_current {
            self.start_message_fetch(&chat_id, Fetch::Older { automatic: true });
        }
        // A page that arrived, or a request that failed, is what a seek was waiting for.
        self.drive_seek(&chat_id, !received && fetch == Fetch::Seek);
    }

    // -----------------------------------------------------------------------
    // Chat list
    // -----------------------------------------------------------------------

    pub fn is_unread(&self, chat: &Chat) -> bool {
        self.read.is_unread(chat, self.me_id())
    }

    /// Unread messages that @mention the signed-in user, across chats loaded this session (`self.states`). A chat
    /// never opened this session has no `ChatState` to look at yet, so it undercounts rather than guesses from the
    /// chat list's own plain-text preview; opening the chat catches it up.
    pub fn outstanding_mentions(&self) -> usize {
        let me = self.me_id();
        self.states
            .iter()
            .filter_map(|(id, state)| {
                let chat = self.chats.items().iter().find(|c| &c.id == id)?;
                let read = self.read.read_marker(chat);
                Some(
                    state
                        .messages()
                        .iter()
                        .filter(|m| {
                            !m.deleted
                                && !m.system
                                && m.from_id.as_deref() != Some(me)
                                && m.mentions_me(me)
                                && read.is_none_or(|r| m.created > r)
                        })
                        .count(),
                )
            })
            .sum()
    }

    /// Indices into `chats` that pass the filters, in list order: favourites first, in the order the user gave them,
    /// when they are pinned (`pin_favorites`), then the others newest first.
    pub fn visible_chats(&self) -> Vec<usize> {
        let q = self.filter.to_lowercase();
        let me = self.me_id();
        let items = self.chats.items();
        let mut visible: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                (!self.unread_only
                    || self.is_unread(c)
                    || self.current.as_deref() == Some(c.id.as_str()))
                    && (q.is_empty()
                        || c.title(me).to_lowercase().contains(&q)
                        || c.preview
                            .as_ref()
                            .is_some_and(|p| p.text.to_lowercase().contains(&q)))
            })
            .map(|(i, _)| i)
            .collect();
        if self.pin_favorites {
            // Stable: the others keep their order.
            visible.sort_by_key(|&i| (items[i].favorite.is_none(), items[i].favorite.unwrap_or(0)));
        }
        visible
    }

    /// How many of the first of `visible` are pinned favourites (0 when favourites are not pinned).
    pub fn pinned_count(&self, visible: &[usize]) -> usize {
        if !self.pin_favorites {
            return 0;
        }
        let items = self.chats.items();
        visible
            .iter()
            .take_while(|&&i| items[i].favorite.is_some())
            .count()
    }

    pub fn current_chat(&self) -> Option<&Chat> {
        let id = self.current.as_ref()?;
        self.chats.items().iter().find(|c| &c.id == id)
    }

    pub fn state(&self) -> Option<&ChatState> {
        self.states.get(self.current.as_ref()?)
    }

    pub fn state_mut(&mut self) -> Option<&mut ChatState> {
        let id = self.current.clone()?;
        self.states.get_mut(&id)
    }

    /// Make the open chat's transcript be built again at the next frame, as a new message would, without changing it.
    #[cfg(test)]
    pub(crate) fn invalidate_open_transcript(&mut self) {
        if let Some(st) = self.state_mut() {
            st.edit_messages(|_| {});
        }
    }

    pub fn select_chat(&mut self, id: &str) {
        if self.current.as_deref() == Some(id) {
            return;
        }
        self.watch_states.remove(id);
        // A prompt is to the assistant of the chat it was started in: another chat gets a message box again.
        self.show_teams_tab();
        // What was found in the chat being left, and any hunt for a message in it, is of no use in the next one.
        self.leave_chat_search();
        if self.assistant_available() {
            self.park_current_teams_box();
            self.current = Some(id.to_string());
            self.load_current_teams_box();
        } else {
            // The text in the box is the message being edited, not a draft: put the real draft back first.
            self.cancel_edit(false);
            self.cancel_reply();
            self.cancel_subject();
            if let Some(old) = self.current.take() {
                let text = self.editor.text();
                if text.trim().is_empty() {
                    self.drafts.remove(&old);
                } else {
                    self.drafts.insert(old, text);
                }
            }
            self.current = Some(id.to_string());
            match self.drafts.get(id) {
                Some(d) => self.editor.set_text(d),
                None => self.editor.clear(),
            }
        }
        self.selected_at = Instant::now();
        let marker = self
            .chats
            .items()
            .iter()
            .find(|c| c.id == id)
            .filter(|c| self.is_unread(c))
            .and_then(|c| c.last_read);
        let st = self
            .states
            .entry(id.to_string())
            .or_insert_with(ChatState::new);
        // Set the "new" divider position from the current unread state.
        st.unread_marker = marker;
        st.reveal = true;
        if st.loaded && st.follow {
            st.sel = st.messages().len().saturating_sub(1);
        }
        // The assistant this chat had when vtteams last ran is brought back now, so its turns are among the messages
        // without anyone asking for it: loading it replays the conversation. When that means putting another to sleep,
        // it waits until the chat has stayed open for a moment (`on_tick`), so moving down the list does not start and
        // stop a session for each chat passed.
        self.agent_wake = None;
        if let Some(session) = self.bound_session_of(id)
            && !self.agent_hidden.contains(id)
        {
            self.touch_agent_session(session);
            if self.agent_slot_is_free() {
                self.load_restored_session(session);
            } else if self.agent_session_asleep(session) {
                self.agent_wake = Some(id.to_owned());
            }
        }
    }

    /// Wake the open chat's assistant once the chat has stayed open for `agent_wake_dwell`.
    fn wake_agent_after_dwell(&mut self) {
        if self.agent_wake.is_none() || self.selected_at.elapsed() < self.agent_wake_dwell {
            return;
        }
        let Some(id) = self.agent_wake.take() else {
            return;
        };
        if self.current.as_deref() == Some(id.as_str())
            && !self.agent_hidden.contains(&id)
            && let Some(session) = self.bound_session_of(&id)
        {
            self.load_restored_session(session);
        }
    }

    fn move_chat(&mut self, delta: isize) {
        let vis = self.visible_chats();
        if vis.is_empty() {
            return;
        }
        let pos = vis
            .iter()
            .position(|&i| Some(&self.chats.items()[i].id) == self.current.as_ref());
        let next = match pos {
            Some(p) => (p as isize + delta).clamp(0, vis.len() as isize - 1) as usize,
            None => 0,
        };
        let id = self.chats.items()[vis[next]].id.clone();
        self.select_chat(&id);
    }

    fn goto_chat(&mut self, last: bool) {
        let vis = self.visible_chats();
        let pick = if last { vis.last() } else { vis.first() };
        if let Some(&i) = pick {
            let id = self.chats.items()[i].id.clone();
            self.select_chat(&id);
        }
    }

    // -----------------------------------------------------------------------
    // Transcript layout (called by the UI before drawing)
    // -----------------------------------------------------------------------

    fn build_known_names(&self, chat_id: &str) -> HashMap<String, String> {
        let mut names = HashMap::new();
        if let Some(chat) = self.chats.items().iter().find(|c| c.id == chat_id) {
            for m in self.attendees(chat) {
                if !m.id.is_empty() && !m.name.is_empty() {
                    names.insert(m.id.clone(), m.name.clone());
                }
            }
        }
        if let Some(st) = self.states.get(chat_id) {
            for m in st.messages() {
                if let Some(id) = &m.from_id
                    && !id.is_empty()
                    && !m.from_name.is_empty()
                {
                    names.insert(id.clone(), m.from_name.clone());
                }
            }
        }
        names
    }

    /// The people of chat `chat_id` the directory no longer lists (`Member::not_in_directory`), by id.
    fn unlisted_people(&self, chat_id: &str) -> std::collections::BTreeSet<String> {
        self.chats
            .items()
            .iter()
            .find(|c| c.id == chat_id)
            .map(|c| {
                c.members
                    .iter()
                    .filter(|m| m.not_in_directory)
                    .map(|m| m.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The assistant turns of the session bound to chat `id`, laid out for `width` columns to be shown among that chat's
    /// messages, and what they were made from (zero when there are none). The text is the agent's own, replayed or
    /// streamed into its transcript; only the times come from here.
    fn overlay_for_chat(
        &self,
        id: &str,
        width: usize,
        spinner: usize,
    ) -> (Vec<crate::transcript::OverlayBlock>, u64) {
        let Some(agent) = self.agent.as_ref() else {
            return (Vec::new(), 0);
        };
        let Some(state) = self
            .bound_session_of(id)
            .filter(|_| !self.agent_hidden.contains(id))
            .and_then(|session| agent.additional_sessions.get(&session))
        else {
            return (Vec::new(), 0);
        };
        // A sleeping assistant, or one waking, shows what it said before; the turns it is replaying replace that.
        let shown = state.shadow.as_ref().unwrap_or(&state.transcript);
        let asleep = state.unloaded || state.shadow.is_some();
        let rows = shown.rows();
        if rows.is_empty() {
            return (Vec::new(), 0);
        }
        // A prompt is dated by its turn, a reply by when it began if this run saw it (else by its turn).
        let time_of = |turn: u64, kind: crate::agent::transcript::RowKind| {
            let began = shown.turn_time(turn);
            match kind {
                crate::agent::transcript::RowKind::User => began,
                _ => shown.reply_time(turn).or(began),
            }
        };
        // Nothing an agent writes is fetched: a picture it names is only listed.
        let never = |_: &str| false;
        let ctx = Ctx {
            images: self.images.store(),
            mode: ImgMode::Off,
            spinner: crate::theme::SPINNER[spinner],
            fetchable: &never,
            keymap: self.keymap,
        };
        let mut key = crate::agent_layout::overlay_key(rows, &time_of, spinner);
        let mut blocks = crate::agent_layout::overlay_blocks(
            rows,
            &time_of,
            chrono::Utc::now(),
            width,
            spinner,
            &ctx,
        );
        if asleep {
            crate::agent_layout::grey(&mut blocks);
            // Not the key of the same turns awake, but never zero (zero means no overlay).
            key ^= 2;
        }
        (blocks, key)
    }

    pub fn layout_transcript(&mut self, width: usize, height: usize) {
        let Some(id) = self.current.clone() else {
            return;
        };
        let me_id = self.me_id().to_string();
        let spinner_idx = (self.tick / 2) % crate::theme::SPINNER.len();
        let (overlay, overlay_key) = self.overlay_for_chat(&id, width, spinner_idx);
        let mode = self.img_mode;
        let known_names = self.build_known_names(&id);
        let unlisted = self.unlisted_people(&id);
        let Some(st) = self.states.get_mut(&id) else {
            return;
        };
        let spinner = if self.images.is_downloading()
            || st
                .messages()
                .iter()
                .any(|m| m.delivery == Delivery::Sending)
        {
            spinner_idx
        } else {
            0
        };
        let backend = &self.backend;
        let serves = |url: &str| backend.serves_image(url);
        let ctx = Ctx {
            images: self.images.store(),
            mode,
            spinner: crate::theme::SPINNER[spinner_idx],
            fetchable: &serves,
            keymap: self.keymap,
        };
        let people = crate::transcript::People {
            names: &known_names,
            unlisted: &unlisted,
        };
        st.layout(
            width,
            height,
            spinner,
            &ctx,
            &me_id,
            &people,
            crate::transcript::Interleaved {
                blocks: &overlay,
                key: overlay_key,
            },
        );

        // Fetch only images near the viewport (a screen either side), and keep memory bounded by dropping decoded
        // images far from it; scrolling back re-fetches them.
        let near =
            st.scroll.saturating_sub(height)..st.scroll.saturating_add(height.saturating_mul(2));
        let nearby: Vec<String> = st
            .transcript
            .image_rows
            .iter()
            .filter(|(rows, _)| rows.start < near.end && rows.end > near.start)
            .map(|(_, url)| url.clone())
            .collect();
        // Filter to only images that should be loaded: served by backend, and either not unverified
        // or explicitly approved for loading.
        let store = self.images.store();
        let explicit_loads = &self.explicit_loads;
        let accepted: Vec<String> = nearby
            .into_iter()
            .filter(|url| {
                serves(url)
                    && match store.map.get(url) {
                        Some(ImgState::Unverified(_)) => explicit_loads.contains(url),
                        _ => true,
                    }
            })
            .collect();
        self.images
            .observe_viewport(&accepted, mode != ImgMode::Off, |_| true);
    }

    // -----------------------------------------------------------------------
    // Keys
    // -----------------------------------------------------------------------

    /// Route keys in precedence order: popup, command panel, filter, global shortcuts, then the focused pane.
    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        self.last_input = Instant::now();
        // The question before a first post is answered by the very next key being a send; any other key drops it.
        self.post_armed = self.post_asked.take();
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('q') {
            if let Overlay::AgentWrite(write) = self.overlay.clone() {
                self.answer_agent_write(write.id, false);
            } else {
                self.quit = true;
            }
            return;
        }
        match self.overlay.clone() {
            Overlay::Help(scroll) => {
                let height = self.view.geometry.panel.bottom();
                let rows =
                    crate::ui::help_rows_for(self.keymap, height, self.assistant_available());
                let most = crate::ui::help_lines_for_assistant(
                    self.keymap,
                    self.enter_sends,
                    self.assistant_available(),
                )
                .len()
                .saturating_sub(rows);
                let page = rows.max(1);
                let next = match key.code {
                    KeyCode::Up | KeyCode::Char('k') => Some(scroll.saturating_sub(1)),
                    KeyCode::Down | KeyCode::Char('j') => Some((scroll + 1).min(most)),
                    KeyCode::PageUp => Some(scroll.saturating_sub(page)),
                    KeyCode::PageDown => Some((scroll + page).min(most)),
                    KeyCode::Home => Some(0),
                    KeyCode::End => Some(most),
                    _ => None,
                };
                self.overlay = next.map_or(Overlay::None, Overlay::Help);
                return;
            }
            Overlay::Links(links) => {
                self.overlay = Overlay::None;
                if let KeyCode::Char(c @ '1'..='9') = key.code
                    && let Some(url) = links.get(c as usize - '1' as usize)
                {
                    self.open_link(url);
                }
                return;
            }
            Overlay::People { people, sel } => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let last = people.len().saturating_sub(1);
                let pick = match key.code {
                    KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => Err((sel + 1).min(last)),
                    KeyCode::Char('n') if ctrl => Err((sel + 1).min(last)),
                    KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                        Err(sel.saturating_sub(1))
                    }
                    KeyCode::Char('p') if ctrl => Err(sel.saturating_sub(1)),
                    KeyCode::Enter => Ok(Some(sel)),
                    KeyCode::Char(c @ '1'..='9') => Ok(Some(c as usize - '1' as usize)),
                    KeyCode::Esc | KeyCode::Char('q') => Ok(None),
                    _ => Err(sel),
                };
                match pick {
                    Err(sel) => self.overlay = Overlay::People { people, sel },
                    Ok(chosen) => {
                        self.overlay = Overlay::None;
                        if let Some(who) = chosen.and_then(|i| people.get(i)) {
                            self.open_contact(who.clone());
                        }
                    }
                }
                return;
            }
            Overlay::Emoji { target, query, sel } => {
                self.on_emoji_key(key, target, query, sel);
                return;
            }
            Overlay::Status { sel } => {
                self.on_status_key(key, sel);
                return;
            }
            Overlay::Search => {
                self.on_search_key(key);
                return;
            }
            Overlay::SignIn { since } => {
                self.on_sign_in_key(key, since);
                return;
            }
            Overlay::AgentPermission(pending) => {
                self.on_agent_permission_key(key, pending);
                return;
            }
            Overlay::AgentSettings => {
                self.on_agent_settings_key(key);
                return;
            }
            Overlay::AgentWriteEdit => {
                self.on_agent_write_edit_key(key);
                return;
            }
            Overlay::Files(view) => {
                self.on_files_key(key, view);
                return;
            }
            Overlay::AgentWrite(write) => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        self.confirm_agent_write(write, false);
                    }
                    KeyCode::Enter => {
                        self.confirm_agent_write(write.clone(), write.allow_selected);
                    }
                    // The same key as for editing a message: change the text before it is sent.
                    KeyCode::Char('e' | 'E') if write.editable => {
                        self.begin_agent_write_edit(write.id);
                    }
                    // Allow is the left button and Reject the right one; Tab goes to the other.
                    KeyCode::Left => self.move_agent_write(true),
                    KeyCode::Right => self.move_agent_write(false),
                    KeyCode::Tab | KeyCode::BackTab => self.move_agent_write(!write.allow_selected),
                    KeyCode::Char('a' | 'y') => self.move_agent_write(true),
                    KeyCode::Char('r' | 'n') => self.move_agent_write(false),
                    KeyCode::Up | KeyCode::PageUp => {
                        self.scroll_agent_write(-(write.scroll.max(1) as isize));
                    }
                    KeyCode::Down | KeyCode::PageDown => {
                        self.scroll_agent_write(
                            self.view
                                .geometry
                                .agent_write_plan
                                .as_ref()
                                .map_or(1, |plan| plan.payload.height.max(1))
                                as isize,
                        );
                    }
                    KeyCode::Home => self.scroll_agent_write(isize::MIN),
                    KeyCode::End => self.scroll_agent_write(isize::MAX),
                    _ => {}
                }
                return;
            }
            Overlay::None => {}
        }
        if self.cmdline.is_some() {
            self.on_cmdline_key(key);
            return;
        }
        if self.assistant_tab_active() && self.agent_prompt_open() && key.code == KeyCode::Esc {
            self.cancel_agent_prompt();
            return;
        }
        if self.assistant_available()
            && key.modifiers == KeyModifiers::CONTROL
            && key.code == KeyCode::Char('g')
        {
            self.toggle_prompt_mode();
            return;
        }
        // Alt-1 and Alt-2 pick the tab of the left pane (standard keymap), even from the message box or a filter.
        if self.keymap == Keymap::Standard
            && let Some(tab) = self.tab_shortcut(&key)
        {
            self.show_tab(tab);
            return;
        }
        if self.filtering {
            self.on_filter_key(key);
            return;
        }
        // F1 is help in every keymap and every pane (`?` is only help where it is not a character to type).
        if key.code == KeyCode::F(1) {
            self.overlay = Overlay::Help(0);
            return;
        }
        // F6 signs in again when the sign-in has expired, in every keymap and pane, without touching the message box.
        if key.code == KeyCode::F(6) {
            self.sign_in_again();
            return;
        }
        // F9 chooses your own status (available, busy, do not disturb, ...), in every keymap and pane.
        if key.code == KeyCode::F(9) {
            self.open_status_dialog();
            return;
        }
        // F7 favourites the open chat (or takes it out) and F8 pins the favourites above the rest or lists them with
        // the others, in every keymap and pane.
        if key.code == KeyCode::F(7) {
            self.toggle_favorite();
            return;
        }
        if key.code == KeyCode::F(8) {
            self.toggle_pinned();
            return;
        }
        // F4 edits a message of yours in every keymap: the selected one in the conversation, else your last one.
        if key.code == KeyCode::F(4) {
            if self.focus == Focus::Messages {
                self.edit_selected();
            } else {
                self.edit_last_own();
            }
            return;
        }
        // F2 is the emoji selector in every keymap and pane (Ctrl-E as well in the standard keymap).
        if key.code == KeyCode::F(2) {
            if self.assistant_tab_active() {
                self.focus = Focus::Editor;
            }
            self.open_emoji_selector();
            return;
        }
        if self.keymap == Keymap::Standard {
            if self.on_standard_global_key(key) {
                return;
            }
        } else {
            // `^W` (set in the transcript or the editor) waits for one more key; handling it here means no pane can
            // leave it armed for the next, unrelated keypress.
            if std::mem::take(&mut self.ctrl_w) {
                self.window_command(key.code);
                return;
            }
            // Ctrl-h / Ctrl-l move between panes from anywhere, including the editor's insert mode, where they take
            // precedence over vim's Ctrl-h backspace (the Backspace key deletes).
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
            {
                match key.code {
                    KeyCode::Char('h') => return self.pane_left(),
                    KeyCode::Char('l') => return self.pane_right(),
                    _ => {}
                }
            }
        }
        match (self.keymap, self.focus) {
            (Keymap::Vim, Focus::Chats) => self.on_chats_key(key),
            (Keymap::Vim, Focus::Messages) => self.on_messages_key(key),
            (Keymap::Standard, Focus::Chats) => self.on_chats_key_standard(key),
            (Keymap::Standard, Focus::Messages) => self.on_messages_key_standard(key),
            (_, Focus::Editor) => self.on_editor_key(key),
        }
    }

    // -----------------------------------------------------------------------
    // Sending
    // -----------------------------------------------------------------------

    pub fn send(&mut self) {
        if self.assistant_tab_active() {
            self.set_status(
                "this box is a prompt to the assistant; Ctrl-G makes it a message again",
                true,
            );
            return;
        }
        // A channel whose service cannot post: nothing is sent and the box keeps what was typed. The one place a send
        // starts from, so every key that sends is covered.
        let in_channel = self.current_channel().is_some();
        if in_channel && !self.backend.can_post_to_channels() {
            self.set_status(teams::NO_POSTING, true);
            return;
        }
        // Enter while a message is being edited saves the edit.
        if self.editing.is_some() {
            self.finish_edit();
            return;
        }
        let Some(id) = self.current.clone() else {
            return;
        };
        let md = self.editor.text();
        // Pictures and files go to chats only (`attach_to_message` never puts one on a channel's box).
        let with_attachments = !in_channel && !self.message_attachments().is_empty();
        if md.trim().is_empty() && !with_attachments {
            self.set_status("nothing to send", true);
            return;
        }
        // The first post to a channel this session is asked about before it goes to everyone in it.
        if in_channel && !self.confirm_post(&id) {
            return;
        }
        let me = self.me.clone().unwrap_or(Me {
            id: String::new(),
            name: "You".into(),
        });
        // An `@name` that is one of these people becomes a mention; any other stays the plain text it was typed as.
        let members = self.mention_candidates().into_owned();
        let (html, mentions, ambiguous) = convert::markdown_to_html_noting(
            &md,
            &members,
            &me.id,
            self.backend.code_block_style(),
        );
        let reply_to = self.replying.take().map(|r| r.target);
        // In a channel the reply target is the post whose thread is answered, and only a new post has a title.
        let thread = in_channel
            .then(|| reply_to.as_ref().map(|t| t.id.clone()))
            .flatten();
        let subject = if in_channel && thread.is_none() {
            self.subject.take()
        } else {
            None
        };
        self.local_n += 1;
        let local_id = format!("local-{}", self.local_n);
        let attached = if with_attachments {
            self.take_message_attachments(&id)
        } else {
            Vec::new()
        };
        // Until the service has them, the message shows what it carries by name.
        let shown: String = attached
            .iter()
            .map(|a| {
                let kind = if a.path.is_some() { "file" } else { "picture" };
                format!("<p><em>{kind}: {}</em></p>", convert::escape_name(&a.name))
            })
            .collect();
        let now = Utc::now();
        let pending = Msg {
            root_id: thread.clone(),
            id: local_id.clone(),
            created: now,
            modified: now,
            edited: None,
            from_id: Some(me.id.clone()),
            from_name: me.name.clone(),
            system: false,
            deleted: false,
            html: true,
            body: format!("{html}{shown}"),
            subject: subject.clone(),
            attachments: vec![],
            reactions: vec![],
            mentions: mentions.iter().map(|m| m.user_id.clone()).collect(),
            delivery: Delivery::Sending,
        };
        let st = self.states.entry(id.clone()).or_insert_with(ChatState::new);
        st.add_pending_message(pending, md, reply_to.clone());
        if let Some(subject) = &subject {
            st.keep_pending_subject(&local_id, subject.clone());
        }
        self.editor.clear();
        if self.assistant_available() {
            let state = self.boxes.entry(id.clone()).or_default();
            state.text.clear();
            state.replying = None;
            state.subject = None;
        } else {
            self.drafts.remove(&id);
        }
        self.sending += 1;
        let (cid, lid) = (id.clone(), local_id.clone());
        let sent_to = cid.clone();
        let wrap = move |result| Ev::Sent {
            chat_id: sent_to,
            local_id: lid,
            result,
        };
        if in_channel {
            self.posted_channels.insert(id);
            self.spawn_action(
                move |b| {
                    let mut post = ChannelPost::new(&html).with_mentions(&mentions);
                    if let Some(subject) = subject.as_deref() {
                        post = post.with_subject(subject);
                    }
                    if let Some(root) = thread.as_deref() {
                        post = post.in_thread(root);
                    }
                    b.post_to_channel(&cid, &post)
                },
                wrap,
            );
        } else if attached.is_empty() {
            self.spawn_action(
                move |b| b.send(&cid, &html, &mentions, reply_to.as_ref()),
                wrap,
            );
        } else {
            use crate::agent::PromptAttachment;
            use teams_client::OutgoingFile;
            /// What goes with the message: a pasted picture's bytes, or a file to read when it is sent.
            enum Part {
                Picture(OutgoingFile),
                File {
                    name: String,
                    path: std::path::PathBuf,
                },
            }
            let parts: Vec<Part> = attached
                .iter()
                .filter_map(|a| match (&a.what, &a.path) {
                    (PromptAttachment::Image { mime, data }, None) => Some(Part::Picture(
                        OutgoingFile::new(
                            a.name.clone(),
                            Some((*mime).to_string()),
                            Arc::clone(data),
                        )
                        .shown_inline(),
                    )),
                    (_, Some(path)) => Some(Part::File {
                        // The file's own name, not the chip's shortened one; the service makes it safe.
                        name: path
                            .file_name()
                            .map(|n| teams_client::clean(&n.to_string_lossy()))
                            .filter(|n| !n.is_empty())
                            .unwrap_or_else(|| a.name.clone()),
                        path: path.clone(),
                    }),
                    (PromptAttachment::Link { .. }, None) => None,
                })
                .collect();
            let limit = self.backend.uploads().max_bytes;
            self.sending_attachments.insert(local_id, attached);
            // Several requests, each as large as a file: the background lane, not the interactive one.
            self.spawn_call(
                move |b| {
                    // Anything that did not go up means the message was not sent at all.
                    let mut uploaded = Vec::new();
                    let go = || {
                        for part in parts {
                            let file = match part {
                                Part::Picture(file) => file,
                                Part::File { name, path } => {
                                    let bytes = attachments::read_message_file(&path, &name, limit)
                                        .map_err(teams_client::Error::not_sent)?;
                                    OutgoingFile::new(name, None, Arc::new(bytes))
                                }
                            };
                            uploaded.push(
                                b.upload(&cid, &file)
                                    .map_err(teams_client::Error::not_sent)?,
                            );
                        }
                        b.send_with_files(&cid, &html, &mentions, reply_to.as_ref(), &uploaded)
                    };
                    let result = go();
                    // What went up for a message that was not sent is of no use to anyone and would only make the
                    // next try name its file differently. When the outcome is unknown the message may name them.
                    if let Err(e) = &result
                        && !e.delivery_unknown()
                    {
                        b.discard_uploads(&uploaded);
                    }
                    result
                },
                wrap,
            );
        }
        self.say_ambiguous_mentions(&ambiguous);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.shutdown_agent(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests;
