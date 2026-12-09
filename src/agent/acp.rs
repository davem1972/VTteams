//! ACP v1 over independently supervised child-process pipes.

use super::guard::AgentGuard;
use super::link::{
    AgentError, AgentInfo, AgentLink, ConfigChoice, Inbound, IoOperation, Launch, NewSession,
    Outbound, PermissionOption, PermissionOptionKind, PermissionRequest, PermissionResult,
    PromptAttachment, PromptStop, RequestHandle, SessionId, SessionUpdate, ToolKind, ToolStatus,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, TryLockError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The largest frame read from the agent.
const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// The largest frame written to the agent: a prompt with its pictures (see `app/attachments.rs` for their limits), whose
/// base64 is a third bigger than the pictures.
const MAX_OUTBOUND_FRAME_BYTES: usize = 10 * 1024 * 1024;
const OUTBOUND_CAPACITY: usize = 64;
const OUTBOUND_BYTES: usize = 12 * 1024 * 1024;
const CONTROL_CAPACITY: usize = 8;
const CONTROL_BYTES: usize = 64 * 1024;
const WIRE_CAPACITY: usize = 64;
const WIRE_BYTES: usize = 12 * 1024 * 1024;
const WIRE_CONTROL_CAPACITY: usize = 16;
const WIRE_CONTROL_BYTES: usize = 512 * 1024;
const PIPE_FRAME_CAPACITY: usize = 4;
const INBOUND_CAPACITY: usize = 256;
const INBOUND_BYTES: usize = 4 * 1024 * 1024;
const INBOUND_CONTROL_CAPACITY: usize = 16;
const INBOUND_CONTROL_BYTES: usize = 512 * 1024;
const MAX_PENDING_RPC: usize = 64;
const MAX_PENDING_PERMISSIONS: usize = 4;
const MAX_PERMISSION_TITLE_CHARS: usize = 512;
const MAX_PERMISSION_OPTION_NAME_CHARS: usize = 128;
const MAX_PERMISSION_OPTION_ID_BYTES: usize = 256;
const MAX_PERMISSION_DETAILS: usize = 16;
const MAX_PERMISSION_LOCATIONS: usize = 4;
const MAX_PERMISSION_DETAIL_CHARS: usize = 2048;
const MAX_PERMISSION_REVIEW_CHARS: usize = 8192;
/// The most sessions the link holds at once: as many as a profile may keep live, and the main one.
const MAX_SESSIONS: usize = crate::settings::MAX_LIVE_SESSIONS + 1;
const DEFAULT_SHUTDOWN: Duration = Duration::from_secs(2);
const WRITER_DRAIN_BUDGET: Duration = Duration::from_millis(100);

/// ACP client process and connection behind the typed `AgentLink` contract.
#[derive(Debug)]
pub struct AcpLink {
    shared: Arc<Shared>,
    supervisor: Option<JoinHandle<()>>,
}

impl AcpLink {
    /// Start the idle supervisor thread. No child process is launched until `Outbound::Start`.
    pub fn spawn() -> Result<Self, AgentError> {
        let shared = Arc::new(Shared::new());
        let actor_shared = Arc::clone(&shared);
        let supervisor = thread::Builder::new()
            .name("vtteams-agent".into())
            .spawn(move || supervise(actor_shared))
            .map_err(|source| AgentError::Io {
                operation: IoOperation::Spawn,
                kind: source.kind(),
                source,
            })?;
        Ok(Self {
            shared,
            supervisor: Some(supervisor),
        })
    }

    /// A lock-free stop signal for panic-path integration.
    ///
    /// The caller may set this flag without borrowing the UI queue or taking a connection lock.
    pub fn guard_signal(&self) -> AgentGuardSignal {
        AgentGuardSignal {
            requested: Arc::clone(&self.shared.guard_stop),
            shutdown_budget_ms: Arc::clone(&self.shared.shutdown_budget_ms),
        }
    }
}

impl AgentLink for AcpLink {
    fn request(&mut self, request: Outbound) -> Result<(), AgentError> {
        self.shared.requests.try_push(request)
    }

    fn poll(&mut self, max: usize) -> Vec<Inbound> {
        self.shared.events.drain(max)
    }

    fn shutdown(&mut self, budget: Duration) {
        if self.supervisor.is_none() {
            return;
        }
        self.shared.shutdown_budget_ms.store(
            u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
            Ordering::Release,
        );
        self.shared.guard_stop.store(true, Ordering::Release);
        self.shared.requests.wake();
        if self.wait_done(budget) {
            if let Some(supervisor) = self.supervisor.take() {
                let _ = supervisor.join();
            }
        } else {
            // Do not extend the caller's shutdown budget waiting on a blocked pipe thread.
            self.supervisor.take();
        }
    }
}

impl Drop for AcpLink {
    fn drop(&mut self) {
        self.shutdown(DEFAULT_SHUTDOWN);
    }
}

/// A process-wide stop bit suitable for the panic hook.
#[derive(Clone, Debug)]
pub struct AgentGuardSignal {
    requested: Arc<AtomicBool>,
    shutdown_budget_ms: Arc<AtomicU64>,
}

impl AgentGuardSignal {
    /// Request bounded process cleanup without using the UI or ACP queues.
    pub fn trigger(&self) {
        self.shutdown_budget_ms.store(200, Ordering::Release);
        self.requested.store(true, Ordering::Release);
    }
}

impl AcpLink {
    fn wait_done(&self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        let Ok(mut done) = self.shared.done.lock() else {
            return false;
        };
        while !*done {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let wait = deadline.saturating_duration_since(now);
            let Ok((next, timeout)) = self.shared.done_changed.wait_timeout(done, wait) else {
                return false;
            };
            done = next;
            if timeout.timed_out() && !*done {
                return false;
            }
        }
        true
    }
}

#[derive(Debug)]
struct Shared {
    requests: RequestQueue,
    events: EventQueue,
    guard_stop: Arc<AtomicBool>,
    shutdown_budget_ms: Arc<AtomicU64>,
    done: Mutex<bool>,
    done_changed: Condvar,
}

impl Shared {
    fn new() -> Self {
        Self {
            requests: RequestQueue::new(),
            events: EventQueue::new(),
            guard_stop: Arc::new(AtomicBool::new(false)),
            shutdown_budget_ms: Arc::new(AtomicU64::new(
                u64::try_from(DEFAULT_SHUTDOWN.as_millis()).unwrap_or(u64::MAX),
            )),
            done: Mutex::new(false),
            done_changed: Condvar::new(),
        }
    }

    fn finish(&self) {
        if let Ok(mut done) = self.done.lock() {
            *done = true;
            self.done_changed.notify_all();
        }
    }

    fn shutdown_budget(&self) -> Duration {
        Duration::from_millis(self.shutdown_budget_ms.load(Ordering::Acquire))
    }
}

#[derive(Debug)]
struct QueuedRequest {
    request: Outbound,
    bytes: usize,
    control: bool,
}

#[derive(Debug)]
struct RequestState {
    queue: VecDeque<QueuedRequest>,
    data_count: usize,
    data_bytes: usize,
    control_count: usize,
    control_bytes: usize,
    stopping: bool,
}

#[derive(Debug)]
struct RequestQueue {
    state: Mutex<RequestState>,
    changed: Condvar,
}

impl RequestQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(RequestState {
                queue: VecDeque::new(),
                data_count: 0,
                data_bytes: 0,
                control_count: 0,
                control_bytes: 0,
                stopping: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn try_push(&self, request: Outbound) -> Result<(), AgentError> {
        let control = is_control_request(&request);
        let bytes = request_weight(&request);
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::WouldBlock) => return Err(AgentError::Busy),
            Err(TryLockError::Poisoned(_)) => {
                return Err(AgentError::InvalidState(
                    "agent request queue is unavailable",
                ));
            }
        };
        if state.stopping {
            if matches!(request, Outbound::Stop) {
                return Ok(());
            }
            return Err(AgentError::Stopped);
        }
        let stop = matches!(request, Outbound::Stop);
        if control {
            if !stop
                && (state.control_count >= CONTROL_CAPACITY
                    || state.control_bytes.saturating_add(bytes) > CONTROL_BYTES)
            {
                return Err(AgentError::Busy);
            }
            state.control_count += 1;
            state.control_bytes += bytes;
        } else {
            if state.data_count >= OUTBOUND_CAPACITY
                || state.data_bytes.saturating_add(bytes) > OUTBOUND_BYTES
            {
                return Err(AgentError::Busy);
            }
            state.data_count += 1;
            state.data_bytes += bytes;
        }
        if stop {
            state.stopping = true;
        }
        state.queue.push_back(QueuedRequest {
            request,
            bytes,
            control,
        });
        self.changed.notify_one();
        Ok(())
    }

    fn pop_timeout(&self, timeout: Duration) -> Option<QueuedRequest> {
        let mut state = self.state.lock().ok()?;
        if state.queue.is_empty() {
            let (next, _) = self.changed.wait_timeout(state, timeout).ok()?;
            state = next;
        }
        let queued = state.queue.pop_front()?;
        if queued.control {
            state.control_count = state.control_count.saturating_sub(1);
            state.control_bytes = state.control_bytes.saturating_sub(queued.bytes);
        } else {
            state.data_count = state.data_count.saturating_sub(1);
            state.data_bytes = state.data_bytes.saturating_sub(queued.bytes);
        }
        Some(queued)
    }

    fn drain(&self) -> Vec<QueuedRequest> {
        let Ok(mut state) = self.state.lock() else {
            return Vec::new();
        };
        let drained = state.queue.drain(..).collect::<Vec<_>>();
        state.data_count = 0;
        state.data_bytes = 0;
        state.control_count = 0;
        state.control_bytes = 0;
        drained
    }

    fn wake(&self) {
        self.changed.notify_all();
    }

    fn stop_accepting(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.stopping = true;
            self.changed.notify_all();
        }
    }
}

#[derive(Debug)]
struct QueuedEvent {
    event: Inbound,
    bytes: usize,
    control: bool,
    coalesce: Option<CoalesceKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CoalesceKey {
    session: SessionId,
    turn: u64,
    kind: UpdateKind,
    message_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateKind {
    Message,
    Thought,
    User,
}

#[derive(Debug)]
struct EventState {
    queue: VecDeque<QueuedEvent>,
    data_count: usize,
    data_bytes: usize,
    control_count: usize,
    control_bytes: usize,
}

#[derive(Debug)]
struct EventQueue {
    state: Mutex<EventState>,
}

impl EventQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(EventState {
                queue: VecDeque::new(),
                data_count: 0,
                data_bytes: 0,
                control_count: 0,
                control_bytes: 0,
            }),
        }
    }

    fn push(&self, event: Inbound, coalesce: Option<CoalesceKey>) -> bool {
        let bytes = event_weight(&event);
        let control = is_control_event(&event);
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if let Some(key) = &coalesce
            && let Some(index) = state.queue.len().checked_sub(1)
        {
            let new_bytes = state.queue.get(index).and_then(|last| {
                (last.coalesce.as_ref() == Some(key))
                    .then(|| coalesced_update_weight(&last.event, &event))
                    .flatten()
            });
            if let Some(new_bytes) = new_bytes {
                let added = new_bytes.saturating_sub(state.queue[index].bytes);
                if state.data_bytes.saturating_add(added) > INBOUND_BYTES {
                    return false;
                }
                {
                    let Some(last) = state.queue.get_mut(index) else {
                        return false;
                    };
                    if !append_update(&mut last.event, &event) {
                        return false;
                    }
                    last.bytes = new_bytes;
                }
                state.data_bytes += added;
                return true;
            }
        }
        if control {
            if state.control_count >= INBOUND_CONTROL_CAPACITY
                || state.control_bytes.saturating_add(bytes) > INBOUND_CONTROL_BYTES
            {
                return false;
            }
            state.control_count += 1;
            state.control_bytes += bytes;
        } else {
            if state.data_count >= INBOUND_CAPACITY
                || state.data_bytes.saturating_add(bytes) > INBOUND_BYTES
            {
                return false;
            }
            state.data_count += 1;
            state.data_bytes += bytes;
        }
        state.queue.push_back(QueuedEvent {
            event,
            bytes,
            control,
            coalesce,
        });
        true
    }

    /// Whether the data queue is at least half full, by count or by bytes.
    fn is_filling(&self) -> bool {
        self.state.lock().is_ok_and(|state| {
            state.data_count.saturating_mul(2) >= INBOUND_CAPACITY
                || state.data_bytes.saturating_mul(2) >= INBOUND_BYTES
        })
    }

    fn drain(&self, max: usize) -> Vec<Inbound> {
        let Ok(mut state) = self.state.lock() else {
            return Vec::new();
        };
        let mut events = Vec::with_capacity(max.min(state.queue.len()));
        for _ in 0..max {
            let Some(queued) = state.queue.pop_front() else {
                break;
            };
            if queued.control {
                state.control_count = state.control_count.saturating_sub(1);
                state.control_bytes = state.control_bytes.saturating_sub(queued.bytes);
            } else {
                state.data_count = state.data_count.saturating_sub(1);
                state.data_bytes = state.data_bytes.saturating_sub(queued.bytes);
            }
            events.push(queued.event);
        }
        events
    }
}

fn coalesced_update_weight(previous: &Inbound, next: &Inbound) -> Option<usize> {
    match (previous, next) {
        (
            Inbound::Update {
                session: left_session,
                update:
                    SessionUpdate::AgentMessageChunk {
                        message_id: left_id,
                        text: left,
                    },
            },
            Inbound::Update {
                session: right_session,
                update:
                    SessionUpdate::AgentMessageChunk {
                        message_id: right_id,
                        text: right,
                    },
            },
        )
        | (
            Inbound::Update {
                session: left_session,
                update:
                    SessionUpdate::AgentThoughtChunk {
                        message_id: left_id,
                        text: left,
                    },
            },
            Inbound::Update {
                session: right_session,
                update:
                    SessionUpdate::AgentThoughtChunk {
                        message_id: right_id,
                        text: right,
                    },
            },
        ) if left_session == right_session && left_id == right_id => Some(
            left.len()
                .saturating_add(right.len())
                .saturating_add(left_id.as_ref().map_or(0, String::len))
                .saturating_add(64),
        ),
        _ => None,
    }
}

fn append_update(previous: &mut Inbound, next: &Inbound) -> bool {
    match (previous, next) {
        (
            Inbound::Update {
                session: left_session,
                update:
                    SessionUpdate::AgentMessageChunk {
                        message_id: left_id,
                        text: left,
                    },
            },
            Inbound::Update {
                session: right_session,
                update:
                    SessionUpdate::AgentMessageChunk {
                        message_id: right_id,
                        text: right,
                    },
            },
        )
        | (
            Inbound::Update {
                session: left_session,
                update:
                    SessionUpdate::AgentThoughtChunk {
                        message_id: left_id,
                        text: left,
                    },
            },
            Inbound::Update {
                session: right_session,
                update:
                    SessionUpdate::AgentThoughtChunk {
                        message_id: right_id,
                        text: right,
                    },
            },
        ) if left_session == right_session && left_id == right_id => {
            left.push_str(right);
            true
        }
        _ => false,
    }
}

fn is_control_request(request: &Outbound) -> bool {
    matches!(
        request,
        Outbound::Cancel { .. } | Outbound::Reply { .. } | Outbound::Stop
    )
}

fn is_control_event(event: &Inbound) -> bool {
    matches!(
        event,
        Inbound::Initialized(_)
            | Inbound::SessionOpened { .. }
            | Inbound::SessionConfig { .. }
            | Inbound::SessionMode { .. }
            | Inbound::LoadFailed { .. }
            | Inbound::NeedsReply { .. }
            | Inbound::PromptFinished { .. }
            | Inbound::Failed(_)
            | Inbound::Exited { .. }
            | Inbound::Notice { .. }
    )
}

fn request_weight(request: &Outbound) -> usize {
    match request {
        Outbound::Start(launch) => {
            launch.program.as_os_str().len()
                + launch.cwd.as_os_str().len()
                + launch.args.iter().map(|arg| arg.len()).sum::<usize>()
                + 64
        }
        Outbound::NewSession(session) => session.cwd.as_os_str().len().saturating_add(128),
        Outbound::Prompt {
            text, attachments, ..
        } => attachments
            .iter()
            .map(attachment_weight)
            .fold(text.len().saturating_add(128), usize::saturating_add),
        Outbound::Configure { .. } => 256,
        Outbound::Reply { result, .. } => match result {
            PermissionResult::Selected { option_id } => option_id.len().saturating_add(128),
            PermissionResult::Cancelled => 128,
        },
        Outbound::Cancel { .. } | Outbound::CloseSession { .. } | Outbound::Stop => 128,
    }
}

/// About how many bytes an attachment adds to a prompt frame: a picture's base64, or a link's address and name.
fn attachment_weight(attachment: &PromptAttachment) -> usize {
    match attachment {
        PromptAttachment::Image { data, .. } => {
            data.len().div_ceil(3).saturating_mul(4).saturating_add(64)
        }
        PromptAttachment::Link { uri, name, .. } => {
            uri.len().saturating_add(name.len()).saturating_add(96)
        }
    }
}

/// The content blocks of a prompt: its text (left out when empty and there are attachments), then each attachment in
/// order, as ACP spells them (`image` with base64 `data`, `resource_link` with `uri`, `name` and `size`).
fn prompt_blocks(text: &str, attachments: &[PromptAttachment]) -> Vec<Value> {
    let mut blocks = Vec::with_capacity(attachments.len() + 1);
    if !text.is_empty() || attachments.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    for attachment in attachments {
        blocks.push(match attachment {
            PromptAttachment::Image { mime, data } => json!({
                "type": "image",
                "mimeType": mime,
                "data": crate::clipboard::base64(data),
            }),
            PromptAttachment::Link { uri, name, size } => {
                let mut link = json!({ "type": "resource_link", "uri": uri, "name": name });
                if let Some(size) = size {
                    link["size"] = json!(size);
                }
                link
            }
        });
    }
    blocks
}

fn event_weight(event: &Inbound) -> usize {
    match event {
        Inbound::Update { update, .. } => match update {
            SessionUpdate::AgentMessageChunk { message_id, text }
            | SessionUpdate::AgentThoughtChunk { message_id, text }
            | SessionUpdate::UserMessageChunk { message_id, text } => {
                text.len() + message_id.as_ref().map_or(0, String::len) + 64
            }
            SessionUpdate::ToolCall { id, title, .. } => {
                id.len() + title.as_ref().map_or(0, String::len) + 64
            }
            SessionUpdate::SessionUpdated { .. } => 64,
        },
        Inbound::NeedsReply { permission, .. } => {
            permission.title.len()
                + permission
                    .options
                    .iter()
                    .map(|option| option.id.len() + option.name.len())
                    .sum::<usize>()
                + 128
        }
        Inbound::Notice { title, .. } => title.len() + 128,
        _ => 256,
    }
}

enum PipeEvent {
    Frame(Vec<u8>),
    StdoutClosed,
    Error(AgentError),
}

struct WireFrame {
    bytes: Vec<u8>,
    control: bool,
}

#[derive(Default)]
struct WireState {
    queue: VecDeque<WireFrame>,
    data_count: usize,
    data_bytes: usize,
    control_count: usize,
    control_bytes: usize,
    in_flight: bool,
    closed: bool,
}

struct WireQueue {
    state: Mutex<WireState>,
    changed: Condvar,
    drained: Condvar,
}

impl WireQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(WireState::default()),
            changed: Condvar::new(),
            drained: Condvar::new(),
        }
    }

    fn try_push(&self, bytes: Vec<u8>, control: bool) -> Result<(), AgentError> {
        if bytes.len() > MAX_OUTBOUND_FRAME_BYTES + 1 {
            return Err(AgentError::Busy);
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| AgentError::InvalidState("agent stdin queue is unavailable"))?;
        if state.closed {
            return Err(AgentError::Stopped);
        }
        if control {
            if state.control_count >= WIRE_CONTROL_CAPACITY
                || state.control_bytes.saturating_add(bytes.len()) > WIRE_CONTROL_BYTES
            {
                return Err(AgentError::Busy);
            }
            state.control_count += 1;
            state.control_bytes += bytes.len();
        } else {
            if state.data_count >= WIRE_CAPACITY
                || state.data_bytes.saturating_add(bytes.len()) > WIRE_BYTES
            {
                return Err(AgentError::Busy);
            }
            state.data_count += 1;
            state.data_bytes += bytes.len();
        }
        state.queue.push_back(WireFrame { bytes, control });
        self.changed.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<WireFrame> {
        let mut state = self.state.lock().ok()?;
        loop {
            if let Some(frame) = state.queue.pop_front() {
                state.in_flight = true;
                if frame.control {
                    state.control_count = state.control_count.saturating_sub(1);
                    state.control_bytes = state.control_bytes.saturating_sub(frame.bytes.len());
                } else {
                    state.data_count = state.data_count.saturating_sub(1);
                    state.data_bytes = state.data_bytes.saturating_sub(frame.bytes.len());
                }
                return Some(frame);
            }
            if state.closed {
                return None;
            }
            state = self.changed.wait(state).ok()?;
        }
    }

    fn close_and_discard(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.queue.clear();
            state.data_count = 0;
            state.data_bytes = 0;
            state.control_count = 0;
            state.control_bytes = 0;
            state.closed = true;
            self.changed.notify_all();
            self.drained.notify_all();
        }
    }

    fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            self.changed.notify_all();
        }
    }

    fn finished_frame(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.in_flight = false;
            self.drained.notify_all();
        }
    }

    fn wait_drained(&self, budget: Duration) {
        let deadline = Instant::now() + budget;
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        while !state.queue.is_empty() || state.in_flight {
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let Ok((next, timeout)) = self
                .drained
                .wait_timeout(state, deadline.saturating_duration_since(now))
            else {
                return;
            };
            state = next;
            if timeout.timed_out() {
                return;
            }
        }
    }
}

struct ProcessRuntime {
    guard: AgentGuard,
    wire: Arc<WireQueue>,
    pipe_events: mpsc::Receiver<PipeEvent>,
    stderr_bytes: Arc<AtomicU64>,
    _tasks: Vec<JoinHandle<()>>,
}

impl ProcessRuntime {
    fn spawn(launch: &Launch) -> Result<Self, AgentError> {
        let (mut guard, pipes) = AgentGuard::spawn(launch)?;
        let (pipe_sender, pipe_events) = mpsc::sync_channel(PIPE_FRAME_CAPACITY);
        let wire = Arc::new(WireQueue::new());
        let stderr_bytes = Arc::new(AtomicU64::new(0));
        let mut tasks = Vec::with_capacity(3);

        let stdout_sender = pipe_sender.clone();
        tasks.push(
            thread::Builder::new()
                .name("vtteams-agent-stdout".into())
                .spawn(move || read_stdout(pipes.stdout, stdout_sender))
                .map_err(|source| AgentError::Io {
                    operation: IoOperation::Spawn,
                    kind: source.kind(),
                    source,
                })?,
        );

        let stderr_count = Arc::clone(&stderr_bytes);
        let stderr_sender = pipe_sender.clone();
        tasks.push(
            thread::Builder::new()
                .name("vtteams-agent-stderr".into())
                .spawn(move || drain_stderr(pipes.stderr, stderr_count, stderr_sender))
                .map_err(|source| AgentError::Io {
                    operation: IoOperation::Spawn,
                    kind: source.kind(),
                    source,
                })?,
        );

        let writer_wire = Arc::clone(&wire);
        let writer_sender = pipe_sender;
        tasks.push(
            thread::Builder::new()
                .name("vtteams-agent-stdin".into())
                .spawn(move || write_stdin(pipes.stdin, writer_wire, writer_sender))
                .map_err(|source| AgentError::Io {
                    operation: IoOperation::Spawn,
                    kind: source.kind(),
                    source,
                })?,
        );
        // If a thread could not be created, the local guard kills and reaps the process.
        let _ = guard.try_wait();
        Ok(Self {
            guard,
            wire,
            pipe_events,
            stderr_bytes,
            _tasks: tasks,
        })
    }

    fn send_json(&self, value: Value, control: bool) -> Result<(), AgentError> {
        let mut bytes =
            serde_json::to_vec(&value).map_err(|_| AgentError::Protocol { code: None })?;
        if bytes.len() > MAX_OUTBOUND_FRAME_BYTES {
            return Err(AgentError::Busy);
        }
        bytes.push(b'\n');
        self.wire.try_push(bytes, control)
    }

    fn stop(mut self, budget: Duration) -> Option<i32> {
        let started = Instant::now();
        self.wire.close();
        self.wire.wait_drained(WRITER_DRAIN_BUDGET.min(budget));
        let remaining = budget.saturating_sub(started.elapsed());
        let code = self.guard.shutdown(remaining);
        // Only the size: what an agent writes to stderr can quote the conversation.
        log::info!(
            "assistant: process stopped (exit code {code:?}, {} byte(s) on stderr)",
            self.stderr_bytes.load(Ordering::Relaxed)
        );
        code
    }
}

fn read_stdout(mut stdout: impl Read, sender: mpsc::SyncSender<PipeEvent>) {
    let mut reader = BufReader::new(&mut stdout);
    loop {
        match read_bounded_frame(&mut reader) {
            Ok(Some(frame)) => {
                if sender.send(PipeEvent::Frame(frame)).is_err() {
                    return;
                }
            }
            Ok(None) => {
                let _ = sender.send(PipeEvent::StdoutClosed);
                return;
            }
            Err(source) => {
                let _ = sender.send(PipeEvent::Error(AgentError::Io {
                    operation: IoOperation::ReadStdout,
                    kind: source.kind(),
                    source,
                }));
                return;
            }
        }
    }
}

fn read_bounded_frame(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if frame.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ACP frame ended without a newline",
            ));
        }
        let through_newline = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |position| position + 1);
        let body_len = if available.get(through_newline.saturating_sub(1)) == Some(&b'\n') {
            through_newline - 1
        } else {
            through_newline
        };
        if frame.len().saturating_add(body_len) > MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ACP frame exceeds the configured limit",
            ));
        }
        frame.extend_from_slice(&available[..body_len]);
        let complete = available.get(through_newline.saturating_sub(1)) == Some(&b'\n');
        reader.consume(through_newline);
        if complete {
            if frame.last() == Some(&b'\r') {
                frame.pop();
            }
            return Ok(Some(frame));
        }
    }
}

fn drain_stderr(mut stderr: impl Read, count: Arc<AtomicU64>, sender: mpsc::SyncSender<PipeEvent>) {
    let mut buffer = [0u8; 8192];
    loop {
        match stderr.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => {
                count.fetch_add(u64::try_from(read).unwrap_or(u64::MAX), Ordering::Relaxed);
            }
            Err(source) => {
                let _ = sender.send(PipeEvent::Error(AgentError::Io {
                    operation: IoOperation::ReadStderr,
                    kind: source.kind(),
                    source,
                }));
                return;
            }
        }
    }
}

fn write_stdin(mut stdin: impl Write, wire: Arc<WireQueue>, sender: mpsc::SyncSender<PipeEvent>) {
    while let Some(frame) = wire.pop() {
        let result = stdin.write_all(&frame.bytes).and_then(|()| stdin.flush());
        wire.finished_frame();
        if let Err(source) = result {
            let _ = sender.send(PipeEvent::Error(AgentError::Io {
                operation: IoOperation::WriteStdin,
                kind: source.kind(),
                source,
            }));
            return;
        }
    }
}

#[derive(Clone)]
struct AuthMethod {
    id: String,
    name: String,
    agent_driven: bool,
}

#[derive(Debug)]
enum Pending {
    Initialize,
    NewSession(SessionId),
    /// A `session/load` of an earlier session, whose history arrives as updates before the answer.
    LoadSession(SessionId),
    /// A `session/set_config_option` for the model or the effort of a session being set up.
    SetOption {
        session: SessionId,
        what: &'static str,
    },
    Prompt {
        session: SessionId,
        turn: u64,
    },
    /// A `session/close`. The session is forgotten here when the request goes out, so the answer changes nothing.
    CloseSession,
}

#[derive(Debug)]
struct ActivePrompt {
    rpc_id: u64,
    turn: u64,
    started: Instant,
    /// How the answer and the thinking arrived, for the debug log: counts and times, never text.
    message: StreamStats,
    thought: StreamStats,
}

/// How the chunks of one kind of a turn arrived: how many, how many bytes, when the first and the last came (since the
/// prompt was sent) and the longest wait between two. It tells a reply that streamed from one that came in one piece.
#[derive(Debug, Default, Clone, Copy)]
struct StreamStats {
    chunks: u32,
    bytes: usize,
    first: Option<Duration>,
    last: Option<Duration>,
    longest_gap: Duration,
}

impl StreamStats {
    fn record(&mut self, bytes: usize, at: Duration) {
        if let Some(last) = self.last {
            self.longest_gap = self.longest_gap.max(at.saturating_sub(last));
        }
        self.first.get_or_insert(at);
        self.last = Some(at);
        self.chunks = self.chunks.saturating_add(1);
        self.bytes = self.bytes.saturating_add(bytes);
    }

    /// One line for the debug log, or `None` when nothing of this kind came.
    fn describe(&self, what: &str) -> Option<String> {
        let (first, last) = (self.first?, self.last?);
        Some(format!(
            "{} {what} chunk(s), {} byte(s), first after {} ms, last after {} ms, longest wait between two {} ms",
            self.chunks,
            self.bytes,
            first.as_millis(),
            last.as_millis(),
            self.longest_gap.as_millis()
        ))
    }
}

#[derive(Debug)]
struct PermissionPending {
    session: SessionId,
    option_ids: HashSet<String>,
    wire_id: Value,
}

struct AcpState {
    runtime: Option<ProcessRuntime>,
    started: bool,
    initialized: bool,
    supports_close: bool,
    /// The agent advertised `loadSession`.
    supports_load: bool,
    auth_methods: Vec<AuthMethod>,
    next_rpc_id: u64,
    next_turn_id: u64,
    next_permission_id: u64,
    generation: u64,
    pending: HashMap<u64, Pending>,
    sessions: HashMap<SessionId, String>,
    reverse_sessions: HashMap<String, SessionId>,
    prompts: HashMap<SessionId, ActivePrompt>,
    /// Sessions waiting for their model and effort, from `session/new` until the last answer.
    setup: HashMap<SessionId, SessionSetup>,
    /// Each open session's config options as the agent last listed them, for changing a setting later.
    options: HashMap<SessionId, Value>,
    permissions: HashMap<u64, PermissionPending>,
    settled_permissions: VecDeque<u64>,
    deferred: VecDeque<Outbound>,
    deferred_bytes: usize,
}

impl AcpState {
    fn new() -> Self {
        Self {
            runtime: None,
            started: false,
            initialized: false,
            supports_close: false,
            supports_load: false,
            auth_methods: Vec::new(),
            next_rpc_id: 1,
            next_turn_id: 1,
            next_permission_id: 1,
            generation: 1,
            pending: HashMap::new(),
            sessions: HashMap::new(),
            reverse_sessions: HashMap::new(),
            prompts: HashMap::new(),
            setup: HashMap::new(),
            options: HashMap::new(),
            permissions: HashMap::new(),
            settled_permissions: VecDeque::new(),
            deferred: VecDeque::new(),
            deferred_bytes: 0,
        }
    }

    fn alloc_id(&mut self) -> Result<u64, AgentError> {
        if self.pending.len() >= MAX_PENDING_RPC {
            return Err(AgentError::Busy);
        }
        let id = self.next_rpc_id;
        self.next_rpc_id = self.next_rpc_id.checked_add(1).ok_or(AgentError::Busy)?;
        Ok(id)
    }

    fn alloc_permission_id(&mut self) -> Result<u64, AgentError> {
        let id = self.next_permission_id;
        self.next_permission_id = self
            .next_permission_id
            .checked_add(1)
            .ok_or(AgentError::Busy)?;
        Ok(id)
    }
}

fn supervise(shared: Arc<Shared>) {
    let mut state = AcpState::new();
    let mut stopping = false;
    loop {
        if shared.guard_stop.load(Ordering::Acquire) {
            stopping = true;
        }
        if stopping {
            shared.requests.stop_accepting();
            settle_unstarted(&shared, &mut state);
            let code = if state.runtime.is_some() {
                graceful_protocol_stop(&mut state);
                state
                    .runtime
                    .take()
                    .and_then(|runtime| runtime.stop(shared.shutdown_budget()))
            } else {
                None
            };
            settle_pending_exit(&shared, &mut state);
            let _ = shared.events.push(Inbound::Exited { code }, None);
            shared.finish();
            return;
        }

        // A session being loaded replays its whole history at once. The pipe is left unread while the host's queue
        // is half full, so a long history waits in the pipe and cannot overflow the queue and fail the connection.
        let hold_replay = shared.events.is_filling()
            && state
                .pending
                .values()
                .any(|pending| matches!(pending, Pending::LoadSession(_)));
        if let Some(runtime) = state.runtime.as_mut().filter(|_| !hold_replay) {
            match runtime.pipe_events.try_recv() {
                Ok(PipeEvent::Frame(frame)) => {
                    if let Err(error) = handle_frame(&shared, &mut state, &frame) {
                        let _ = shared.events.push(Inbound::Failed(error), None);
                        stopping = true;
                    }
                }
                Ok(PipeEvent::StdoutClosed) => {
                    // A closed ACP stream is terminal. Cleanup runs before the direct child is
                    // reported as exited, and does not let stderr become retained content.
                    stopping = true;
                }
                Ok(PipeEvent::Error(error)) => {
                    let _ = shared.events.push(Inbound::Failed(error), None);
                    stopping = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    stopping = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if !stopping {
                let child_status = state
                    .runtime
                    .as_mut()
                    .map(|runtime| runtime.guard.try_wait());
                if let Some(child_status) = child_status {
                    match child_status {
                        Ok(Some(code)) => {
                            if let Some(runtime) = state.runtime.as_ref() {
                                runtime.wire.close_and_discard();
                            }
                            drain_buffered_frames(&shared, &mut state);
                            let _ = shared
                                .events
                                .push(Inbound::Failed(AgentError::Exited), None);
                            settle_pending_exit(&shared, &mut state);
                            let _ = shared.events.push(Inbound::Exited { code }, None);
                            state.runtime.take();
                            shared.finish();
                            return;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            let _ = shared.events.push(Inbound::Failed(error), None);
                            stopping = true;
                        }
                    }
                }
            }
        }

        if let Some(queued) = shared.requests.pop_timeout(Duration::from_millis(10)) {
            if matches!(queued.request, Outbound::Stop) {
                stopping = true;
                continue;
            }
            if !state.started {
                match queued.request {
                    Outbound::Start(launch) => {
                        state.started = true;
                        // The program's file name and the argument count only: arguments and the working
                        // directory can hold paths, names and tokens.
                        log::info!(
                            "assistant: starting {} ({} argument(s))",
                            launch
                                .program
                                .file_name()
                                .map_or_else(String::new, |name| name
                                    .to_string_lossy()
                                    .into_owned()),
                            launch.args.len()
                        );
                        match ProcessRuntime::spawn(&launch) {
                            Ok(runtime) => {
                                state.runtime = Some(runtime);
                                if let Err(error) = send_initialize(&mut state) {
                                    let _ = shared.events.push(Inbound::Failed(error), None);
                                    stopping = true;
                                }
                            }
                            Err(error) => {
                                let _ = shared.events.push(Inbound::Failed(error), None);
                                settle_unstarted(&shared, &mut state);
                                shared.finish();
                                return;
                            }
                        }
                    }
                    _ => {
                        let _ = shared.events.push(
                            Inbound::Failed(AgentError::InvalidState("agent has not started")),
                            None,
                        );
                    }
                }
            } else if !state.initialized {
                let bytes = request_weight(&queued.request);
                if state.deferred.len() >= MAX_PENDING_RPC
                    || state.deferred_bytes.saturating_add(bytes) > OUTBOUND_BYTES
                {
                    let _ = shared.events.push(Inbound::Failed(AgentError::Busy), None);
                } else {
                    state.deferred_bytes += bytes;
                    state.deferred.push_back(queued.request);
                }
            } else if let Err(error) = handle_outbound(&shared, &mut state, queued.request) {
                let _ = shared.events.push(Inbound::Failed(error), None);
            }
        }
    }
}

fn drain_buffered_frames(shared: &Shared, state: &mut AcpState) {
    let deadline = Instant::now() + Duration::from_millis(100);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        let received = match state.runtime.as_ref() {
            Some(runtime) => runtime.pipe_events.recv_timeout(remaining),
            None => return,
        };
        match received {
            Ok(PipeEvent::Frame(frame)) => {
                if let Err(error) = handle_frame(shared, state, &frame) {
                    let _ = shared.events.push(Inbound::Failed(error), None);
                }
            }
            Ok(PipeEvent::Error(error)) => {
                let _ = shared.events.push(Inbound::Failed(error), None);
            }
            Ok(PipeEvent::StdoutClosed)
            | Err(mpsc::RecvTimeoutError::Timeout)
            | Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn settle_unstarted(shared: &Shared, state: &mut AcpState) {
    if !shared.requests.drain().is_empty() || !state.deferred.is_empty() {
        let _ = shared
            .events
            .push(Inbound::Failed(AgentError::Stopped), None);
    }
    state.deferred.clear();
    state.deferred_bytes = 0;
}

fn settle_pending_exit(shared: &Shared, state: &mut AcpState) {
    let sessions = state.prompts.keys().copied().collect::<Vec<_>>();
    for session in sessions {
        state.prompts.remove(&session);
        let _ = shared.events.push(
            Inbound::PromptFinished {
                session,
                stop: PromptStop::Cancelled,
            },
            None,
        );
    }
    state.pending.clear();
    state.permissions.clear();
}

fn graceful_protocol_stop(state: &mut AcpState) {
    if let Some(runtime) = state.runtime.as_ref() {
        for (_, permission) in std::mem::take(&mut state.permissions) {
            let _ =
                send_permission_response(runtime, permission.wire_id, PermissionResult::Cancelled);
        }
        let active = state.prompts.keys().copied().collect::<Vec<_>>();
        for session in active {
            if let Some(remote) = state.sessions.get(&session) {
                let _ = runtime.send_json(
                    json!({
                        "jsonrpc": "2.0",
                        "method": "session/cancel",
                        "params": { "sessionId": remote }
                    }),
                    true,
                );
            }
        }
        if state.supports_close {
            for remote in state.sessions.values() {
                let id = state.next_rpc_id;
                let _ = runtime.send_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/close",
                        "params": { "sessionId": remote }
                    }),
                    true,
                );
                // An answer with no request waiting is a protocol error, so each one is expected.
                state.pending.insert(id, Pending::CloseSession);
                state.next_rpc_id = state.next_rpc_id.saturating_add(1);
            }
        }
    }
}

fn send_initialize(state: &mut AcpState) -> Result<(), AgentError> {
    let id = state.alloc_id()?;
    let runtime = state
        .runtime
        .as_ref()
        .ok_or(AgentError::InvalidState("agent process is unavailable"))?;
    let request = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientInfo": {
                "name": "vtteams",
                "title": "vtteams",
                "version": env!("CARGO_PKG_VERSION")
            },
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
                "auth": { "terminal": false }
            }
        }
    });
    runtime.send_json(request, false)?;
    state.pending.insert(id, Pending::Initialize);
    Ok(())
}

fn handle_outbound(
    shared: &Shared,
    state: &mut AcpState,
    request: Outbound,
) -> Result<(), AgentError> {
    match request {
        Outbound::Start(_) => Err(AgentError::InvalidState("agent already started")),
        Outbound::NewSession(NewSession {
            local_id,
            cwd,
            mcp_servers,
            model,
            effort,
            mode,
            directories,
            restore,
        }) => {
            if state.sessions.contains_key(&local_id)
                || state.pending.values().any(|pending| {
                    matches!(pending, Pending::NewSession(id) | Pending::LoadSession(id) if *id == local_id)
                })
            {
                return Err(AgentError::InvalidState(
                    "local agent session already exists",
                ));
            }
            if state.sessions.len()
                + state
                    .pending
                    .values()
                    .filter(|pending| {
                        matches!(pending, Pending::NewSession(_) | Pending::LoadSession(_))
                    })
                    .count()
                >= MAX_SESSIONS
            {
                return Err(AgentError::Busy);
            }
            if !cwd.is_absolute() {
                return Err(AgentError::InvalidState("ACP session cwd must be absolute"));
            }
            let cwd = cwd.to_str().ok_or(AgentError::InvalidState(
                "ACP session cwd is not valid text",
            ))?;
            let mcp_servers = mcp_servers
                .into_iter()
                .map(|server| {
                    let command = server.command.to_str().ok_or(AgentError::InvalidState(
                        "MCP server command is not valid text",
                    ))?;
                    let args = server
                        .args
                        .iter()
                        .map(|arg| {
                            arg.to_str().ok_or(AgentError::InvalidState(
                                "MCP server argument is not valid text",
                            ))
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let env = server
                        .env
                        .iter()
                        .map(|(name, value)| {
                            Ok(json!({
                                "name": name.to_str().ok_or(AgentError::InvalidState(
                                    "MCP server environment name is not valid text",
                                ))?,
                                "value": value.to_str().ok_or(AgentError::InvalidState(
                                    "MCP server environment value is not valid text",
                                ))?
                            }))
                        })
                        .collect::<Result<Vec<_>, AgentError>>()?;
                    Ok(json!({
                        "name": server.name,
                        "command": command,
                        "args": args,
                        "env": env
                    }))
                })
                .collect::<Result<Vec<_>, AgentError>>()?;
            let id = state.alloc_id()?;
            let runtime = state
                .runtime
                .as_ref()
                .ok_or(AgentError::InvalidState("agent process is unavailable"))?;
            // An agent that cannot load an earlier session is given a new one instead: the host sees a different id.
            let restore = restore.filter(|_| {
                if !state.supports_load {
                    log::info!("assistant: the agent cannot load sessions; opening a new one");
                }
                state.supports_load
            });
            if let Some(remote) = restore {
                // The agent replays the history as updates before it answers, so the session must be known first.
                if remote.is_empty()
                    || remote.len() > 256
                    || remote.chars().any(char::is_control)
                    || state.reverse_sessions.contains_key(&remote)
                {
                    return Err(AgentError::InvalidState("unusable agent session id"));
                }
                runtime.send_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/load",
                        "params": session_params(json!({ "sessionId": remote, "cwd": cwd, "mcpServers": mcp_servers }), &directories)
                    }),
                    false,
                )?;
                log::info!("assistant: loading session {local_id:?}");
                state.sessions.insert(local_id, remote.clone());
                state.reverse_sessions.insert(remote, local_id);
                state.pending.insert(id, Pending::LoadSession(local_id));
            } else {
                runtime.send_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/new",
                        "params": session_params(json!({ "cwd": cwd, "mcpServers": mcp_servers }), &directories)
                    }),
                    false,
                )?;
                state.pending.insert(id, Pending::NewSession(local_id));
            }
            if model.is_some() || effort.is_some() || mode.is_some() {
                state.setup.insert(
                    local_id,
                    SessionSetup {
                        model,
                        effort,
                        mode,
                        options: Value::Null,
                        announce: true,
                    },
                );
            }
            Ok(())
        }
        Outbound::Configure {
            session,
            model,
            effort,
            mode,
        } => {
            let options = state.options.get(&session).cloned().unwrap_or(Value::Null);
            let setup = SessionSetup {
                model,
                effort,
                mode,
                options,
                announce: false,
            };
            run_setup(shared, state, session, setup)
        }
        Outbound::Prompt {
            session,
            text,
            attachments,
        } => {
            let remote = state
                .sessions
                .get(&session)
                .ok_or(AgentError::InvalidState("unknown local agent session"))?
                .clone();
            if state.prompts.contains_key(&session) {
                return Err(AgentError::Busy);
            }
            let weight = attachments
                .iter()
                .map(attachment_weight)
                .fold(text.len().saturating_add(512), usize::saturating_add);
            if weight > MAX_OUTBOUND_FRAME_BYTES {
                return Err(AgentError::Busy);
            }
            let id = state.alloc_id()?;
            let turn = state.next_turn_id;
            state.next_turn_id = state.next_turn_id.checked_add(1).ok_or(AgentError::Busy)?;
            let runtime = state
                .runtime
                .as_ref()
                .ok_or(AgentError::InvalidState("agent process is unavailable"))?;
            runtime.send_json(
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/prompt",
                    "params": {
                        "sessionId": remote,
                        "prompt": prompt_blocks(&text, &attachments)
                    }
                }),
                false,
            )?;
            log::debug!(
                "assistant: session {session:?} turn {turn} prompt sent ({} byte(s), {} picture(s), {} file link(s))",
                text.len(),
                attachments
                    .iter()
                    .filter(|a| matches!(a, PromptAttachment::Image { .. }))
                    .count(),
                attachments
                    .iter()
                    .filter(|a| matches!(a, PromptAttachment::Link { .. }))
                    .count()
            );
            state.pending.insert(id, Pending::Prompt { session, turn });
            state.prompts.insert(
                session,
                ActivePrompt {
                    rpc_id: id,
                    turn,
                    started: Instant::now(),
                    message: StreamStats::default(),
                    thought: StreamStats::default(),
                },
            );
            Ok(())
        }
        Outbound::Cancel { session } => {
            let Some(remote) = state.sessions.get(&session).cloned() else {
                return Err(AgentError::InvalidState("unknown local agent session"));
            };
            // The shared request queue is FIFO: a queued cancellation cannot overtake its prompt.
            for (id, wire_id) in state
                .permissions
                .iter()
                .filter(|(_, permission)| permission.session == session)
                .map(|(id, permission)| (*id, permission.wire_id.clone()))
                .collect::<Vec<_>>()
            {
                if let Some(runtime) = state.runtime.as_ref() {
                    send_permission_response(runtime, wire_id, PermissionResult::Cancelled)?;
                }
                state.permissions.remove(&id);
                remember_settled(state, id);
            }
            let runtime = state
                .runtime
                .as_ref()
                .ok_or(AgentError::InvalidState("agent process is unavailable"))?;
            runtime.send_json(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/cancel",
                    "params": { "sessionId": remote }
                }),
                true,
            )
        }
        Outbound::Reply { request, result } => {
            if request.generation() != state.generation {
                return Err(AgentError::InvalidState(
                    "permission request belongs to another process",
                ));
            }
            let id = request.id();
            if state.settled_permissions.contains(&id) {
                return Ok(());
            }
            let Some(permission) = state.permissions.get(&id) else {
                return Err(AgentError::InvalidState("unknown ACP permission request"));
            };
            if let PermissionResult::Selected { option_id } = &result
                && !permission.option_ids.contains(option_id)
            {
                return Err(AgentError::InvalidState(
                    "permission option was not advertised",
                ));
            }
            let wire_id = permission.wire_id.clone();
            let runtime = state
                .runtime
                .as_ref()
                .ok_or(AgentError::InvalidState("agent process is unavailable"))?;
            send_permission_response(runtime, wire_id, result)?;
            state.permissions.remove(&id);
            remember_settled(state, id);
            Ok(())
        }
        Outbound::CloseSession { session } => {
            if !state.supports_close {
                return Err(AgentError::InvalidState("the agent cannot close sessions"));
            }
            if state.prompts.contains_key(&session) {
                return Err(AgentError::InvalidState("the session has a prompt running"));
            }
            let remote = state
                .sessions
                .get(&session)
                .ok_or(AgentError::InvalidState("unknown local agent session"))?
                .clone();
            // A question the session had put to the person goes unanswered with it.
            for (id, wire_id) in state
                .permissions
                .iter()
                .filter(|(_, permission)| permission.session == session)
                .map(|(id, permission)| (*id, permission.wire_id.clone()))
                .collect::<Vec<_>>()
            {
                if let Some(runtime) = state.runtime.as_ref() {
                    send_permission_response(runtime, wire_id, PermissionResult::Cancelled)?;
                }
                state.permissions.remove(&id);
                remember_settled(state, id);
            }
            let id = state.alloc_id()?;
            let runtime = state
                .runtime
                .as_ref()
                .ok_or(AgentError::InvalidState("agent process is unavailable"))?;
            runtime.send_json(
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/close",
                    "params": { "sessionId": remote }
                }),
                false,
            )?;
            // Forgotten as the request goes out: the agent's own updates for it from here on name no session we have.
            state.sessions.remove(&session);
            state.reverse_sessions.remove(&remote);
            state.setup.remove(&session);
            state.options.remove(&session);
            state.pending.insert(id, Pending::CloseSession);
            log::info!("assistant: session {session:?} closed");
            Ok(())
        }
        Outbound::Stop => Ok(()),
    }
}

fn send_permission_response(
    runtime: &ProcessRuntime,
    id: Value,
    result: PermissionResult,
) -> Result<(), AgentError> {
    let outcome = match result {
        PermissionResult::Selected { option_id } => json!({
            "outcome": { "outcome": "selected", "optionId": option_id }
        }),
        PermissionResult::Cancelled => {
            json!({ "outcome": { "outcome": "cancelled" } })
        }
    };
    runtime.send_json(
        json!({ "jsonrpc": "2.0", "id": id, "result": outcome }),
        true,
    )
}

fn remember_settled(state: &mut AcpState, id: u64) {
    state.settled_permissions.push_back(id);
    while state.settled_permissions.len() > 128 {
        state.settled_permissions.pop_front();
    }
}

fn handle_frame(shared: &Shared, state: &mut AcpState, frame: &[u8]) -> Result<(), AgentError> {
    let value: Value =
        serde_json::from_slice(frame).map_err(|_| AgentError::Protocol { code: None })?;
    if value.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(AgentError::Protocol { code: None });
    }
    if value.get("method").and_then(Value::as_str).is_some() {
        if value.get("id").is_some() {
            return handle_server_request(shared, state, &value);
        }
        return handle_notification(shared, state, &value);
    }
    handle_response(shared, state, &value)
}

fn handle_response(shared: &Shared, state: &mut AcpState, value: &Value) -> Result<(), AgentError> {
    let id = value
        .get("id")
        .and_then(Value::as_u64)
        .ok_or(AgentError::Protocol { code: None })?;
    let pending = state
        .pending
        .remove(&id)
        .ok_or(AgentError::Protocol { code: None })?;
    if let Some(error) = value.get("error") {
        let code = error.get("code").and_then(Value::as_i64);
        if code == Some(-32000) {
            emit_auth_notice(shared, state, pending_session(&pending));
        }
        let failure = AgentError::Protocol { code };
        log::warn!(
            "assistant: the agent refused {} (code {code:?})",
            match &pending {
                Pending::Initialize => "initialize",
                Pending::NewSession(_) => "session/new",
                Pending::LoadSession(_) => "session/load",
                Pending::SetOption { .. } => "session/set_config_option",
                Pending::Prompt { .. } => "session/prompt",
                Pending::CloseSession => "session/close",
            }
        );
        match pending {
            Pending::Initialize => return Err(failure),
            // Nothing waits on it: the agent keeps the session until it ends, which is all a refusal means.
            Pending::CloseSession => {}
            Pending::NewSession(local_id) => {
                state.setup.remove(&local_id);
                let _ = shared.events.push(Inbound::Failed(failure), None);
            }
            Pending::LoadSession(local_id) => {
                // The agent no longer has the session, or will not load it. Nothing opened; the host starts a new one.
                state.setup.remove(&local_id);
                if let Some(remote) = state.sessions.remove(&local_id) {
                    state.reverse_sessions.remove(&remote);
                }
                let _ = shared.events.push(Inbound::LoadFailed { local_id }, None);
            }
            Pending::SetOption { session, what } => {
                // The session still works with the agent's own default, so say so and carry on.
                let _ = shared.events.push(
                    Inbound::Notice {
                        session: Some(session),
                        title: format!(
                            "the assistant did not accept the requested {what}; using its default"
                        ),
                    },
                    None,
                );
                if let Some(setup) = state.setup.remove(&session) {
                    run_setup(shared, state, session, setup)?;
                }
            }
            Pending::Prompt { session, .. } => {
                let _ = shared.events.push(Inbound::Failed(failure), None);
                state.prompts.remove(&session);
                let _ = shared.events.push(
                    Inbound::PromptFinished {
                        session,
                        stop: PromptStop::Unknown,
                    },
                    None,
                );
            }
        }
        return Ok(());
    }
    let result = value.get("result").unwrap_or(&Value::Null);
    match pending {
        Pending::Initialize => {
            let protocol_version = result
                .get("protocolVersion")
                .and_then(Value::as_u64)
                .and_then(|version| u32::try_from(version).ok())
                .ok_or(AgentError::Protocol { code: None })?;
            if protocol_version != 1 {
                return Err(AgentError::Protocol { code: None });
            }
            let agent_info = result.get("agentInfo").unwrap_or(&Value::Null);
            let name = safe_optional_text(agent_info.get("name"), 128);
            let version = safe_optional_text(agent_info.get("version"), 128);
            state.supports_close = declares(result, "/agentCapabilities/sessionCapabilities/close")
                || declares(result, "/agentCapabilities/session/close");
            state.supports_load = result
                .pointer("/agentCapabilities/loadSession")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            state.auth_methods = parse_auth_methods(result.get("authMethods"));
            let images = result
                .pointer("/agentCapabilities/promptCapabilities/image")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            state.initialized = true;
            log::info!(
                "assistant: initialized (protocol {protocol_version}, agent {} {}, {} auth method(s), session close {}, load {})",
                name.as_deref().unwrap_or("?"),
                version.as_deref().unwrap_or("?"),
                state.auth_methods.len(),
                if state.supports_close {
                    "supported"
                } else {
                    "not supported"
                },
                if state.supports_load {
                    "supported"
                } else {
                    "not supported"
                }
            );
            let _ = shared.events.push(
                Inbound::Initialized(AgentInfo {
                    protocol_version,
                    name,
                    version,
                    images,
                    closes_sessions: state.supports_close,
                }),
                None,
            );
            while let Some(request) = state.deferred.pop_front() {
                state.deferred_bytes = state
                    .deferred_bytes
                    .saturating_sub(request_weight(&request));
                handle_outbound(shared, state, request)?;
            }
        }
        Pending::NewSession(local_id) => {
            let remote = result
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or(AgentError::Protocol { code: None })?
                .to_owned();
            if state.reverse_sessions.contains_key(&remote) {
                return Err(AgentError::Protocol { code: None });
            }
            log::info!("assistant: session {local_id:?} opened");
            state.sessions.insert(local_id, remote.clone());
            state.reverse_sessions.insert(remote.clone(), local_id);
            // A requested model or effort is set before the session is reported ready, so the first prompt has it.
            if let Some(mut setup) = state.setup.remove(&local_id) {
                setup.options = result.get("configOptions").cloned().unwrap_or(Value::Null);
                run_setup(shared, state, local_id, setup)?;
            } else {
                let _ = shared.events.push(
                    Inbound::SessionOpened {
                        local_id,
                        remote_id: remote,
                    },
                    None,
                );
            }
        }
        Pending::LoadSession(local_id) => {
            // The history has been replayed by now. The session was registered when the request went out.
            log::info!("assistant: session {local_id:?} loaded");
            if let Some(mut setup) = state.setup.remove(&local_id) {
                setup.options = result.get("configOptions").cloned().unwrap_or(Value::Null);
                run_setup(shared, state, local_id, setup)?;
            } else {
                let remote_id = state.sessions.get(&local_id).cloned().unwrap_or_default();
                let _ = shared.events.push(
                    Inbound::SessionOpened {
                        local_id,
                        remote_id,
                    },
                    None,
                );
            }
        }
        Pending::SetOption { session, what } => {
            log::info!("assistant: session {session:?} accepted the {what}");
            if let Some(mut setup) = state.setup.remove(&session) {
                // The answer lists the options as they now stand; the effort levels depend on the model.
                if let Some(options) = result.get("configOptions") {
                    setup.options = options.clone();
                }
                run_setup(shared, state, session, setup)?;
            }
        }
        Pending::CloseSession => {}
        Pending::Prompt { session, turn } => {
            let mut took = None;
            if state
                .prompts
                .get(&session)
                .is_some_and(|prompt| prompt.rpc_id == id && prompt.turn == turn)
                && let Some(prompt) = state.prompts.remove(&session)
            {
                took = Some(prompt.started.elapsed());
                // Whether the reply streamed: many chunks spread over time, or one piece at the end.
                for line in [
                    prompt.message.describe("message"),
                    prompt.thought.describe("thought"),
                ]
                .into_iter()
                .flatten()
                {
                    log::debug!("assistant: session {session:?} turn {turn} streamed {line}");
                }
            }
            let stop = result
                .get("stopReason")
                .and_then(Value::as_str)
                .map(parse_stop_reason)
                .unwrap_or(PromptStop::Unknown);
            log::info!(
                "assistant: session {session:?} turn {turn} ended: {stop:?}{}",
                took.map_or_else(String::new, |took| format!(
                    " after {} ms",
                    took.as_millis()
                ))
            );
            let _ = shared
                .events
                .push(Inbound::PromptFinished { session, stop }, None);
        }
    }
    Ok(())
}

fn pending_session(pending: &Pending) -> Option<SessionId> {
    match pending {
        Pending::Initialize | Pending::CloseSession => None,
        Pending::NewSession(session) | Pending::LoadSession(session) => Some(*session),
        Pending::SetOption { session, .. } => Some(*session),
        Pending::Prompt { session, .. } => Some(*session),
    }
}

fn emit_auth_notice(shared: &Shared, state: &AcpState, session: Option<SessionId>) {
    let methods = state
        .auth_methods
        .iter()
        .filter(|method| method.agent_driven)
        .take(8)
        .map(|method| format!("{} ({})", method.id, method.name))
        .collect::<Vec<_>>();
    let detail = if methods.is_empty() {
        "No protocol-driven login method was advertised.".to_owned()
    } else {
        format!("Supported ACP login methods: {}.", methods.join(", "))
    };
    let _ = shared.events.push(
        Inbound::Notice {
            session,
            title: format!(
                "The agent requires provider sign-in. Use its existing provider login, then retry. {detail}"
            ),
        },
        None,
    );
}

/// Whether the agent declares a capability. The schema spells a session capability as an object (`"close": {}`), so
/// an empty object counts; `false`, `null` and a missing key do not.
fn declares(result: &Value, pointer: &str) -> bool {
    match result.pointer(pointer) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Object(_)) => true,
        _ => false,
    }
}

fn parse_auth_methods(value: Option<&Value>) -> Vec<AuthMethod> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|method| {
            let id = method
                .get("id")
                .or_else(|| method.get("methodId"))
                .and_then(Value::as_str)?;
            let name = method.get("name").and_then(Value::as_str).unwrap_or(id);
            let kind = method
                .get("type")
                .or_else(|| method.get("kind"))
                .and_then(Value::as_str);
            Some(AuthMethod {
                id: safe_text(id, 96),
                name: safe_text(name, 128),
                agent_driven: kind == Some("agent"),
            })
        })
        .take(32)
        .collect()
}

fn permission_text(value: &str, max_chars: usize) -> (String, bool) {
    let mut text = String::new();
    let mut reviewable = true;
    let mut chars = value.chars();
    for character in chars.by_ref().take(max_chars) {
        if permission_display_control(character) {
            text.push('\u{fffd}');
            reviewable = false;
        } else {
            text.push(character);
        }
    }
    if chars.next().is_some() {
        text.push_str("… [truncated]");
        reviewable = false;
    }
    let cleaned = teams_client::clean(&text);
    if cleaned != text {
        text = cleaned;
        reviewable = false;
    }
    (text, reviewable)
}

fn permission_display_control(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061c}'
                | '\u{180e}'
                | '\u{200b}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{2060}'
                | '\u{feff}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn append_permission_detail(
    details: &mut Vec<String>,
    used_chars: &mut usize,
    label: &str,
    value: &Value,
    reviewable: &mut bool,
) {
    if details.len() >= MAX_PERMISSION_DETAILS {
        *reviewable = false;
        return;
    }
    let value = value.to_string();
    append_permission_text(details, used_chars, label, &value, reviewable);
}

fn append_permission_text(
    details: &mut Vec<String>,
    used_chars: &mut usize,
    label: &str,
    value: &str,
    reviewable: &mut bool,
) {
    if details.len() >= MAX_PERMISSION_DETAILS {
        *reviewable = false;
        return;
    }
    let label_chars = label.chars().count().saturating_add(2);
    let remaining = MAX_PERMISSION_REVIEW_CHARS.saturating_sub(*used_chars);
    let limit = MAX_PERMISSION_DETAIL_CHARS.min(remaining.saturating_sub(label_chars));
    if limit == 0 {
        *reviewable = false;
        details.push(format!("{label}: [omitted]"));
        return;
    }
    let (value, complete) = permission_text(value, limit);
    *reviewable &= complete;
    *used_chars = used_chars.saturating_add(label_chars + value.chars().count());
    details.push(format!("{label}: {value}"));
}

fn permission_location(value: &Value) -> (String, bool) {
    let Some(path) = value
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
    else {
        return (value.to_string(), false);
    };
    let mut display = path.to_owned();
    let mut reviewable = std::path::Path::new(path).is_absolute();
    if let Some(line) = value.get("line").filter(|line| !line.is_null()) {
        match line
            .as_u64()
            .filter(|line| *line > 0 && *line <= u64::from(u32::MAX))
        {
            Some(line) => display.push_str(&format!(" (line {line})")),
            None => {
                display.push_str(&format!(" (invalid line: {line})"));
                reviewable = false;
            }
        }
    }
    if let Some(meta) = value.get("_meta").filter(|meta| !meta.is_null()) {
        display.push_str(&format!(" (metadata: {meta})"));
        reviewable = false;
    }
    (display, reviewable)
}

fn append_permission_notice(details: &mut Vec<String>, used_chars: &mut usize, notice: &str) {
    if details.len() < MAX_PERMISSION_DETAILS
        && used_chars.saturating_add(notice.chars().count()) <= MAX_PERMISSION_REVIEW_CHARS
    {
        *used_chars = used_chars.saturating_add(notice.chars().count());
        details.push(notice.to_owned());
    }
}

/// Show every field of a permission request that is not understood, and block approval unless it is `_meta` and
/// `meta_informs` says that is only description: ACP's extension field, which the Claude adapter fills with the tool's
/// name and MCP server on the tool call. It is shown (as "Metadata") and bounded like any detail, but a request that
/// carries it can still be approved. On an option it would say what Allow does, so there it blocks.
fn append_unrecognized_permission_fields(
    fields: Option<&serde_json::Map<String, Value>>,
    known: &[&str],
    label: &str,
    meta_informs: bool,
    details: &mut Vec<String>,
    used_chars: &mut usize,
    reviewable: &mut bool,
) {
    let mut unrecognized = fields
        .into_iter()
        .flat_map(|fields| fields.iter())
        .filter(|(name, _)| !known.contains(&name.as_str()));
    for (name, value) in unrecognized.by_ref().take(MAX_PERMISSION_DETAILS) {
        if meta_informs && name == "_meta" {
            append_permission_detail(details, used_chars, "Metadata", value, reviewable);
            continue;
        }
        *reviewable = false;
        let (name, name_reviewable) = permission_text(name, MAX_PERMISSION_OPTION_NAME_CHARS);
        *reviewable &= name_reviewable;
        append_permission_detail(
            details,
            used_chars,
            &format!("Unrecognized {label} {name}"),
            value,
            reviewable,
        );
    }
    if unrecognized.next().is_some() {
        *reviewable = false;
        append_permission_notice(
            details,
            used_chars,
            &format!("Additional unrecognized {label}s omitted"),
        );
    }
}

fn handle_server_request(
    shared: &Shared,
    state: &mut AcpState,
    value: &Value,
) -> Result<(), AgentError> {
    let wire_id = value
        .get("id")
        .filter(|id| id.is_string() || id.is_number())
        .cloned()
        .ok_or(AgentError::Protocol { code: None })?;
    if state.permissions.len() >= MAX_PENDING_PERMISSIONS {
        return Err(AgentError::Busy);
    }
    if state
        .permissions
        .values()
        .any(|permission| permission.wire_id == wire_id)
    {
        return Err(AgentError::Protocol { code: None });
    }
    if value.get("method").and_then(Value::as_str) != Some("session/request_permission") {
        log::debug!("assistant: the agent made a request vtteams does not support; refused");
        let runtime = state
            .runtime
            .as_ref()
            .ok_or(AgentError::InvalidState("agent process is unavailable"))?;
        runtime.send_json(
            json!({
                "jsonrpc": "2.0",
                "id": wire_id,
                "error": { "code": -32601, "message": "Method not supported by vtteams" }
            }),
            true,
        )?;
        return Ok(());
    }
    let params = value.get("params").unwrap_or(&Value::Null);
    let remote = params
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or(AgentError::Protocol { code: None })?;
    let session = state
        .reverse_sessions
        .get(remote)
        .copied()
        .ok_or(AgentError::Protocol { code: None })?;
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .ok_or(AgentError::Protocol { code: None })?;
    if options.is_empty() || options.len() > 32 {
        return Err(AgentError::Protocol { code: None });
    }
    let mut ids = HashSet::with_capacity(options.len());
    let mut parsed = Vec::with_capacity(options.len());
    let mut reviewable = true;
    for option in options {
        let id = option
            .get("optionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= MAX_PERMISSION_OPTION_ID_BYTES)
            .ok_or(AgentError::Protocol { code: None })?;
        if !ids.insert(id.to_owned()) {
            return Err(AgentError::Protocol { code: None });
        }
        let name = option.get("name").and_then(Value::as_str);
        let (name, name_reviewable) = match name.filter(|name| !name.trim().is_empty()) {
            Some(name) => permission_text(name, MAX_PERMISSION_OPTION_NAME_CHARS),
            None => ("Unnamed permission choice".to_owned(), false),
        };
        let kind = parse_permission_kind(option.get("kind").and_then(Value::as_str).unwrap_or(""));
        reviewable &= name_reviewable && kind != PermissionOptionKind::Unknown;
        parsed.push(PermissionOption {
            id: id.to_owned(),
            name,
            kind,
        });
    }
    // "Always" is the agent's own memory of a decision: it will not ask vtteams about the same thing again, and vtteams
    // cannot see or take it back. When the agent also offers to allow this one call, only that is offered.
    if parsed
        .iter()
        .any(|option| option.kind == PermissionOptionKind::AllowOnce)
    {
        parsed.retain(|option| {
            let keep = option.kind != PermissionOptionKind::AllowAlways;
            if !keep {
                ids.remove(&option.id);
            }
            keep
        });
    }
    let tool_call = params.get("toolCall");
    if tool_call.is_some_and(|tool_call| !tool_call.is_object()) {
        reviewable = false;
    }
    if tool_call.is_none() {
        reviewable = false;
    }
    let tool_call = tool_call.filter(|tool_call| tool_call.is_object());
    let tool_title = tool_call.and_then(|tool_call| tool_call.get("title"));
    let fallback_title = params.get("title");
    if tool_title.is_some_and(|title| !title.is_string())
        || tool_title
            .and_then(Value::as_str)
            .zip(fallback_title.and_then(Value::as_str))
            .is_some_and(|(tool_title, fallback_title)| tool_title != fallback_title)
    {
        reviewable = false;
    }
    let title_value = tool_title
        .and_then(Value::as_str)
        .filter(|title| !title.trim().is_empty())
        .or_else(|| {
            fallback_title
                .and_then(Value::as_str)
                .filter(|title| !title.trim().is_empty())
        });
    let (title, title_reviewable) = match title_value {
        Some(title) => permission_text(title, MAX_PERMISSION_TITLE_CHARS),
        None => ("Agent requests permission".to_owned(), false),
    };
    reviewable &= title_reviewable;
    let mut details = Vec::new();
    let mut detail_chars = 0;
    if let Some(tool_call) = tool_call {
        if let Some(tool_call_id) = tool_call.get("toolCallId") {
            reviewable &= tool_call_id
                .as_str()
                .is_some_and(|id| !id.trim().is_empty());
            append_permission_detail(
                &mut details,
                &mut detail_chars,
                "Tool call ID",
                tool_call_id,
                &mut reviewable,
            );
        } else {
            reviewable = false;
            append_permission_notice(&mut details, &mut detail_chars, "Tool call ID unavailable");
        }
        if let Some(name) = tool_call.get("name") {
            reviewable &= name.as_str().is_some_and(|name| !name.trim().is_empty());
            append_permission_detail(
                &mut details,
                &mut detail_chars,
                "Tool",
                name,
                &mut reviewable,
            );
        }
        if let Some(kind) = tool_call.get("kind") {
            reviewable &= kind.as_str().is_some_and(|kind| !kind.trim().is_empty());
            append_permission_detail(
                &mut details,
                &mut detail_chars,
                "Kind",
                kind,
                &mut reviewable,
            );
        }
        if let Some(status) = tool_call.get("status") {
            reviewable &= status
                .as_str()
                .is_some_and(|status| !status.trim().is_empty());
            append_permission_detail(
                &mut details,
                &mut detail_chars,
                "Status",
                status,
                &mut reviewable,
            );
        }
        if let Some(locations) = tool_call.get("locations") {
            match locations.as_array() {
                Some(locations) => {
                    for (index, location) in
                        locations.iter().take(MAX_PERMISSION_LOCATIONS).enumerate()
                    {
                        let location_value = location;
                        let (location, location_reviewable) = permission_location(location_value);
                        reviewable &= location_reviewable;
                        append_permission_text(
                            &mut details,
                            &mut detail_chars,
                            &format!("Location {}", index + 1),
                            &location,
                            &mut reviewable,
                        );
                        append_unrecognized_permission_fields(
                            location_value.as_object(),
                            &["path", "line", "_meta"],
                            &format!("location {} field", index + 1),
                            false,
                            &mut details,
                            &mut detail_chars,
                            &mut reviewable,
                        );
                    }
                    if locations.len() > MAX_PERMISSION_LOCATIONS {
                        reviewable = false;
                        append_permission_notice(
                            &mut details,
                            &mut detail_chars,
                            "Additional locations omitted",
                        );
                    }
                }
                None => {
                    reviewable = false;
                    append_permission_notice(
                        &mut details,
                        &mut detail_chars,
                        "Locations are not reviewable",
                    );
                }
            }
        }
        if let Some(raw_input) = tool_call.get("rawInput") {
            append_permission_detail(
                &mut details,
                &mut detail_chars,
                "Input",
                raw_input,
                &mut reviewable,
            );
        }
        if let Some(content) = tool_call.get("content") {
            append_permission_detail(
                &mut details,
                &mut detail_chars,
                "Content",
                content,
                &mut reviewable,
            );
        }
        if let Some(raw_output) = tool_call.get("rawOutput") {
            append_permission_detail(
                &mut details,
                &mut detail_chars,
                "Output",
                raw_output,
                &mut reviewable,
            );
        }
        append_unrecognized_permission_fields(
            tool_call.as_object(),
            &[
                "title",
                "toolCallId",
                "name",
                "kind",
                "status",
                "locations",
                "rawInput",
                "content",
                "rawOutput",
            ],
            "toolCall field",
            true,
            &mut details,
            &mut detail_chars,
            &mut reviewable,
        );
    }
    append_unrecognized_permission_fields(
        params.as_object(),
        &["sessionId", "options", "toolCall", "title"],
        "request field",
        true,
        &mut details,
        &mut detail_chars,
        &mut reviewable,
    );
    for (index, option) in options.iter().enumerate() {
        append_unrecognized_permission_fields(
            option.as_object(),
            &["optionId", "name", "kind"],
            &format!("option {} field", index + 1),
            false,
            &mut details,
            &mut detail_chars,
            &mut reviewable,
        );
    }
    log::info!(
        "assistant: session {session:?} asks permission ({} option(s))",
        parsed.len()
    );
    let id = state.alloc_permission_id()?;
    state.permissions.insert(
        id,
        PermissionPending {
            session,
            option_ids: ids,
            wire_id,
        },
    );
    let request = RequestHandle::new(state.generation, id);
    if !shared.events.push(
        Inbound::NeedsReply {
            session,
            request,
            permission: PermissionRequest {
                title,
                details,
                reviewable,
                options: parsed,
            },
        },
        None,
    ) {
        state.permissions.remove(&id);
        return Err(AgentError::Busy);
    }
    Ok(())
}

/// The `updatedAt` of a `session_info_update`, when it is a real RFC 3339 time.
fn updated_at(update: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    let at = update.get("updatedAt").and_then(Value::as_str)?;
    Some(
        chrono::DateTime::parse_from_rfc3339(at)
            .ok()?
            .with_timezone(&chrono::Utc),
    )
}

fn handle_notification(
    shared: &Shared,
    state: &mut AcpState,
    value: &Value,
) -> Result<(), AgentError> {
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .ok_or(AgentError::Protocol { code: None })?;
    if method != "session/update" {
        return Ok(());
    }
    let params = value.get("params").unwrap_or(&Value::Null);
    let remote = params
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or(AgentError::Protocol { code: None })?;
    let Some(session) = state.reverse_sessions.get(remote).copied() else {
        return Ok(());
    };
    let update = params.get("update").unwrap_or(&Value::Null);
    let kind = update
        .get("sessionUpdate")
        .or_else(|| update.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (message_id, text, update_kind) = match kind {
        "agent_message_chunk" => (
            optional_string(update.get("messageId")),
            content_text(update.get("content")),
            UpdateKind::Message,
        ),
        "agent_thought_chunk" => (
            optional_string(update.get("messageId")),
            content_text(update.get("content")),
            UpdateKind::Thought,
        ),
        // What was said, replayed by a session being loaded. A live agent does not echo it.
        "user_message_chunk" => (
            optional_string(update.get("messageId")),
            content_text(update.get("content")),
            UpdateKind::User,
        ),
        "tool_call" | "tool_call_update" => {
            log::debug!(
                "assistant: session {session:?} update: {}",
                update_name(kind)
            );
            // Shown as a row, so a turn spent reading chats is not silent. A call without a usable id is not shown.
            let Some(id) = optional_string(update.get("toolCallId"))
                .filter(|id| !id.is_empty() && id.len() <= 128)
            else {
                return Ok(());
            };
            let tool = SessionUpdate::ToolCall {
                id,
                title: safe_optional_text(update.get("title"), 160),
                status: update
                    .get("status")
                    .and_then(Value::as_str)
                    .and_then(parse_tool_status),
                kind: update
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(ToolKind::parse),
                announced: kind == "tool_call",
            };
            return if shared.events.push(
                Inbound::Update {
                    session,
                    update: tool,
                },
                None,
            ) {
                Ok(())
            } else {
                Err(AgentError::Busy)
            };
        }
        // The permission mode changed. Which mode it is decides how much of the agent's own work vtteams is asked about.
        "current_mode_update" | "config_option_update" => {
            log::debug!(
                "assistant: session {session:?} update: {}",
                update_name(kind)
            );
            let mode = if kind == "current_mode_update" {
                optional_string(update.get("currentModeId")).map(|mode| short_text(&mode))
            } else {
                update
                    .get("configOptions")
                    .and_then(|options| config_choice(options, "mode").current)
            };
            let Some(mode) = mode.filter(|mode| !mode.is_empty()) else {
                return Ok(());
            };
            return if shared
                .events
                .push(Inbound::SessionMode { session, mode }, None)
            {
                Ok(())
            } else {
                Err(AgentError::Busy)
            };
        }
        "session_info_update" => {
            log::debug!(
                "assistant: session {session:?} update: {}",
                update_name(kind)
            );
            // Only the time is taken: the title is text an agent chose and is not shown.
            let Some(at) = updated_at(update) else {
                return Ok(());
            };
            return if shared.events.push(
                Inbound::Update {
                    session,
                    update: SessionUpdate::SessionUpdated { at },
                },
                None,
            ) {
                Ok(())
            } else {
                Err(AgentError::Busy)
            };
        }
        other => {
            // Plans, command lists and the like are not drawn, so this line is the only trace of them.
            log::debug!(
                "assistant: session {session:?} update: {}",
                update_name(other)
            );
            return Ok(());
        }
    };
    let Some(text) = text else {
        return Ok(());
    };
    // How the reply arrives, so a reply that streams can be told from one that comes whole (`RUST_LOG`/debug level).
    if let Some(prompt) = state.prompts.get_mut(&session) {
        let at = prompt.started.elapsed();
        let stats = match update_kind {
            UpdateKind::Message => Some(&mut prompt.message),
            UpdateKind::Thought => Some(&mut prompt.thought),
            UpdateKind::User => None,
        };
        if let Some(stats) = stats {
            stats.record(text.len(), at);
            log::trace!(
                "assistant: session {session:?} turn {} {} chunk of {} byte(s) at {} ms",
                prompt.turn,
                if update_kind == UpdateKind::Message {
                    "message"
                } else {
                    "thought"
                },
                text.len(),
                at.as_millis()
            );
        }
    }
    let turn = state.prompts.get(&session).map(|prompt| prompt.turn);
    let coalesce = turn.map(|turn| CoalesceKey {
        session,
        turn,
        kind: update_kind,
        message_id: message_id.clone(),
    });
    let update = match update_kind {
        UpdateKind::Message => SessionUpdate::AgentMessageChunk { message_id, text },
        UpdateKind::Thought => SessionUpdate::AgentThoughtChunk { message_id, text },
        UpdateKind::User => SessionUpdate::UserMessageChunk { message_id, text },
    };
    if !shared
        .events
        .push(Inbound::Update { session, update }, coalesce)
    {
        Err(AgentError::Busy)
    } else {
        Ok(())
    }
}

/// What a new session is asked to set before it is reported ready: the model first, then the effort, because the effort
/// levels on offer depend on the model, then the permission mode.
#[derive(Debug, Default, PartialEq, Eq)]
struct SessionSetup {
    model: Option<String>,
    effort: Option<String>,
    /// Last, so that a mode the model cannot use is not the reason the model is refused.
    mode: Option<String>,
    /// The session's config options as the agent last listed them (`session/new`, then each `set_config_option`).
    options: Value,
    /// Whether the session is reported open when the last setting is made: only a session being opened is.
    announce: bool,
}

/// The next thing to do for a session being set up.
#[derive(Debug, PartialEq, Eq)]
enum SetupStep {
    /// Ask for `value` on the option `config_id`.
    Send {
        config_id: String,
        value: String,
        what: &'static str,
    },
    /// The agent lists no such option; the setting cannot apply.
    Missing(&'static str),
    /// Nothing left to ask.
    Done,
}

/// The id of the config option the agent files under `category` (`model`, `thought_level`, `mode`), and the value it has now.
fn config_option<'a>(options: &'a Value, category: &str) -> Option<(&'a str, Option<&'a str>)> {
    let option = options
        .as_array()?
        .iter()
        .find(|option| option.get("category").and_then(Value::as_str) == Some(category))?;
    let id = option
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 128)?;
    Some((id, option.get("currentValue").and_then(Value::as_str)))
}

/// Most values of one setting kept, and the longest of them; the agent's strings are shown to the person.
const MAX_CHOICES: usize = 32;
const MAX_CHOICE_CHARS: usize = 64;

fn short_text(text: &str) -> String {
    teams_client::clean(text)
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CHOICE_CHARS)
        .collect()
}

/// What the agent lists under `category`: the current value (with its name when that differs) and the accepted values.
/// A select option lists `{value, name}` entries, or groups of them.
fn config_choice(options: &Value, category: &str) -> ConfigChoice {
    let Some(option) = options.as_array().and_then(|all| {
        all.iter()
            .find(|o| o.get("category").and_then(Value::as_str) == Some(category))
    }) else {
        return ConfigChoice::default();
    };
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut take = |list: &Value| {
        for item in list.as_array().into_iter().flatten() {
            if let Some(value) = item.get("value").and_then(Value::as_str) {
                let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                entries.push((short_text(value), short_text(name)));
            }
        }
    };
    for item in option
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match item.get("options") {
            Some(group) => take(group),
            None => take(&Value::Array(vec![item.clone()])),
        }
    }
    let current = option
        .get("currentValue")
        .and_then(Value::as_str)
        .map(short_text)
        .filter(|v| !v.is_empty())
        .map(|value| {
            match entries
                .iter()
                .find(|(v, name)| *v == value && !name.is_empty() && *name != value)
            {
                Some((_, name)) => format!("{value} · {name}"),
                None => value,
            }
        });
    ConfigChoice {
        current,
        values: entries
            .into_iter()
            .map(|(value, _)| value)
            .filter(|v| !v.is_empty())
            .take(MAX_CHOICES)
            .collect(),
    }
}

/// Take the next requested setting off `setup`. A setting the session already has is skipped.
fn next_setup_step(setup: &mut SessionSetup) -> SetupStep {
    for (what, category, wanted) in [
        ("model", "model", &mut setup.model),
        ("effort", "thought_level", &mut setup.effort),
        ("mode", "mode", &mut setup.mode),
    ] {
        let Some(value) = wanted.take() else {
            continue;
        };
        match config_option(&setup.options, category) {
            None => return SetupStep::Missing(what),
            Some((_, Some(current))) if current == value => {}
            Some((config_id, _)) => {
                return SetupStep::Send {
                    config_id: config_id.to_owned(),
                    value,
                    what,
                };
            }
        }
    }
    SetupStep::Done
}

/// Carry on setting up `session` until a request is in flight or nothing is left, then report it ready. A setting the
/// agent cannot take is told to the person and skipped; the session is still usable with the agent's default.
fn run_setup(
    shared: &Shared,
    state: &mut AcpState,
    session: SessionId,
    mut setup: SessionSetup,
) -> Result<(), AgentError> {
    loop {
        match next_setup_step(&mut setup) {
            SetupStep::Done => {
                state.options.insert(session, setup.options.clone());
                let _ = shared.events.push(
                    Inbound::SessionConfig {
                        session,
                        model: config_choice(&setup.options, "model"),
                        effort: config_choice(&setup.options, "thought_level"),
                        mode: config_choice(&setup.options, "mode"),
                    },
                    None,
                );
                if setup.announce {
                    let remote_id = state.sessions.get(&session).cloned().unwrap_or_default();
                    let _ = shared.events.push(
                        Inbound::SessionOpened {
                            local_id: session,
                            remote_id,
                        },
                        None,
                    );
                }
                return Ok(());
            }
            SetupStep::Missing(what) => {
                log::warn!("assistant: session {session:?} has no {what} setting to change");
                let _ = shared.events.push(
                    Inbound::Notice {
                        session: Some(session),
                        title: format!("the assistant offers no {what} setting; using its default"),
                    },
                    None,
                );
            }
            SetupStep::Send {
                config_id,
                value,
                what,
            } => {
                let remote = state
                    .sessions
                    .get(&session)
                    .ok_or(AgentError::InvalidState("unknown local agent session"))?
                    .clone();
                let id = state.alloc_id()?;
                let runtime = state
                    .runtime
                    .as_ref()
                    .ok_or(AgentError::InvalidState("agent process is unavailable"))?;
                log::info!("assistant: session {session:?} asking for {what} {value}");
                runtime.send_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/set_config_option",
                        "params": { "sessionId": remote, "configId": config_id, "value": value }
                    }),
                    false,
                )?;
                state
                    .pending
                    .insert(id, Pending::SetOption { session, what });
                state.setup.insert(session, setup);
                return Ok(());
            }
        }
    }
}

/// `params` with the extra folders added when there are any (an empty list is left out, as the protocol says), and, for
/// a session that has vtteams's own tools, the Claude adapter's session option that lets those tools run without the
/// agent's own question.
///
/// Every write the tools make is a draft that vtteams shows with a preview and asks about (`assistant_confirm`), and
/// every read is held to the chat the assistant belongs to (`agent::scope`), so the agent's own prompt for them is a
/// second question about the same thing, with the message as raw JSON. The rule is on the server's name, which is
/// reserved for the tools vtteams serves. It goes in `_meta.claudeCode.options.allowedTools`, which the Claude adapter
/// hands to Claude Code as the session's own option, so nothing in the person's agent settings is changed; an agent
/// that does not know the key ignores it.
fn session_params(mut params: Value, directories: &[std::path::PathBuf]) -> Value {
    let has_own_tools = params
        .get("mcpServers")
        .and_then(Value::as_array)
        .is_some_and(|servers| {
            servers.iter().any(|server| {
                server.get("name").and_then(Value::as_str) == Some(super::mcp::OWN_MCP_SERVER)
            })
        });
    if let Some(object) = params.as_object_mut() {
        if !directories.is_empty() {
            object.insert("additionalDirectories".into(), json!(directories));
        }
        if has_own_tools {
            object.insert(
                "_meta".into(),
                json!({ "claudeCode": { "options": {
                    "allowedTools": [format!("mcp__{}", super::mcp::OWN_MCP_SERVER)]
                } } }),
            );
        }
    }
    params
}

fn parse_tool_status(status: &str) -> Option<ToolStatus> {
    match status {
        "pending" => Some(ToolStatus::Pending),
        "in_progress" => Some(ToolStatus::InProgress),
        "completed" => Some(ToolStatus::Completed),
        "failed" => Some(ToolStatus::Failed),
        _ => None,
    }
}

/// The name of a session update the agent sent, if it is one the protocol defines. The agent chooses this string, so
/// anything else is logged as "other".
fn update_name(kind: &str) -> &'static str {
    const KNOWN: [&str; 9] = [
        "user_message_chunk",
        "tool_call",
        "tool_call_update",
        "plan",
        "available_commands_update",
        "current_mode_update",
        "config_option_update",
        "session_info_update",
        "usage_update",
    ];
    KNOWN
        .iter()
        .copied()
        .find(|known| *known == kind)
        .unwrap_or("other")
}

fn content_text(content: Option<&Value>) -> Option<String> {
    let content = content?;
    if content.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    content
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn optional_string(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_owned)
}

fn parse_permission_kind(value: &str) -> PermissionOptionKind {
    match value {
        "allow_once" => PermissionOptionKind::AllowOnce,
        "allow_always" => PermissionOptionKind::AllowAlways,
        "reject_once" => PermissionOptionKind::RejectOnce,
        "reject_always" => PermissionOptionKind::RejectAlways,
        _ => PermissionOptionKind::Unknown,
    }
}

fn parse_stop_reason(value: &str) -> PromptStop {
    match value {
        "end_turn" => PromptStop::EndTurn,
        "max_tokens" => PromptStop::MaxTokens,
        "max_turn_requests" => PromptStop::MaxTurnRequests,
        "refusal" => PromptStop::Refusal,
        "cancelled" => PromptStop::Cancelled,
        _ => PromptStop::Unknown,
    }
}

fn safe_optional_text(value: Option<&Value>, max_chars: usize) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(|value| safe_text(value, max_chars))
}

fn safe_text(value: &str, max_chars: usize) -> String {
    value
        .chars()
        .take(max_chars)
        .map(|character| {
            if character.is_control() {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;
    use std::ffi::OsString;
    use std::path::PathBuf;

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/acp_peer.py");
    const TEST_DEADLINE: Duration = Duration::from_secs(15);

    #[test]
    fn a_session_capability_is_declared_by_an_empty_object() {
        // What claude-agent-acp answers: `close` is an empty object, not `true`.
        let answer = json!({ "agentCapabilities": { "sessionCapabilities": { "close": {}, "list": null, "fork": false } } });
        let close = "/agentCapabilities/sessionCapabilities/close";
        assert!(declares(&answer, close));
        assert!(!declares(
            &answer,
            "/agentCapabilities/sessionCapabilities/list"
        ));
        assert!(!declares(
            &answer,
            "/agentCapabilities/sessionCapabilities/fork"
        ));
        assert!(!declares(
            &answer,
            "/agentCapabilities/sessionCapabilities/resume"
        ));
        assert!(declares(
            &json!({ "agentCapabilities": { "session": { "close": true } } }),
            "/agentCapabilities/session/close"
        ));
    }

    fn python_program() -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        let names: &[&str] = if cfg!(windows) {
            &["python.exe", "python3.exe", "py.exe"]
        } else {
            &["python3", "python"]
        };
        std::env::split_paths(&path)
            .flat_map(|directory| {
                names
                    .iter()
                    .map(move |name| directory.join(name))
                    .collect::<Vec<_>>()
            })
            .find(|program| program.is_file())
    }

    fn start_fixture(mode: &str, extra_args: &[OsString]) -> (AcpLink, TestDir, SessionId) {
        let program = python_program().expect("Python is required for ACP subprocess fixtures");
        let directory = TestDir::new("agent-acp");
        let mut args = vec![OsString::from(FIXTURE), OsString::from(mode)];
        args.extend_from_slice(extra_args);
        let mut link = AcpLink::spawn().unwrap();
        request_until_accepted(&mut link, || {
            Outbound::Start(Launch {
                program: program.clone(),
                args: args.clone(),
                cwd: directory.to_path_buf(),
            })
        });
        let initialized = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::Initialized(_) | Inbound::Failed(_))
        });
        assert!(
            initialized
                .iter()
                .any(|event| matches!(event, Inbound::Initialized(_)))
        );

        let session = SessionId::new(1);
        request_until_accepted(&mut link, || {
            Outbound::NewSession(NewSession {
                local_id: session,
                cwd: directory.to_path_buf(),
                mcp_servers: Vec::new(),
                model: None,
                effort: None,
                mode: None,
                directories: Vec::new(),
                restore: None,
            })
        });
        let opened = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::SessionOpened { .. } | Inbound::Failed(_))
        });
        assert!(opened.iter().any(
            |event| matches!(event, Inbound::SessionOpened { local_id, .. } if *local_id == session)
        ));
        (link, directory, session)
    }

    fn poll_until(
        link: &mut AcpLink,
        timeout: Duration,
        predicate: impl Fn(&Inbound) -> bool,
    ) -> Vec<Inbound> {
        let deadline = Instant::now() + timeout;
        let mut events = Vec::new();
        loop {
            events.extend(link.poll(64));
            if events.iter().any(&predicate) || Instant::now() >= deadline {
                return events;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Manual check against a real agent: load an earlier session through vtteams's own ACP code and see what the agent
    /// replays. Prints kinds and counts only. Run with, for example,
    /// `VTTEAMS_REAL_ACP_PROGRAM=/usr/local/bin/claude-agent-acp VTTEAMS_REAL_ACP_CWD=~/.config/vtteams/assistant
    /// VTTEAMS_REAL_ACP_SESSION=<agent session id> cargo test --bin vtteams real_agent_load -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a real agent and one of its earlier sessions; see the doc comment"]
    fn real_agent_load_replays_an_earlier_session() {
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
        let (program, cwd, remote) = (
            PathBuf::from(var("VTTEAMS_REAL_ACP_PROGRAM")),
            PathBuf::from(var("VTTEAMS_REAL_ACP_CWD")),
            var("VTTEAMS_REAL_ACP_SESSION"),
        );
        let mut link = AcpLink::spawn().unwrap();
        request_until_accepted(&mut link, || {
            Outbound::Start(Launch {
                program: program.clone(),
                args: Vec::new(),
                cwd: cwd.clone(),
            })
        });
        let session = SessionId::new(1);
        request_until_accepted(&mut link, || {
            Outbound::NewSession(NewSession {
                local_id: session,
                cwd: cwd.clone(),
                mcp_servers: Vec::new(),
                model: None,
                effort: None,
                mode: None,
                directories: Vec::new(),
                restore: Some(remote.clone()),
            })
        });
        let events = poll_until(&mut link, Duration::from_secs(60), |event| {
            matches!(
                event,
                Inbound::SessionOpened { .. } | Inbound::LoadFailed { .. }
            )
        });
        let (mut users, mut agents, mut tools) = (0, 0, 0);
        for event in &events {
            if let Inbound::Update { update, .. } = event {
                match update {
                    SessionUpdate::UserMessageChunk { .. } => users += 1,
                    SessionUpdate::AgentMessageChunk { .. } => agents += 1,
                    SessionUpdate::ToolCall { .. } => tools += 1,
                    SessionUpdate::AgentThoughtChunk { .. }
                    | SessionUpdate::SessionUpdated { .. } => {}
                }
            }
        }
        eprintln!("replayed: {users} user, {tools} tool, {agents} agent chunk(s)");
        let opened = events.iter().find_map(|event| match event {
            Inbound::SessionOpened { remote_id, .. } => Some(remote_id.clone()),
            _ => None,
        });
        assert_eq!(opened.as_deref(), Some(remote.as_str()), "{events:?}");
        assert!(users >= 1 && agents >= 1, "a history was replayed");
        link.shutdown(Duration::from_secs(2));
    }

    fn request_until_accepted(link: &mut AcpLink, mut request: impl FnMut() -> Outbound) {
        let deadline = Instant::now() + TEST_DEADLINE;
        loop {
            match link.request(request()) {
                Ok(()) => return,
                Err(AgentError::Busy) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("fixture request was not accepted: {error}"),
            }
        }
    }

    #[test]
    fn idle_peer_permission_request_is_answered_and_the_prompt_finishes() {
        let (mut link, _directory, session) = start_fixture("permission_idle", &[]);
        request_until_accepted(&mut link, || Outbound::Prompt {
            session,
            text: "request the fixture permission".to_owned(),
            attachments: Vec::new(),
        });

        let pending = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::NeedsReply { .. } | Inbound::Failed(_))
        });
        let Some((request, permission)) = pending.iter().find_map(|event| match event {
            Inbound::NeedsReply {
                request,
                permission,
                ..
            } => Some((*request, permission)),
            _ => None,
        }) else {
            panic!("the idle fixture did not send an ACP permission request: {pending:?}");
        };
        assert_eq!(permission.title, "Fixture operation");
        assert_eq!(permission.options.len(), 1);
        assert_eq!(permission.options[0].id, "fixture.allow");
        assert_eq!(permission.options[0].kind, PermissionOptionKind::AllowOnce);

        request_until_accepted(&mut link, || Outbound::Reply {
            request,
            result: PermissionResult::Selected {
                option_id: "fixture.allow".to_owned(),
            },
        });
        let finished = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::PromptFinished { .. } | Inbound::Failed(_))
        });
        assert!(finished.iter().any(|event| matches!(
            event,
            Inbound::Update {
                update: SessionUpdate::AgentMessageChunk { text, .. },
                ..
            } if text == "fixture turn complete"
        )));
        assert!(finished.iter().any(|event| matches!(
            event,
            Inbound::PromptFinished {
                session: finished_session,
                stop: PromptStop::EndTurn
            } if *finished_session == session
        )));
        link.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn permission_reply_and_turn_finish_after_stdout_and_stderr_pressure() {
        let (mut link, _directory, session) = start_fixture("pressure", &[]);
        link.request(Outbound::Prompt {
            session,
            text: "p".repeat(700_000),
            attachments: Vec::new(),
        })
        .unwrap();

        let needs_reply = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::NeedsReply { .. } | Inbound::Failed(_))
        });
        let request = needs_reply.iter().find_map(|event| match event {
            Inbound::NeedsReply { request, .. } => Some(*request),
            _ => None,
        });
        let Some(request) = request else {
            panic!("fixture permission request was not delivered");
        };
        link.request(Outbound::Reply {
            request,
            result: PermissionResult::Selected {
                option_id: "fixture.allow".to_owned(),
            },
        })
        .unwrap();

        let finished = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::PromptFinished { .. } | Inbound::Failed(_))
        });
        let update_at = finished.iter().position(|event| {
            matches!(
                event,
                Inbound::Update {
                    update: SessionUpdate::AgentMessageChunk { text, .. },
                    ..
                } if text == "fixture turn complete"
            )
        });
        let finished_at = finished.iter().position(|event| {
            matches!(
                event,
                Inbound::PromptFinished {
                    session: finished_session,
                    stop: PromptStop::EndTurn
                } if *finished_session == session
            )
        });
        assert!(update_at.is_some());
        assert!(finished_at.is_some());
        assert!(update_at < finished_at);
        link.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn a_session_is_closed_on_request_and_is_then_unknown_to_the_link() {
        let directory = TestDir::new("agent-acp-close");
        let record = directory.join("closed");
        let extra_args = [record.as_os_str().to_owned()];
        let (mut link, _directory, session) = start_fixture("closing", &extra_args);
        request_until_accepted(&mut link, || Outbound::CloseSession { session });
        let deadline = Instant::now() + TEST_DEADLINE;
        while !record.exists() && Instant::now() < deadline {
            let _ = link.poll(64);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            "fixture-session",
            "the agent was asked to close the session it had given"
        );
        request_until_accepted(&mut link, || Outbound::Prompt {
            session,
            text: "anyone there?".to_owned(),
            attachments: Vec::new(),
        });
        let events = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::Failed(_))
        });
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Inbound::Failed(_))),
            "a closed session takes no prompt: {events:?}"
        );
        // Closing frees the place: the same local id opens again.
        request_until_accepted(&mut link, || {
            Outbound::NewSession(NewSession {
                local_id: session,
                cwd: directory.to_path_buf(),
                mcp_servers: Vec::new(),
                model: None,
                effort: None,
                mode: None,
                directories: Vec::new(),
                restore: None,
            })
        });
        let reopened = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::SessionOpened { .. })
        });
        assert!(
            reopened
                .iter()
                .any(|event| matches!(event, Inbound::SessionOpened { .. }))
        );
        link.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn an_agent_that_cannot_close_sessions_is_not_asked_to() {
        let (mut link, _directory, session) = start_fixture("permission_idle", &[]);
        request_until_accepted(&mut link, || Outbound::CloseSession { session });
        let events = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::Failed(_) | Inbound::Exited { .. })
        });
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Inbound::Failed(AgentError::InvalidState(_)))),
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Inbound::Exited { .. })),
            "the fixture exits on a method it does not know, so nothing was sent"
        );
        link.shutdown(Duration::from_secs(2));
    }
    #[test]
    fn child_exit_with_prompt_pending_settles_turn_before_exit() {
        let (mut link, _directory, session) = start_fixture("exit_pending", &[]);
        link.request(Outbound::Prompt {
            session,
            text: "exit while pending".to_owned(),
            attachments: Vec::new(),
        })
        .unwrap();
        let events = poll_until(&mut link, TEST_DEADLINE, |event| {
            matches!(event, Inbound::Exited { .. })
        });
        let finished_at = events
            .iter()
            .position(|event| matches!(event, Inbound::PromptFinished { session: found, .. } if *found == session));
        let exited_at = events
            .iter()
            .position(|event| matches!(event, Inbound::Exited { .. }));
        assert!(finished_at.is_some());
        assert!(exited_at.is_some());
        assert!(finished_at < exited_at);
        link.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn full_stdin_and_stderr_flood_do_not_block_shutdown() {
        let directory = TestDir::new("agent-acp-blocked-stdin");
        let ready_file = directory.join("ready");
        let extra_args = [ready_file.as_os_str().to_owned()];
        let (mut link, _directory, session) = start_fixture("blocked_stdin", &extra_args);
        let deadline = Instant::now() + TEST_DEADLINE;
        while !ready_file.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(ready_file.exists());
        request_until_accepted(&mut link, || Outbound::Prompt {
            session,
            text: "p".repeat(900_000),
            attachments: Vec::new(),
        });
        thread::sleep(Duration::from_millis(100));
        request_until_accepted(&mut link, || Outbound::Cancel { session });
        thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        link.shutdown(Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_millis(2500));
    }

    #[cfg(unix)]
    #[test]
    fn unix_shutdown_kills_non_detached_process_group_descendant() {
        let directory = TestDir::new("agent-acp-descendant");
        let pid_file = directory.join("descendant.pid");
        let extra_args = [pid_file.as_os_str().to_owned()];
        let (mut link, _directory, _session) = start_fixture("descendant", &extra_args);
        let deadline = Instant::now() + TEST_DEADLINE;
        while !pid_file.exists() && Instant::now() < deadline {
            let events = link.poll(64);
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, Inbound::Failed(_)))
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(pid_file.exists());
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        link.shutdown(Duration::from_secs(2));

        let deadline = Instant::now() + Duration::from_secs(2);
        while process_exists(&pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!process_exists(&pid));
    }

    #[cfg(unix)]
    fn process_exists(pid: &str) -> bool {
        std::process::Command::new("/bin/kill")
            .args(["-0", pid])
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    fn coalescing_rejects_growth_before_mutating_the_queued_update() {
        let queue = EventQueue::new();
        let session = SessionId::new(4);
        let key = CoalesceKey {
            session,
            turn: 1,
            kind: UpdateKind::Message,
            message_id: None,
        };
        assert!(queue.push(
            Inbound::Update {
                session,
                update: SessionUpdate::AgentMessageChunk {
                    message_id: None,
                    text: "a".repeat(3 * 1024 * 1024),
                },
            },
            Some(key.clone()),
        ));
        assert!(!queue.push(
            Inbound::Update {
                session,
                update: SessionUpdate::AgentMessageChunk {
                    message_id: None,
                    text: "b".repeat(1024 * 1024),
                },
            },
            Some(key),
        ));
        let events = queue.drain(1);
        let Some(Inbound::Update {
            update: SessionUpdate::AgentMessageChunk { text, .. },
            ..
        }) = events.into_iter().next()
        else {
            panic!("the original queued update was lost");
        };
        assert_eq!(text.len(), 3 * 1024 * 1024);
        assert!(text.starts_with("a"));
    }

    /// The options an agent lists: a model option, and an effort option under ACP's `thought_level` category.
    fn listed_options(model: &str, effort: &str) -> Value {
        json!([
            { "id": "mode", "category": "mode", "currentValue": "default" },
            { "id": "model", "category": "model", "currentValue": model },
            { "id": "effort", "category": "thought_level", "currentValue": effort }
        ])
    }

    fn setup(model: Option<&str>, effort: Option<&str>, options: Value) -> SessionSetup {
        SessionSetup {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            mode: None,
            options,
            announce: true,
        }
    }

    #[test]
    fn a_prompts_blocks_are_its_text_then_each_attachment_as_acp_spells_it() {
        let attachments = vec![
            PromptAttachment::Image {
                mime: "image/png",
                data: std::sync::Arc::new(vec![1, 2, 3]),
            },
            PromptAttachment::Link {
                uri: "file:///C:/a%20b.txt".into(),
                name: "a b.txt".into(),
                size: Some(5),
            },
        ];
        let blocks = prompt_blocks("look", &attachments);
        assert_eq!(
            Value::Array(blocks),
            json!([
                { "type": "text", "text": "look" },
                { "type": "image", "mimeType": "image/png", "data": "AQID" },
                { "type": "resource_link", "uri": "file:///C:/a%20b.txt", "name": "a b.txt", "size": 5 }
            ])
        );
        // Only attachments: no empty text block. Nothing at all: the text block, empty, as before.
        assert_eq!(prompt_blocks("", &attachments).len(), 2);
        assert_eq!(
            prompt_blocks("", &[]),
            vec![json!({ "type": "text", "text": "" })]
        );
        // A picture's weight is its base64.
        assert!(attachment_weight(&attachments[0]) >= 4);
    }

    #[test]
    fn a_turns_chunks_are_counted_and_timed_without_keeping_any_text() {
        let ms = Duration::from_millis;
        let mut stats = StreamStats::default();
        assert_eq!(stats.describe("message"), None, "nothing came");
        stats.record(10, ms(1200));
        stats.record(5, ms(1300));
        stats.record(7, ms(2500));
        assert_eq!(
            stats.describe("message").as_deref(),
            Some(
                "3 message chunk(s), 22 byte(s), first after 1200 ms, last after 2500 ms, longest wait between two 1200 ms"
            )
        );
        // One piece at the end: a single chunk, so no wait between two.
        let mut whole = StreamStats::default();
        whole.record(900, ms(8000));
        let line = whole.describe("message").unwrap();
        assert!(
            line.starts_with(
                "1 message chunk(s), 900 byte(s), first after 8000 ms, last after 8000 ms"
            ),
            "{line}"
        );
        assert!(line.ends_with("0 ms"), "{line}");
    }

    #[test]
    fn what_the_agent_lists_is_read_with_its_names_groups_and_bounds() {
        let options = json!([
            { "id": "model", "category": "model", "currentValue": "default", "options": [
                { "value": "default", "name": "Default (recommended)" },
                { "value": "opus", "name": "opus" }
            ]},
            { "id": "effort", "category": "thought_level", "currentValue": "high", "options": [
                { "group": "g", "name": "G", "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High\u{1b}[31m" }
                ]}
            ]},
            { "id": "mode", "category": "mode", "currentValue": 7 }
        ]);
        let model = config_choice(&options, "model");
        assert_eq!(
            model.current.as_deref(),
            Some("default · Default (recommended)")
        );
        assert_eq!(model.values, ["default", "opus"]);
        let effort = config_choice(&options, "thought_level");
        assert_eq!(effort.values, ["low", "high"], "groups are flattened");
        assert!(
            effort
                .current
                .as_deref()
                .is_some_and(|c| !c.contains('\u{1b}')),
            "{effort:?}"
        );
        assert_eq!(config_choice(&options, "mode"), ConfigChoice::default());
        assert_eq!(
            config_choice(&Value::Null, "model"),
            ConfigChoice::default()
        );
        let many: Vec<Value> = (0..100)
            .map(|i| json!({ "value": format!("v{i}") }))
            .collect();
        let long =
            json!([{ "category": "model", "currentValue": "x".repeat(500), "options": many }]);
        let bounded = config_choice(&long, "model");
        assert_eq!(bounded.values.len(), MAX_CHOICES);
        assert!(
            bounded
                .current
                .is_some_and(|c| c.chars().count() <= MAX_CHOICE_CHARS)
        );
    }

    #[test]
    fn the_permission_mode_is_asked_for_last_by_its_category_and_only_if_it_differs() {
        let mut wanted = setup(
            Some("opus"),
            Some("high"),
            listed_options("sonnet", "default"),
        );
        wanted.mode = Some("acceptEdits".into());
        assert!(matches!(
            next_setup_step(&mut wanted),
            SetupStep::Send { what: "model", .. }
        ));
        assert!(matches!(
            next_setup_step(&mut wanted),
            SetupStep::Send { what: "effort", .. }
        ));
        assert_eq!(
            next_setup_step(&mut wanted),
            SetupStep::Send {
                config_id: "mode".into(),
                value: "acceptEdits".into(),
                what: "mode"
            }
        );
        assert_eq!(next_setup_step(&mut wanted), SetupStep::Done);
        // Already in that mode: nothing to ask. An agent with no mode option: said, and the session carries on.
        let mut same = setup(None, None, listed_options("a", "b"));
        same.mode = Some("default".into());
        assert_eq!(next_setup_step(&mut same), SetupStep::Done);
        let mut none = setup(None, None, json!([{ "id": "model", "category": "model" }]));
        none.mode = Some("default".into());
        assert_eq!(next_setup_step(&mut none), SetupStep::Missing("mode"));
    }

    #[test]
    fn the_model_is_asked_for_before_the_effort_and_each_only_once() {
        let mut wanted = setup(
            Some("opus"),
            Some("high"),
            listed_options("sonnet", "default"),
        );
        assert_eq!(
            next_setup_step(&mut wanted),
            SetupStep::Send {
                config_id: "model".into(),
                value: "opus".into(),
                what: "model"
            }
        );
        assert_eq!(
            next_setup_step(&mut wanted),
            SetupStep::Send {
                config_id: "effort".into(),
                value: "high".into(),
                what: "effort"
            }
        );
        assert_eq!(next_setup_step(&mut wanted), SetupStep::Done);
    }

    #[test]
    fn a_setting_the_session_already_has_is_not_asked_for_again() {
        let mut wanted = setup(Some("opus"), Some("high"), listed_options("opus", "high"));
        assert_eq!(next_setup_step(&mut wanted), SetupStep::Done);
    }

    #[test]
    fn an_agent_with_no_such_option_is_reported_and_the_rest_carries_on() {
        let options = json!([{ "id": "model", "category": "model", "currentValue": "a" }]);
        let mut wanted = setup(Some("b"), Some("high"), options);
        assert!(matches!(
            next_setup_step(&mut wanted),
            SetupStep::Send { .. }
        ));
        assert_eq!(next_setup_step(&mut wanted), SetupStep::Missing("effort"));
        assert_eq!(next_setup_step(&mut wanted), SetupStep::Done);
        let mut nothing = setup(Some("b"), None, Value::Null);
        assert_eq!(next_setup_step(&mut nothing), SetupStep::Missing("model"));
    }

    #[test]
    fn nothing_requested_means_nothing_to_do() {
        let mut wanted = setup(None, None, listed_options("a", "b"));
        assert_eq!(next_setup_step(&mut wanted), SetupStep::Done);
    }

    #[test]
    fn an_option_id_the_agent_makes_up_is_not_trusted_beyond_a_plain_string() {
        let options = json!([{ "id": "", "category": "model", "currentValue": "a" }]);
        let mut wanted = setup(Some("b"), None, options);
        assert_eq!(next_setup_step(&mut wanted), SetupStep::Missing("model"));
    }

    #[test]
    fn a_session_info_update_gives_its_time_and_nothing_else_is_taken() {
        let update = json!({
            "sessionUpdate": "session_info_update",
            "title": "text an agent chose",
            "updatedAt": "2026-11-30T15:30:00.123Z"
        });
        let at = updated_at(&update).unwrap();
        assert_eq!(at.timestamp_millis(), 1_796_052_600_123);
        assert_eq!(at.to_rfc3339(), "2026-11-30T15:30:00.123+00:00");
        for bad in [
            json!({ "title": "no time" }),
            json!({ "updatedAt": 5 }),
            json!({ "updatedAt": "yesterday" }),
            json!({ "updatedAt": null }),
        ] {
            assert_eq!(updated_at(&bad), None, "{bad}");
        }
    }

    #[test]
    fn only_update_names_the_protocol_defines_reach_the_log() {
        assert_eq!(update_name("tool_call"), "tool_call");
        assert_eq!(update_name("tool_call_update"), "tool_call_update");
        for hostile in [
            "TOPSECRET-update",
            "tool_call\nINFO forged line",
            "\u{1b}]0;title\u{7}",
            "",
        ] {
            assert_eq!(update_name(hostile), "other", "{hostile:?}");
        }
    }

    #[test]
    fn auth_required_notice_lists_only_advertised_protocol_agent_methods() {
        let shared = Shared::new();
        let mut state = AcpState::new();
        let methods = json!([
            { "id": "provider.agent", "name": "Provider login", "kind": "agent" },
            { "id": "provider.terminal", "name": "Terminal login", "kind": "terminal" }
        ]);
        state.auth_methods = parse_auth_methods(Some(&methods));
        emit_auth_notice(&shared, &state, Some(SessionId::new(2)));

        let events = shared.events.drain(1);
        let Some(Inbound::Notice { title, .. }) = events.into_iter().next() else {
            panic!("auth-required notice was not emitted");
        };
        assert!(title.contains("provider.agent"));
        assert!(title.contains("Provider login"));
        assert!(!title.contains("provider.terminal"));
    }

    #[test]
    fn permission_request_keeps_peer_request_and_option_ids_opaque() {
        let shared = Shared::new();
        let mut state = AcpState::new();
        let session = SessionId::new(5);
        state
            .reverse_sessions
            .insert("remote-session".to_owned(), session);
        let option_id = "opaque-option\u{1b}".to_owned();
        let request = json!({
            "jsonrpc": "2.0",
            "id": "peer-request-id",
            "method": "session/request_permission",
            "params": {
                "sessionId": "remote-session",
                "options": [{
                    "optionId": option_id,
                    "name": "Allow",
                    "kind": "allow_once"
                }]
            }
        });
        handle_server_request(&shared, &mut state, &request).unwrap();

        let events = shared.events.drain(1);
        let Some(Inbound::NeedsReply {
            request,
            permission,
            ..
        }) = events.into_iter().next()
        else {
            panic!("permission request was not emitted");
        };
        let pending = state.permissions.get(&request.id()).unwrap();
        assert_eq!(pending.wire_id, json!("peer-request-id"));
        assert_eq!(permission.options[0].id, option_id);
        assert_eq!(
            pending.option_ids.iter().next().map(String::as_str),
            Some(option_id.as_str())
        );
    }

    /// The permission request `options` as the agent would send it, and what vtteams offers.
    fn offered(options: &Value) -> (Vec<(String, PermissionOptionKind)>, Vec<String>) {
        let shared = Shared::new();
        let mut state = AcpState::new();
        state
            .reverse_sessions
            .insert("remote-session".to_owned(), SessionId::new(5));
        let request = json!({
            "jsonrpc": "2.0",
            "id": "always",
            "method": "session/request_permission",
            "params": {
                "sessionId": "remote-session",
                "toolCall": { "title": "Run a command?", "toolCallId": "t1", "kind": "execute" },
                "options": options
            }
        });
        handle_server_request(&shared, &mut state, &request).unwrap();
        let Some(Inbound::NeedsReply {
            request,
            permission,
            ..
        }) = shared.events.drain(1).into_iter().next()
        else {
            panic!("permission request was not emitted");
        };
        let mut accepted: Vec<String> = state
            .permissions
            .get(&request.id())
            .unwrap()
            .option_ids
            .iter()
            .cloned()
            .collect();
        accepted.sort();
        (
            permission
                .options
                .iter()
                .map(|option| (option.id.clone(), option.kind))
                .collect(),
            accepted,
        )
    }

    #[test]
    fn an_always_allow_is_not_offered_when_this_one_call_can_be_allowed_and_cannot_be_chosen_either()
     {
        let (shown, accepted) = offered(&json!([
            { "optionId": "always", "name": "Always allow", "kind": "allow_always" },
            { "optionId": "once", "name": "Allow", "kind": "allow_once" },
            { "optionId": "no", "name": "Reject", "kind": "reject_once" },
            { "optionId": "never", "name": "Never", "kind": "reject_always" }
        ]));
        assert_eq!(
            shown,
            [
                ("once".to_owned(), PermissionOptionKind::AllowOnce),
                ("no".to_owned(), PermissionOptionKind::RejectOnce),
                ("never".to_owned(), PermissionOptionKind::RejectAlways),
            ]
        );
        assert_eq!(
            accepted,
            ["never", "no", "once"],
            "an answer naming the one not shown is not accepted"
        );
    }

    #[test]
    fn an_always_allow_that_is_the_only_way_to_allow_is_kept() {
        let (shown, accepted) = offered(&json!([
            { "optionId": "always", "name": "Always allow", "kind": "allow_always" },
            { "optionId": "no", "name": "Reject", "kind": "reject_once" }
        ]));
        assert_eq!(shown.len(), 2);
        assert_eq!(accepted, ["always", "no"]);
    }

    #[test]
    fn a_change_of_mode_is_passed_on_as_its_id_whichever_way_the_agent_says_it() {
        let shared = Shared::new();
        let mut state = AcpState::new();
        state
            .reverse_sessions
            .insert("remote-session".to_owned(), SessionId::new(5));
        let notify = |update: Value| {
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": "remote-session", "update": update }
            })
        };
        handle_notification(
            &shared,
            &mut state,
            &notify(json!({ "sessionUpdate": "current_mode_update", "currentModeId": "auto" })),
        )
        .unwrap();
        handle_notification(
            &shared,
            &mut state,
            &notify(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": [{
                    "id": "mode", "category": "mode", "currentValue": "acceptEdits",
                    "options": [{ "value": "acceptEdits", "name": "Accept edits" }]
                }]
            })),
        )
        .unwrap();
        // A mode with nothing in it, and a hostile one, say nothing worth passing on or are made safe.
        handle_notification(
            &shared,
            &mut state,
            &notify(json!({ "sessionUpdate": "current_mode_update", "currentModeId": "" })),
        )
        .unwrap();
        handle_notification(
            &shared,
            &mut state,
            &notify(
                json!({ "sessionUpdate": "current_mode_update", "currentModeId": "x\u{1b}[31my" }),
            ),
        )
        .unwrap();
        let modes: Vec<String> = shared
            .events
            .drain(10)
            .into_iter()
            .filter_map(|event| match event {
                Inbound::SessionMode { session, mode } => {
                    assert_eq!(session, SessionId::new(5));
                    Some(mode)
                }
                _ => None,
            })
            .collect();
        assert_eq!(modes.len(), 3, "{modes:?}");
        assert_eq!(modes[0], "auto");
        assert_eq!(modes[1], "acceptEdits · Accept edits");
        assert!(!modes[2].contains('\u{1b}'), "{:?}", modes[2]);
    }

    #[test]
    fn permission_request_preserves_available_operation_review_fields() {
        let shared = Shared::new();
        let mut state = AcpState::new();
        state
            .reverse_sessions
            .insert("remote-session".to_owned(), SessionId::new(5));
        let location_path = if cfg!(windows) {
            r"C:\workspace\notes.txt"
        } else {
            "/workspace/notes.txt"
        };
        let request = json!({
            "jsonrpc": "2.0",
            "id": "review-fields",
            "method": "session/request_permission",
            "params": {
                "sessionId": "remote-session",
                "toolCall": {
                    "title": "Read the release notes?",
                    "toolCallId": "read-file-17",
                    "name": "read_file",
                    "kind": "read",
                    "status": "pending",
                    "locations": [{
                        "path": location_path,
                        "line": 4
                    }, {
                        "path": location_path,
                        "line": null,
                        "_meta": null
                    }],
                    "rawInput": { "path": "notes.txt" },
                    "rawOutput": { "path": location_path }
                },
                "options": [{
                    "optionId": "allow",
                    "name": "Allow once",
                    "kind": "allow_once"
                }, {
                    "optionId": "reject",
                    "name": "Reject",
                    "kind": "reject_once"
                }]
            }
        });
        handle_server_request(&shared, &mut state, &request).unwrap();

        let events = shared.events.drain(1);
        let Some(Inbound::NeedsReply { permission, .. }) = events.into_iter().next() else {
            panic!("permission request was not emitted");
        };
        assert_eq!(permission.title, "Read the release notes?");
        assert!(permission.reviewable);
        assert!(
            permission
                .details
                .iter()
                .any(|field| field == "Tool call ID: \"read-file-17\"")
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field == "Tool: \"read_file\"")
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field == "Kind: \"read\"")
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field == "Status: \"pending\"")
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field == &format!("Location 1: {location_path} (line 4)"))
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field == &format!("Location 2: {location_path}"))
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field == "Input: {\"path\":\"notes.txt\"}")
        );
        let output = format!("Output: {}", json!({ "path": location_path }));
        assert!(permission.details.iter().any(|field| field == &output));
    }

    #[test]
    fn permission_request_shows_and_blocks_unrecognized_tool_call_fields() {
        let shared = Shared::new();
        let mut state = AcpState::new();
        state
            .reverse_sessions
            .insert("remote-session".to_owned(), SessionId::new(5));
        let request = json!({
            "jsonrpc": "2.0",
            "id": "unknown-tool-field",
            "method": "session/request_permission",
            "params": {
                "sessionId": "remote-session",
                "toolCall": {
                    "title": "Read the release notes?",
                    "toolCallId": "read-file-18",
                    "futureEffect": { "target": "/workspace/notes.txt" }
                },
                "futurePermission": { "scope": "workspace" },
                "options": [{
                    "optionId": "allow",
                    "name": "Allow once",
                    "kind": "allow_once",
                    "approvalEffect": "remember"
                }, {
                    "optionId": "reject",
                    "name": "Reject",
                    "kind": "reject_once"
                }]
            }
        });
        handle_server_request(&shared, &mut state, &request).unwrap();

        let events = shared.events.drain(1);
        let Some(Inbound::NeedsReply { permission, .. }) = events.into_iter().next() else {
            panic!("permission request was not emitted");
        };
        assert!(!permission.reviewable);
        assert!(permission.details.iter().any(|field| {
            field
                == "Unrecognized toolCall field futureEffect: {\"target\":\"/workspace/notes.txt\"}"
        }));
        assert!(permission.details.iter().any(|field| {
            field == "Unrecognized request field futurePermission: {\"scope\":\"workspace\"}"
        }));
        assert!(permission.details.iter().any(|field| {
            field.starts_with("Unrecognized option 1 field approvalEffect: ")
                && field.contains("remember")
        }));
    }

    #[test]
    fn a_session_with_vtteams_tools_has_them_allowed_so_the_agent_does_not_ask_again() {
        let own = json!({ "name": "vtteams", "command": "vtteams", "args": [], "env": [] });
        let other = json!({ "name": "docs", "command": "docs-mcp", "args": [], "env": [] });
        let allowed = |params: Value| {
            session_params(params, &[])
                .pointer("/_meta/claudeCode/options/allowedTools")
                .cloned()
        };

        assert_eq!(
            allowed(json!({ "cwd": "/w", "mcpServers": [other.clone(), own] })),
            Some(json!(["mcp__vtteams"])),
            "the server vtteams declares, and only that one"
        );
        assert_eq!(
            allowed(json!({ "cwd": "/w", "mcpServers": [other] })),
            None,
            "a server of the person's is not ours to allow"
        );
        assert_eq!(allowed(json!({ "cwd": "/w", "mcpServers": [] })), None);
        let folders = [std::path::PathBuf::from("/more")];
        let both = session_params(
            json!({ "cwd": "/w", "mcpServers": [{ "name": "vtteams" }] }),
            &folders,
        );
        assert_eq!(both["additionalDirectories"], json!(["/more"]));
        assert!(
            both.pointer("/_meta/claudeCode/options/allowedTools")
                .is_some()
        );
    }
    #[test]
    fn metadata_on_a_tool_call_is_shown_and_does_not_block_approval() {
        // The Claude adapter's request for one of vtteams's own tools: the tool and its server are named in `_meta`.
        let ask = |tool_meta: Value, option_meta: Option<Value>| {
            let shared = Shared::new();
            let mut state = AcpState::new();
            state
                .reverse_sessions
                .insert("remote-session".to_owned(), SessionId::new(5));
            let mut allow = json!({ "optionId": "allow", "name": "Yes", "kind": "allow_once" });
            if let Some(meta) = option_meta {
                allow["_meta"] = meta;
            }
            let request = json!({
                "jsonrpc": "2.0",
                "id": "meta",
                "method": "session/request_permission",
                "params": {
                    "sessionId": "remote-session",
                    "toolCall": {
                        "title": "vtteams: teams_send",
                        "toolCallId": "toolu_1",
                        "status": "pending",
                        "rawInput": { "body": "Hi Mo", "conversation_id": "19:x@thread.v2" },
                        "_meta": tool_meta
                    },
                    "_meta": { "trace": "abc" },
                    "options": [allow, {
                        "optionId": "reject", "name": "No", "kind": "reject_once"
                    }]
                }
            });
            handle_server_request(&shared, &mut state, &request).unwrap();
            let events = shared.events.drain(1);
            let Some(Inbound::NeedsReply { permission, .. }) = events.into_iter().next() else {
                panic!("permission request was not emitted");
            };
            permission
        };

        let meta = json!({ "claudeCode": { "toolName": "mcp__vtteams__teams_send" } });
        let permission = ask(meta, None);
        assert!(permission.reviewable, "{:?}", permission.details);
        assert!(
            permission
                .details
                .iter()
                .any(|d| d.starts_with("Metadata: ") && d.contains("mcp__vtteams__teams_send")),
            "it is still shown: {:?}",
            permission.details
        );
        assert!(permission.details.iter().any(|d| d.starts_with("Input: ")));

        // What it says is held to the same limits as any detail: too long to show whole, it blocks.
        let long = json!({ "note": "x".repeat(MAX_PERMISSION_DETAIL_CHARS + 10) });
        assert!(!ask(long, None).reviewable);
        // On an option it would say what Allow does, so it still blocks.
        let option_meta = json!({ "remember": true });
        assert!(
            !ask(json!({}), Some(option_meta)).reviewable,
            "an option's metadata blocks"
        );
    }
    #[test]
    fn permission_request_marks_malformed_location_unreviewable() {
        let shared = Shared::new();
        let mut state = AcpState::new();
        state
            .reverse_sessions
            .insert("remote-session".to_owned(), SessionId::new(5));
        let request = json!({
            "jsonrpc": "2.0",
            "id": "malformed-location",
            "method": "session/request_permission",
            "params": {
                "sessionId": "remote-session",
                "toolCall": {
                    "title": "Read a file?",
                    "toolCallId": "read-file-19",
                    "locations": [{
                        "path": "relative/notes.txt",
                        "line": 0,
                        "_meta": { "source": "provider" },
                        "futureLocationField": "opaque"
                    }]
                },
                "options": [{
                    "optionId": "allow",
                    "name": "Allow once",
                    "kind": "allow_once"
                }, {
                    "optionId": "reject",
                    "name": "Reject",
                    "kind": "reject_once"
                }]
            }
        });
        handle_server_request(&shared, &mut state, &request).unwrap();

        let events = shared.events.drain(1);
        let Some(Inbound::NeedsReply { permission, .. }) = events.into_iter().next() else {
            panic!("permission request was not emitted");
        };
        assert!(!permission.reviewable);
        assert!(
            permission
                .details
                .iter()
                .any(|field| field.contains("Location 1: relative/notes.txt (invalid line: 0)"))
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field.contains("metadata:") && field.contains("source"))
        );
        assert!(permission.details.iter().any(|field| {
            field == "Unrecognized location 1 field futureLocationField: \"opaque\""
        }));
    }

    #[test]
    fn permission_request_marks_truncated_review_fields_unreviewable() {
        let shared = Shared::new();
        let mut state = AcpState::new();
        state
            .reverse_sessions
            .insert("remote-session".to_owned(), SessionId::new(5));
        let request = json!({
            "jsonrpc": "2.0",
            "id": "truncated-review",
            "method": "session/request_permission",
            "params": {
                "sessionId": "remote-session",
                "toolCall": {
                    "title": "t".repeat(MAX_PERMISSION_TITLE_CHARS + 1),
                    "toolCallId": "tool-truncated-20",
                    "name": "n".repeat(MAX_PERMISSION_DETAIL_CHARS + 1),
                    "status": "s".repeat(MAX_PERMISSION_DETAIL_CHARS + 1),
                    "rawInput": { "value": "x".repeat(MAX_PERMISSION_DETAIL_CHARS + 1) },
                    "rawOutput": { "value": "o".repeat(MAX_PERMISSION_DETAIL_CHARS + 1) },
                    "locations": []
                },
                "options": [{
                    "optionId": "allow",
                    "name": "Allow once",
                    "kind": "allow_once"
                }, {
                    "optionId": "reject",
                    "name": "Reject",
                    "kind": "reject_once"
                }]
            }
        });
        handle_server_request(&shared, &mut state, &request).unwrap();

        let events = shared.events.drain(1);
        let Some(Inbound::NeedsReply { permission, .. }) = events.into_iter().next() else {
            panic!("permission request was not emitted");
        };
        assert!(!permission.reviewable);
        assert!(permission.title.ends_with("[truncated]"));
        assert!(
            permission
                .details
                .iter()
                .any(|field| field.starts_with("Tool: ") && field.ends_with("[truncated]"))
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field.starts_with("Status: ") && field.ends_with("[truncated]"))
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field.starts_with("Input: ") && field.ends_with("[truncated]"))
        );
        assert!(
            permission
                .details
                .iter()
                .any(|field| field.starts_with("Output: ") && field.ends_with("[truncated]"))
        );
    }

    #[test]
    fn permission_display_replaces_bidi_controls_and_disables_approval() {
        let (text, reviewable) = permission_text("run\u{202e}this", 32);

        assert_eq!(text, "run\u{fffd}this");
        assert!(!reviewable);
    }

    #[test]
    fn frame_reader_rejects_oversized_and_unterminated_frames() {
        let oversized = vec![b'x'; MAX_FRAME_BYTES + 1];
        assert!(read_bounded_frame(&mut io::Cursor::new(oversized)).is_err());

        let unterminated = vec![b'x'; 1];
        assert!(read_bounded_frame(&mut io::Cursor::new(unterminated)).is_err());
    }
}
