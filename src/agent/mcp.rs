//! Per-session stdio MCP attachment and its byte-copying child stub.
//!
//! The UI owns tool validation and execution. This module owns only the MCP wire protocol, a private local endpoint,
//! and the child process that copies stdio to that endpoint.

use super::link::{McpServer, SessionId};
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::hash::{BuildHasher, Hash, Hasher};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MCP_VERSION: &str = "2025-11-25";
const MAX_MCP_FRAME_BYTES: usize = 1024 * 1024;
const MAX_MCP_REQUEST_ID_BYTES: usize = 128;
const ACCEPT_POLL: Duration = Duration::from_millis(20);
const RESPONSE_POLL: Duration = Duration::from_millis(50);
const BRIDGE_DRAIN: Duration = Duration::from_millis(250);
const ENDPOINT_ENV: &str = "VTTEAMS_MCP_ENDPOINT";
static NEXT_ENDPOINT: AtomicU64 = AtomicU64::new(1);

/// One request delegated from the MCP connection to the app thread.
#[derive(Debug)]
pub struct McpRequest {
    /// ACP session that owns the endpoint.
    pub session: SessionId,
    /// Optional per-request MCP protocol version advertised by the client.
    pub protocol_version: Option<String>,
    /// Supported MCP operation.
    pub method: McpMethod,
    /// The channel used to return either a JSON-RPC result or error.
    pub response: SyncSender<McpResponse>,
}

fn copy_input<R: Read>(
    input: &mut R,
    stream: &mut interprocess::local_socket::Stream,
) -> io::Result<()> {
    let mut buffer = [0u8; 8192];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => {
                let mut bytes = &buffer[..read];
                while !bytes.is_empty() {
                    match stream.write(bytes) {
                        Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                        Ok(written) => bytes = &bytes[written..],
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                            ) =>
                        {
                            thread::sleep(ACCEPT_POLL);
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// The MCP request methods handled by the app.
#[derive(Debug)]
pub enum McpMethod {
    /// List the selected backend's supported read catalog.
    ListTools,
    /// Call a tool from this endpoint's owning session.
    Call { name: String, arguments: Value },
}

/// A reply to one delegated MCP request.
#[derive(Debug)]
pub enum McpResponse {
    /// JSON-RPC result object.
    Result(Value),
    /// JSON-RPC error object.
    Error { code: i64, message: String },
}

/// The name vtteams's own MCP server is declared under. It is reserved: no server the person configures can have it, so a
/// rule that names it (gent::acp::session_params) is about the tools vtteams serves and nothing else.
pub const OWN_MCP_SERVER: &str = "vtteams";

/// A live local MCP listener. Dropping it stops its accept loop and removes its private endpoint directory.
#[derive(Debug)]
pub struct McpEndpoint {
    endpoint: String,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    directory: Option<PathBuf>,
}

impl McpEndpoint {
    /// Create the private endpoint and begin accepting one active bridge connection.
    pub fn spawn(session: SessionId, requests: Sender<McpRequest>) -> io::Result<Self> {
        use interprocess::local_socket::traits::Listener as _;

        let (listener, endpoint, directory) = bind_endpoint()?;
        if let Err(error) =
            listener.set_nonblocking(interprocess::local_socket::ListenerNonblockingMode::Accept)
        {
            drop(listener);
            if let Some(directory) = directory {
                let _ = std::fs::remove_dir_all(directory);
            }
            return Err(error);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let active = Arc::new(AtomicBool::new(false));
        let accept_thread = match thread::Builder::new()
            .name("vtteams-mcp-listener".into())
            .spawn(move || {
                accept_loop(listener, session, requests, thread_stop, active);
            }) {
            Ok(thread) => thread,
            Err(error) => {
                if let Some(directory) = directory {
                    let _ = std::fs::remove_dir_all(directory);
                }
                return Err(error);
            }
        };
        Ok(Self {
            endpoint,
            stop,
            accept_thread: Some(accept_thread),
            directory,
        })
    }

    /// The declaration to place in this ACP session's `mcpServers` field.
    pub fn declaration(&self, executable: PathBuf) -> McpServer {
        McpServer {
            name: OWN_MCP_SERVER.to_owned(),
            command: executable,
            args: vec![OsString::from("--mcp-bridge")],
            env: vec![(
                OsString::from(ENDPOINT_ENV),
                OsString::from(self.endpoint.as_str()),
            )],
        }
    }

    /// Endpoint string for the bridge fixture; never log or persist it.
    #[cfg(test)]
    fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Stop accepting and wait for the bounded, nonblocking accept loop to exit.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        if let Some(directory) = self.directory.take() {
            let _ = std::fs::remove_dir_all(directory);
        }
    }
}

impl Drop for McpEndpoint {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept_loop(
    listener: interprocess::local_socket::Listener,
    session: SessionId,
    requests: Sender<McpRequest>,
    stop: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
) {
    use interprocess::local_socket::traits::Listener as _;

    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok(stream) => {
                if active
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    continue;
                }
                let thread_active = Arc::clone(&active);
                let (stop, requests) = (Arc::clone(&stop), requests.clone());
                let spawned = thread::Builder::new()
                    .name("vtteams-mcp-connection".into())
                    .spawn(move || {
                        serve_connection(stream, session, requests, stop);
                        thread_active.store(false, Ordering::Release);
                    });
                if spawned.is_err() {
                    active.store(false, Ordering::Release);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => thread::sleep(ACCEPT_POLL),
        }
    }
}

fn serve_connection(
    mut stream: interprocess::local_socket::Stream,
    session: SessionId,
    requests: Sender<McpRequest>,
    stop: Arc<AtomicBool>,
) {
    #[cfg(unix)]
    use interprocess::local_socket::traits::Stream as _;

    // Not on Windows: an empty nonblocking named pipe reads as end of stream there, indistinguishable from a closed
    // one, so its streams stay blocking (the connection thread is detached and ends when the bridge disconnects).
    #[cfg(unix)]
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let mut initialized = false;
    let mut initialize_received = false;
    let mut frames = FrameReader::default();
    while !stop.load(Ordering::Acquire) {
        let frame = match read_frame(&mut stream, &mut frames, &stop) {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(_) => return,
        };
        let message: Value = match serde_json::from_slice(&frame) {
            Ok(message) => message,
            Err(_) => {
                if write_json(
                    &mut stream,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": "parse error" }
                    }),
                    &stop,
                )
                .is_err()
                {
                    return;
                }
                continue;
            }
        };
        let Some(object) = message.as_object() else {
            continue;
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            continue;
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            continue;
        };
        let id = object.get("id").cloned();
        if id.as_ref().is_some_and(|id| !valid_request_id(id)) {
            if write_error(
                &mut stream,
                Value::Null,
                -32600,
                "invalid request id",
                &stop,
            )
            .is_err()
            {
                return;
            }
            continue;
        }
        if method == "notifications/initialized" && id.is_none() {
            initialized = initialize_received;
            continue;
        }
        let Some(id) = id else {
            // v1 stdio MCP has no reverse requests from this server; unknown notifications are ignored.
            continue;
        };
        if method == "initialize" {
            if initialize_received || initialized {
                if write_error(&mut stream, id, -32600, "already initialized", &stop).is_err() {
                    return;
                }
            } else {
                initialize_received = true;
                log::debug!("assistant: MCP client for session {session:?} connected");
                if write_json(
                    &mut stream,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": MCP_VERSION,
                            "capabilities": { "tools": {} },
                            "serverInfo": {
                                "name": "vtteams",
                                "version": env!("CARGO_PKG_VERSION")
                            }
                        }
                    }),
                    &stop,
                )
                .is_err()
                {
                    return;
                }
            }
            continue;
        }
        if !initialized {
            if write_error(&mut stream, id, -32002, "server is not initialized", &stop).is_err() {
                return;
            }
            continue;
        }
        match method {
            "ping" => {
                if write_json(
                    &mut stream,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {}
                    }),
                    &stop,
                )
                .is_err()
                {
                    return;
                }
            }
            "tools/list" => {
                let protocol_version = request_protocol_version(&message);
                if dispatch(
                    &mut stream,
                    session,
                    McpMethod::ListTools,
                    protocol_version,
                    id,
                    &requests,
                    &stop,
                )
                .is_err()
                {
                    return;
                }
            }
            "tools/call" => {
                let Some(params) = object.get("params").and_then(Value::as_object) else {
                    if write_error(&mut stream, id, -32602, "invalid params", &stop).is_err() {
                        return;
                    }
                    continue;
                };
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    if write_error(&mut stream, id, -32602, "tool name is required", &stop).is_err()
                    {
                        return;
                    }
                    continue;
                };
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let protocol_version = request_protocol_version(&message);
                if dispatch(
                    &mut stream,
                    session,
                    McpMethod::Call {
                        name: name.to_owned(),
                        arguments,
                    },
                    protocol_version,
                    id,
                    &requests,
                    &stop,
                )
                .is_err()
                {
                    return;
                }
            }
            _ => {
                if write_error(&mut stream, id, -32601, "method not found", &stop).is_err() {
                    return;
                }
            }
        }
    }
}

fn request_protocol_version(message: &Value) -> Option<String> {
    [
        "/params/_meta/io.modelcontextprotocol~1protocolVersion",
        "/_meta/io.modelcontextprotocol~1protocolVersion",
        "/params/_meta/protocolVersion",
        "/_meta/protocolVersion",
    ]
    .iter()
    .find_map(|path| message.pointer(path).and_then(Value::as_str))
    .map(str::to_owned)
}

fn valid_request_id(id: &Value) -> bool {
    match id {
        Value::Null => true,
        Value::String(value) => value.len() <= MAX_MCP_REQUEST_ID_BYTES,
        Value::Number(value) => value.to_string().len() <= MAX_MCP_REQUEST_ID_BYTES,
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => false,
    }
}

fn dispatch(
    stream: &mut interprocess::local_socket::Stream,
    session: SessionId,
    method: McpMethod,
    protocol_version: Option<String>,
    id: Value,
    requests: &Sender<McpRequest>,
    stop: &AtomicBool,
) -> io::Result<()> {
    let (response, received) = mpsc::sync_channel(1);
    requests
        .send(McpRequest {
            session,
            protocol_version,
            method,
            response,
        })
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "MCP app is unavailable"))?;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match received.recv_timeout(RESPONSE_POLL) {
            Ok(McpResponse::Result(result)) => {
                return write_json(
                    stream,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    stop,
                );
            }
            Ok(McpResponse::Error { code, message }) => {
                return write_error(stream, id, code, &message, stop);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "MCP app did not answer",
                ));
            }
        }
    }
}

#[derive(Default)]
struct FrameReader {
    pending: Vec<u8>,
}

fn read_frame(
    stream: &mut interprocess::local_socket::Stream,
    frames: &mut FrameReader,
    stop: &AtomicBool,
) -> io::Result<Option<Vec<u8>>> {
    let mut buffer = [0u8; 4096];
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Some(newline) = frames.pending.iter().position(|byte| *byte == b'\n') {
            if newline > MAX_MCP_FRAME_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut frame = frames.pending.drain(..=newline).collect::<Vec<_>>();
            frame.pop();
            return Ok(Some(frame));
        }
        if frames.pending.len() > MAX_MCP_FRAME_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        match stream.read(&mut buffer) {
            Ok(0) if frames.pending.is_empty() => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => frames.pending.extend_from_slice(&buffer[..read]),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
        thread::sleep(ACCEPT_POLL);
    }
}

fn write_json(
    stream: &mut interprocess::local_socket::Stream,
    value: &Value,
    stop: &AtomicBool,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    bytes.push(b'\n');
    write_all_retry(stream, &bytes, stop)
}

fn write_error(
    stream: &mut interprocess::local_socket::Stream,
    id: Value,
    code: i64,
    message: &str,
    stop: &AtomicBool,
) -> io::Result<()> {
    write_json(
        stream,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
        stop,
    )
}

fn write_all_retry(
    stream: &mut interprocess::local_socket::Stream,
    mut bytes: &[u8],
    stop: &AtomicBool,
) -> io::Result<()> {
    while !bytes.is_empty() {
        if stop.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match stream.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => bytes = &bytes[written..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                thread::sleep(ACCEPT_POLL);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn endpoint_seed() -> String {
    let counter = NEXT_ENDPOINT.fetch_add(1, Ordering::Relaxed);
    let mut first = RandomState::new().build_hasher();
    let mut second = RandomState::new().build_hasher();
    std::process::id().hash(&mut first);
    counter.hash(&mut first);
    counter.hash(&mut second);
    std::thread::current().name().hash(&mut second);
    format!("{:016x}{:016x}", first.finish(), second.finish())
}

fn bind_endpoint() -> io::Result<(
    interprocess::local_socket::Listener,
    String,
    Option<PathBuf>,
)> {
    #[cfg(unix)]
    {
        use interprocess::local_socket::prelude::*;
        use interprocess::os::unix::local_socket::ListenerOptionsExt;
        use std::os::unix::fs::PermissionsExt;

        let seed = endpoint_seed();
        let max_path = if cfg!(target_os = "macos") { 103 } else { 107 };
        let directory = runtime_directory(&seed, max_path)?;
        let path = directory.join("m");
        if path.as_os_str().as_encoded_bytes().len() > max_path {
            let _ = std::fs::remove_dir_all(&directory);
            return Err(io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "no private local-socket path fits the platform limit",
            ));
        }
        let listener = (|| {
            let name = path
                .clone()
                .to_fs_name::<interprocess::local_socket::GenericFilePath>()?;
            match interprocess::local_socket::ListenerOptions::new()
                .name(name)
                .mode(0o600)
                .create_sync()
            {
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    let name = path
                        .clone()
                        .to_fs_name::<interprocess::local_socket::GenericFilePath>()?;
                    interprocess::local_socket::ListenerOptions::new()
                        .name(name)
                        .create_sync()
                }
                result => result,
            }
        })();
        let listener = match listener {
            Ok(listener) => listener,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&directory);
                return Err(error);
            }
        };
        if let Err(error) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        {
            drop(listener);
            let _ = std::fs::remove_dir_all(&directory);
            return Err(error);
        }
        let endpoint = match path.to_str() {
            Some(endpoint) => endpoint.to_owned(),
            None => {
                drop(listener);
                let _ = std::fs::remove_dir_all(&directory);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "non-text socket path",
                ));
            }
        };
        Ok((listener, endpoint, Some(directory)))
    }
    #[cfg(windows)]
    {
        use interprocess::local_socket::prelude::*;
        use interprocess::os::windows::local_socket::ListenerOptionsExt;
        use interprocess::os::windows::security_descriptor::SecurityDescriptor;
        use widestring::U16CString;

        // The namespaced form is the bare name: interprocess puts `\\.\pipe\` in front itself, on both ends.
        let endpoint = format!("vtteams-{}", endpoint_seed());
        let name = endpoint
            .clone()
            .to_ns_name::<interprocess::local_socket::GenericNamespaced>()?;
        let sddl = U16CString::from_str("D:P(A;;GA;;;OW)")
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let descriptor = SecurityDescriptor::deserialize(sddl.as_ucstr())?;
        let listener = interprocess::local_socket::ListenerOptions::new()
            .name(name)
            .security_descriptor(descriptor)
            .create_sync()?;
        Ok((listener, endpoint, None))
    }
}

#[cfg(unix)]
fn runtime_directory(seed: &str, max_path: usize) -> io::Result<PathBuf> {
    if let Some(runtime) = crate::config::runtime_dir() {
        let directory = runtime.join("vtteams").join(format!("s-{}", &seed[..16]));
        if directory.join("m").as_os_str().as_encoded_bytes().len() <= max_path
            && teams_client::create_private_dir(&directory).is_ok()
        {
            return Ok(directory);
        }
    }
    if let Ok(cache) = crate::config::cache_dir() {
        let directory = cache.join("agent").join(format!("s-{}", &seed[..16]));
        if directory.join("m").as_os_str().as_encoded_bytes().len() <= max_path
            && teams_client::create_private_dir(&directory).is_ok()
        {
            return Ok(directory);
        }
    }
    let directory = private_temp_directory(seed)?;
    if directory.join("m").as_os_str().as_encoded_bytes().len() <= max_path {
        return Ok(directory);
    }
    let _ = std::fs::remove_dir_all(&directory);
    Err(io::Error::new(
        io::ErrorKind::AddrNotAvailable,
        "no private local-socket path fits the platform limit",
    ))
}

#[cfg(unix)]
fn private_temp_directory(seed: &str) -> io::Result<PathBuf> {
    let directory = crate::config::temp_dir().join(format!("vt-{}", &seed[..24]));
    teams_client::create_private_dir(&directory)?;
    Ok(directory)
}

/// Errors reported by the flag-only bridge entry point.
#[derive(Debug)]
pub enum BridgeError {
    /// The required endpoint environment variable was not present or was empty.
    MissingEndpoint,
    /// Local socket setup or copying failed.
    Io { _source: io::Error },
}

/// Connect to the per-session endpoint and copy both stdio directions independently.
pub fn bridge_stdio() -> Result<(), BridgeError> {
    bridge_endpoint(std::env::var_os(ENDPOINT_ENV))
}

fn bridge_endpoint(endpoint: Option<OsString>) -> Result<(), BridgeError> {
    let endpoint = endpoint
        .filter(|value| !value.is_empty())
        .ok_or(BridgeError::MissingEndpoint)?;
    let endpoint = endpoint.to_str().ok_or(BridgeError::MissingEndpoint)?;
    let stream = connect_endpoint(endpoint).map_err(|_source| BridgeError::Io { _source })?;
    bridge_streams(stream, StdinSource, StdoutSink).map_err(|_source| BridgeError::Io { _source })
}

pub(crate) fn connect_endpoint(endpoint: &str) -> io::Result<interprocess::local_socket::Stream> {
    use interprocess::local_socket::prelude::*;

    #[cfg(unix)]
    let name = Path::new(endpoint).to_fs_name::<interprocess::local_socket::GenericFilePath>()?;
    #[cfg(windows)]
    let name = endpoint.to_ns_name::<interprocess::local_socket::GenericNamespaced>()?;
    interprocess::local_socket::Stream::connect(name)
}

pub(crate) fn bridge_streams<R, W>(
    stream: interprocess::local_socket::Stream,
    input: R,
    output: W,
) -> io::Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    use interprocess::TryClone as _;
    #[cfg(unix)]
    use interprocess::local_socket::traits::Stream as _;

    let incoming = stream.try_clone()?;
    // Windows streams stay blocking (see `serve_connection`); the wait below ends the bridge there instead.
    #[cfg(unix)]
    incoming.set_nonblocking(true)?;
    #[cfg(windows)]
    let last_activity = Arc::new(std::sync::Mutex::new(std::time::Instant::now()));
    let input_done = Arc::new(AtomicBool::new(false));
    let input_error = Arc::new(std::sync::Mutex::new(None));
    let thread_input_done = Arc::clone(&input_done);
    let thread_input_error = Arc::clone(&input_error);
    #[cfg(windows)]
    let input_activity = Arc::clone(&last_activity);
    #[cfg(windows)]
    let output_activity = Arc::clone(&last_activity);
    let (output_result, finished) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("vtteams-mcp-stdin".into())
        .spawn(move || {
            let mut input = input;
            let mut stream = stream;
            let result = copy_input(&mut input, &mut stream);
            if let Err(error) = result
                && let Ok(mut input_error) = thread_input_error.lock()
            {
                *input_error = Some(error.kind());
            }
            thread_input_done.store(true, Ordering::Release);
            #[cfg(windows)]
            if let Ok(mut at) = input_activity.lock() {
                *at = std::time::Instant::now();
            }
        })?;

    let output_done = Arc::clone(&input_done);
    thread::Builder::new()
        .name("vtteams-mcp-stdout".into())
        .spawn(move || {
            let mut stream = incoming;
            let mut output = output;
            let mut buffer = [0u8; 8192];
            let mut drain_deadline = None;
            let result = loop {
                match stream.read(&mut buffer) {
                    Ok(0) => break Ok(()),
                    Ok(read) => {
                        drain_deadline = None;
                        #[cfg(windows)]
                        if let Ok(mut at) = output_activity.lock() {
                            *at = std::time::Instant::now();
                        }
                        if let Err(error) = output.write_all(&buffer[..read]) {
                            break Err(error);
                        }
                        if output.flush().is_err() {
                            break Err(io::ErrorKind::BrokenPipe.into());
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::Interrupted
                        ) =>
                    {
                        if output_done.load(Ordering::Acquire) {
                            let deadline = drain_deadline
                                .get_or_insert_with(|| std::time::Instant::now() + BRIDGE_DRAIN);
                            if std::time::Instant::now() >= *deadline {
                                break Ok(());
                            }
                        }
                        thread::sleep(ACCEPT_POLL);
                    }
                    Err(error) => break Err(error),
                }
            };
            let _ = output_result.send(result);
        })?;
    #[cfg(unix)]
    let output = finished
        .recv()
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "MCP bridge stopped"))?;
    // A blocking read cannot give up by itself, so once the input has ended the bridge ends after `BRIDGE_DRAIN` with
    // nothing more arriving; the reading thread is left to end with the process or when the endpoint closes.
    #[cfg(windows)]
    let output = loop {
        match finished.recv_timeout(ACCEPT_POLL) {
            Ok(result) => break result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let quiet = last_activity
                    .lock()
                    .map(|at| at.elapsed())
                    .unwrap_or(Duration::ZERO);
                if input_done.load(Ordering::Acquire) && quiet >= BRIDGE_DRAIN {
                    break Ok(());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "MCP bridge stopped",
                ));
            }
        }
    };
    output?;
    if let Some(kind) = input_error.lock().ok().and_then(|error| *error) {
        return Err(kind.into());
    }
    Ok(())
}

struct StdinSource;

impl Read for StdinSource {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        io::stdin().lock().read(buffer)
    }
}

struct StdoutSink;

impl Write for StdoutSink {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        io::stdout().lock().write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().lock().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use interprocess::local_socket::traits::Stream as _;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    fn request_until(receiver: &mpsc::Receiver<McpRequest>, timeout: Duration) -> McpRequest {
        receiver
            .recv_timeout(timeout)
            .expect("MCP request not delegated")
    }

    #[test]
    fn per_request_protocol_version_accepts_namespaced_and_short_metadata() {
        let namespaced = json!({
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2025-11-25"
                }
            }
        });
        let short = json!({
            "_meta": {
                "protocolVersion": "2024-11-05"
            }
        });
        assert_eq!(
            request_protocol_version(&namespaced).as_deref(),
            Some("2025-11-25")
        );
        assert_eq!(
            request_protocol_version(&short).as_deref(),
            Some("2024-11-05")
        );
        assert_eq!(request_protocol_version(&json!({})), None);
    }

    fn exchange(stream: &mut interprocess::local_socket::Stream, request: &Value) -> Value {
        let mut bytes = serde_json::to_vec(request).unwrap();
        bytes.push(b'\n');
        stream.write_all(&bytes).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut response = Vec::new();
        let mut byte = [0u8; 1];
        while Instant::now() < deadline {
            if stream.read(&mut byte).unwrap() == 0 {
                break;
            }
            if byte[0] == b'\n' {
                return serde_json::from_slice(&response).unwrap();
            }
            response.push(byte[0]);
        }
        panic!("MCP response did not arrive");
    }

    /// Bound a test's reads so a silent server fails it instead of hanging it. Named pipes cannot time out a read, so on
    /// Windows a missing answer waits for the test runner's own limit.
    fn read_within_two_seconds(stream: &mut interprocess::local_socket::Stream) {
        #[cfg(unix)]
        stream
            .set_recv_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        #[cfg(windows)]
        let _ = stream;
    }

    fn initialized_stream(endpoint: &str) -> interprocess::local_socket::Stream {
        let mut stream = connect_endpoint(endpoint).unwrap();
        read_within_two_seconds(&mut stream);
        let initialized = exchange(
            &mut stream,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": MCP_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "fixture", "version": "test" }
                }
            }),
        );
        assert_eq!(initialized["result"]["protocolVersion"], MCP_VERSION);
        stream
    }

    #[test]
    fn discovery_and_tool_result_round_trip_over_the_local_endpoint() {
        let (requests, received) = mpsc::channel();
        let mut endpoint = McpEndpoint::spawn(SessionId::new(7), requests).unwrap();
        let mut stream = initialized_stream(endpoint.endpoint());
        stream
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
            )
            .unwrap();
        let list = request_until(&received, Duration::from_secs(2));
        assert_eq!(list.session, SessionId::new(7));
        assert!(matches!(list.method, McpMethod::ListTools));
        list.response
            .send(McpResponse::Result(json!({
                "tools": [{
                    "name": "teams_me",
                    "description": "profile",
                    "inputSchema": { "type": "object" }
                }]
            })))
            .unwrap();
        let listed = {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut bytes = Vec::new();
            let mut byte = [0u8; 1];
            while Instant::now() < deadline {
                if stream.read(&mut byte).unwrap() == 0 {
                    break;
                }
                if byte[0] == b'\n' {
                    break;
                }
                bytes.push(byte[0]);
            }
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        assert_eq!(listed["id"], 2);
        assert_eq!(listed["result"]["tools"][0]["name"], "teams_me");

        let call_request = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "teams_me", "arguments": {} }
        });
        let mut call_bytes = serde_json::to_vec(&call_request).unwrap();
        call_bytes.push(b'\n');
        stream.write_all(&call_bytes).unwrap();
        let call = request_until(&received, Duration::from_secs(2));
        assert!(matches!(
            call.method,
            McpMethod::Call { name, .. } if name == "teams_me"
        ));
        call.response
            .send(McpResponse::Result(json!({
                "content": [{ "type": "text", "text": "fixture result" }],
                "isError": false
            })))
            .unwrap();
        let call_result = {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut bytes = Vec::new();
            let mut byte = [0u8; 1];
            while Instant::now() < deadline {
                if stream.read(&mut byte).unwrap() == 0 {
                    break;
                }
                if byte[0] == b'\n' {
                    break;
                }
                bytes.push(byte[0]);
            }
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        assert_eq!(call_result["id"], 3);
        assert_eq!(
            call_result["result"]["content"][0]["text"],
            "fixture result"
        );
        endpoint.shutdown();
    }

    #[test]
    fn initialized_notification_cannot_skip_the_initialize_request() {
        let (requests, _received) = mpsc::channel();
        let endpoint = McpEndpoint::spawn(SessionId::new(13), requests).unwrap();
        let mut stream = connect_endpoint(endpoint.endpoint()).unwrap();
        read_within_two_seconds(&mut stream);
        let mut notification = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .unwrap();
        notification.push(b'\n');
        stream.write_all(&notification).unwrap();
        let response = exchange(
            &mut stream,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        );
        assert_eq!(response["error"]["code"], -32002);
    }

    #[test]
    fn bridge_copies_both_directions() {
        let (requests, received) = mpsc::channel();
        let mut endpoint = McpEndpoint::spawn(SessionId::new(11), requests).unwrap();
        let output = Arc::new(Mutex::new(Vec::new()));
        bridge_streams(
            connect_endpoint(endpoint.endpoint()).unwrap(),
            std::io::Cursor::new(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\"}}\n"
                    .to_vec(),
            ),
            SharedWriter(Arc::clone(&output)),
        )
        .unwrap();
        let output = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        assert!(output.contains("\"protocolVersion\":\"2025-11-25\""));
        assert!(received.try_recv().is_err());
        endpoint.shutdown();
    }

    struct SharedWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn missing_bridge_endpoint_is_reported_without_environment_mutation() {
        assert!(matches!(
            bridge_endpoint(None),
            Err(BridgeError::MissingEndpoint)
        ));
    }

    #[test]
    fn disconnect_releases_the_private_socket() {
        let (requests, received) = mpsc::channel();
        let mut endpoint = McpEndpoint::spawn(SessionId::new(9), requests).unwrap();
        let endpoint_path = endpoint.endpoint().to_owned();
        let stream = initialized_stream(&endpoint_path);
        drop(stream);
        assert!(received.recv_timeout(Duration::from_millis(100)).is_err());
        endpoint.shutdown();
        #[cfg(unix)]
        assert!(!Path::new(&endpoint_path).exists());
    }

    #[cfg(unix)]
    #[test]
    fn endpoint_directory_and_socket_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let (requests, _received) = mpsc::channel();
        let endpoint = McpEndpoint::spawn(SessionId::new(12), requests).unwrap();
        let path = Path::new(endpoint.endpoint());
        let directory_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let socket_mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(directory_mode, 0o700);
        assert_eq!(socket_mode, 0o600);
    }
}
