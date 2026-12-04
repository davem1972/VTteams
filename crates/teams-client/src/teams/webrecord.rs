//! Record the shape of what the Teams web app itself sends, for learning how it does something this library does not
//! do yet (uploading a file, say) without recording anything personal.
//!
//! [`record_web_traffic`] opens the private browser profile in a visible window and watches, over the DevTools
//! protocol, every request the app's pages, frames and workers make with `fetch` or `XMLHttpRequest`. Each finished
//! exchange becomes one file in a [`ShapeRecorder`]'s directory, masked as that recorder masks the library's own
//! exchanges: the method, the host (a tenant's own SharePoint or storage name masked), the path with its identifiers
//! masked, the query's key names, the status, the header names with their values masked, and the structure of JSON
//! bodies with every value reduced to character classes. Credential headers (`Authorization`, cookies, anything named
//! like a token or a key) are replaced outright, and a body that is not JSON (a file being uploaded, a picture) is
//! recorded only as its size and media type. Nothing is ever sent by the recorder: the person uses Teams as usual and the
//! recorder only listens.

use super::browser::{Browser, BrowserOptions, Cdp, Deadline, find_browser};
use crate::error::Result;
use crate::record::{ShapeRecorder, mask_path, mask_string, mask_value, plain_key, secret_key};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A recording ends by itself after this long, in case it is forgotten.
const MAX_RECORDING: Duration = Duration::from_secs(2 * 60 * 60);
/// At most this many exchanges are written; the rest are counted as dropped.
const MAX_EXCHANGES: usize = 5_000;
/// At most this many requests are followed at once; more are dropped.
const MAX_PENDING: usize = 2_000;
/// A response body larger than this is recorded by size only, not read.
const MAX_BODY_READ: u64 = 2 * 1024 * 1024;
/// How much of a request's body the browser includes in its events.
const MAX_POST_DATA: u64 = 64 * 1024;
/// A browser whose last page has been gone this long is taken to be finished with (on macOS, closing the window
/// leaves the browser running).
const NO_PAGE_GRACE: Duration = Duration::from_secs(3);

/// Header values that say how a body is framed, never whose it is, and are kept as they are.
const PLAIN_HEADERS: [&str; 7] = [
    "content-type",
    "accept",
    "content-encoding",
    "content-length",
    "content-range",
    "x-ms-blob-type",
    "x-ms-version",
];

/// Header names that carry a credential besides those [`secret_key`] recognises.
const CREDENTIAL_HEADERS: [&str; 4] = ["authentication", "x-skypetoken", "x-ms-skype-token", "key"];

/// Hosts of telemetry, which are many and say nothing about how a feature works.
const TELEMETRY_SUFFIXES: [&str; 3] = [
    "events.data.microsoft.com",
    "aria.microsoft.com",
    "clarity.ms",
];

/// Host suffixes under which the first label names a tenant or a customer's storage account.
const TENANT_SUFFIXES: [&str; 4] = [
    ".sharepoint.com",
    ".sharepoint-df.com",
    ".blob.core.windows.net",
    ".sharepoint.us",
];

/// What a recording came to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebRecording {
    /// Exchanges written.
    pub recorded: usize,
    /// Exchanges not written: over the limit, or still unanswered when the recording ended.
    pub dropped: usize,
}

/// Open the private browser profile in a visible window on the Teams web app and record the masked shape of every
/// request its pages and workers make (see the module documentation), until the window is closed, `stop` is set, or two
/// hours pass. Then the browser is asked to quit.
///
/// The browser's debugging port is open on loopback while it runs, readable by every user of the computer, as during
/// a sign-in. Nothing else may use the profile meanwhile: a vtteams that renews its sign-in would close this browser.
///
/// # Errors
/// A browser that cannot be found or started, or whose DevTools connection fails.
pub fn record_web_traffic(
    options: &BrowserOptions,
    recorder: &ShapeRecorder,
    stop: &AtomicBool,
) -> Result<WebRecording> {
    let exe = find_browser(options.executable.as_deref())?;
    let browser = Browser::launch(
        &exe,
        &options.profile_dir,
        false,
        Deadline::after(Duration::from_secs(30)),
    )?;
    let by = Deadline::after(MAX_RECORDING);
    let (port, path) = browser.endpoint();
    let result = Cdp::open(port, path, by)
        .map_err(Into::into)
        .and_then(|mut cdp| watch(&mut cdp, &browser, recorder, stop, by));
    browser.close();
    result
}

fn watch(
    cdp: &mut Cdp,
    browser: &Browser,
    recorder: &ShapeRecorder,
    stop: &AtomicBool,
    by: Deadline,
) -> Result<WebRecording> {
    let mut rec = Recording::new(recorder);
    for out in rec.start() {
        cdp.send_raw(&out)?;
    }
    let mut pageless_since: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) && !by.passed() && !browser.exited() {
        match cdp.next_message(Duration::from_millis(250)) {
            Ok(Some(message)) => {
                for out in rec.on_message(&message) {
                    cdp.send_raw(&out)?;
                }
            }
            Ok(None) => {}
            // The browser drops the connection as it quits.
            Err(e) => {
                log::debug!("web recording: the DevTools connection ended ({e})");
                break;
            }
        }
        if rec.had_page && rec.pages() == 0 {
            if pageless_since.get_or_insert_with(Instant::now).elapsed() >= NO_PAGE_GRACE {
                break;
            }
        } else {
            pageless_since = None;
        }
    }
    let summary = rec.finish();
    log::info!(
        "web recording: {} exchange(s) recorded, {} dropped",
        summary.recorded,
        summary.dropped
    );
    Ok(summary)
}

/// One request being followed, its parts already masked.
struct Pending {
    target: String,
    resource: String,
    method: String,
    url: Value,
    request_headers: Value,
    request: Value,
    status: Option<u64>,
    mime: Option<String>,
    response_headers: Value,
    started: Instant,
}

/// The state of a recording: which targets are attached, which requests are open. It takes DevTools messages and
/// returns the commands to send, so it runs without a browser in tests.
struct Recording<'a> {
    recorder: &'a ShapeRecorder,
    /// Session id to the type of its target (`page`, `iframe`, `worker`, `service_worker`, ...).
    sessions: HashMap<String, String>,
    /// Targets attached already, so one reached two ways is not recorded twice.
    attached: HashSet<String>,
    /// Requests keyed by session and request id.
    pending: HashMap<(String, String), Pending>,
    /// Command ids of body reads, to the request each is for.
    bodies: HashMap<u64, (String, String)>,
    next_id: u64,
    had_page: bool,
    summary: WebRecording,
}

impl<'a> Recording<'a> {
    fn new(recorder: &'a ShapeRecorder) -> Self {
        Self {
            recorder,
            sessions: HashMap::new(),
            attached: HashSet::new(),
            pending: HashMap::new(),
            bodies: HashMap::new(),
            next_id: 0,
            had_page: false,
            summary: WebRecording::default(),
        }
    }

    fn command(&mut self, method: &str, params: Value, session: Option<&str>) -> Value {
        self.next_id += 1;
        let mut out = json!({ "id": self.next_id, "method": method, "params": params });
        if let Some(s) = session {
            out["sessionId"] = json!(s);
        }
        out
    }

    /// The first commands, on the browser's own connection: attach to every page and worker there is and will be,
    /// each paused until its network events are on.
    fn start(&mut self) -> Vec<Value> {
        vec![
            self.command(
                "Target.setAutoAttach",
                json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
                None,
            ),
            self.command(
                "Target.setDiscoverTargets",
                json!({ "discover": true }),
                None,
            ),
        ]
    }

    fn pages(&self) -> usize {
        self.sessions.values().filter(|t| *t == "page").count()
    }

    fn on_message(&mut self, m: &Value) -> Vec<Value> {
        if let Some(id) = m["id"].as_u64() {
            if let Some(key) = self.bodies.remove(&id) {
                self.body_read(&key, &m["result"]);
            }
            return Vec::new();
        }
        let session = m["sessionId"].as_str().unwrap_or("").to_string();
        let p = &m["params"];
        match m["method"].as_str().unwrap_or("") {
            "Target.targetCreated" => self.target_created(p),
            "Target.attachedToTarget" => self.attached_to_target(p),
            "Target.detachedFromTarget" => {
                if let Some(gone) = p["sessionId"].as_str() {
                    self.sessions.remove(gone);
                    if let Some(target) = p["targetId"].as_str() {
                        self.attached.remove(target);
                    }
                    let before = self.pending.len();
                    self.pending.retain(|(s, _), _| s != gone);
                    self.summary.dropped += before - self.pending.len();
                }
                Vec::new()
            }
            "Target.targetDestroyed" => {
                if let Some(target) = p["targetId"].as_str() {
                    self.attached.remove(target);
                }
                Vec::new()
            }
            "Network.requestWillBeSent" => {
                self.request(&session, p);
                Vec::new()
            }
            "Network.responseReceived" => {
                self.response(&session, p);
                Vec::new()
            }
            "Network.loadingFinished" => self.finished(&session, p),
            "Network.loadingFailed" => {
                let key = (session, p["requestId"].as_str().unwrap_or("").to_string());
                let error = p["errorText"].as_str().unwrap_or("");
                let failed = if is_net_error(error) {
                    json!(error)
                } else {
                    json!(mask_string(error))
                };
                self.write(&key, json!({ "failed": failed }));
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// A target discovered that no auto-attach reached (a service worker of another page, say).
    fn target_created(&mut self, p: &Value) -> Vec<Value> {
        let info = &p["targetInfo"];
        let (Some(id), Some(kind)) = (info["targetId"].as_str(), info["type"].as_str()) else {
            return Vec::new();
        };
        if !matches!(kind, "page" | "service_worker" | "shared_worker")
            || self.attached.contains(id)
        {
            return Vec::new();
        }
        vec![self.command(
            "Target.attachToTarget",
            json!({ "targetId": id, "flatten": true }),
            None,
        )]
    }

    fn attached_to_target(&mut self, p: &Value) -> Vec<Value> {
        let Some(session) = p["sessionId"].as_str() else {
            return Vec::new();
        };
        let info = &p["targetInfo"];
        let target = info["targetId"].as_str().unwrap_or("");
        let kind = info["type"].as_str().unwrap_or("").to_string();
        let mut out = Vec::new();
        let waiting = p["waitingForDebugger"].as_bool().unwrap_or(false);
        // Reached a second way: let it go on, and follow it only once.
        if !target.is_empty() && !self.attached.insert(target.to_string()) {
            if waiting {
                out.push(self.command("Runtime.runIfWaitingForDebugger", json!({}), Some(session)));
            }
            out.push(self.command(
                "Target.detachFromTarget",
                json!({ "sessionId": session }),
                None,
            ));
            return out;
        }
        if kind == "page" {
            self.had_page = true;
        }
        self.sessions.insert(session.to_string(), kind.clone());
        if matches!(
            kind.as_str(),
            "page" | "iframe" | "worker" | "service_worker" | "shared_worker"
        ) {
            out.push(self.command(
                "Network.enable",
                json!({ "maxPostDataSize": MAX_POST_DATA }),
                Some(session),
            ));
            out.push(self.command(
                "Target.setAutoAttach",
                json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
                Some(session),
            ));
        }
        if waiting {
            out.push(self.command("Runtime.runIfWaitingForDebugger", json!({}), Some(session)));
        }
        out
    }

    fn request(&mut self, session: &str, p: &Value) {
        let Some(id) = p["requestId"].as_str() else {
            return;
        };
        let key = (session.to_string(), id.to_string());
        // A redirect reuses the request id: what was being followed ends with the redirect's answer.
        if let Some(redirect) = p.get("redirectResponse")
            && let Some(pending) = self.pending.get_mut(&key)
        {
            pending.status = redirect["status"].as_u64();
            pending.response_headers = mask_headers(&redirect["headers"]);
            self.write(&key, Value::Null);
        }
        let resource = p["type"].as_str().unwrap_or("Other");
        let request = &p["request"];
        let url = request["url"].as_str().unwrap_or("");
        if !matches!(resource, "XHR" | "Fetch" | "Other") || !worth_recording(url) {
            return;
        }
        if self.pending.len() >= MAX_PENDING {
            self.summary.dropped += 1;
            return;
        }
        let headers = &request["headers"];
        let content_type = header(headers, "content-type").unwrap_or("");
        let body = request_body(request, content_type);
        self.pending.insert(
            key,
            Pending {
                target: self.sessions.get(session).cloned().unwrap_or_default(),
                resource: resource.to_string(),
                method: mask_method(request["method"].as_str().unwrap_or("")),
                url: mask_url(url),
                request_headers: mask_headers(headers),
                request: body,
                status: None,
                mime: None,
                response_headers: Value::Null,
                started: Instant::now(),
            },
        );
    }

    fn response(&mut self, session: &str, p: &Value) {
        let key = (
            session.to_string(),
            p["requestId"].as_str().unwrap_or("").to_string(),
        );
        if let Some(pending) = self.pending.get_mut(&key) {
            let r = &p["response"];
            pending.status = r["status"].as_u64();
            pending.mime = r["mimeType"].as_str().map(media_type);
            pending.response_headers = mask_headers(&r["headers"]);
        }
    }

    fn finished(&mut self, session: &str, p: &Value) -> Vec<Value> {
        let id = p["requestId"].as_str().unwrap_or("").to_string();
        let key = (session.to_string(), id.clone());
        let Some(pending) = self.pending.get(&key) else {
            return Vec::new();
        };
        let size = p["encodedDataLength"].as_f64().map_or(0, |n| n as u64);
        let json_body = pending.mime.as_deref().is_some_and(|m| m.contains("json"));
        if json_body && size <= MAX_BODY_READ {
            let out = self.command(
                "Network.getResponseBody",
                json!({ "requestId": id }),
                Some(session),
            );
            self.bodies.insert(self.next_id, key);
            return vec![out];
        }
        let kind = pending.mime.clone().unwrap_or_default();
        self.write(&key, json!({ "bytes": size, "type": kind }));
        Vec::new()
    }

    fn body_read(&mut self, key: &(String, String), result: &Value) {
        let body = result["body"].as_str().unwrap_or("");
        let shape = if result["base64Encoded"].as_bool().unwrap_or(false) {
            json!({ "bytes": body.len() / 4 * 3, "type": "binary" })
        } else {
            serde_json::from_str::<Value>(body).map_or_else(
                |_| json!({ "chars": body.chars().count(), "type": "not JSON" }),
                |v| mask_value(&v),
            )
        };
        self.write(key, shape);
    }

    /// Write the request `key` with `response` as its answer's shape, and stop following it.
    fn write(&mut self, key: &(String, String), response: Value) {
        let Some(p) = self.pending.remove(key) else {
            return;
        };
        if self.summary.recorded >= MAX_EXCHANGES {
            self.summary.dropped += 1;
            return;
        }
        let mut doc = Map::new();
        doc.insert("target".into(), json!(p.target));
        doc.insert("resource".into(), json!(p.resource));
        doc.insert("method".into(), json!(p.method));
        if let Value::Object(url) = p.url {
            doc.extend(url);
        }
        doc.insert("status".into(), json!(p.status));
        doc.insert("ms".into(), json!(p.started.elapsed().as_millis() as u64));
        doc.insert("request_headers".into(), p.request_headers);
        doc.insert("request".into(), p.request);
        doc.insert("response_type".into(), json!(p.mime));
        doc.insert("response_headers".into(), p.response_headers);
        doc.insert("response".into(), response);
        self.recorder.write("web", &Value::Object(doc));
        self.summary.recorded += 1;
    }

    fn finish(self) -> WebRecording {
        WebRecording {
            dropped: self.summary.dropped + self.pending.len(),
            ..self.summary
        }
    }
}

/// Whether a request is one to record: https (a `data:` or `blob:` address is local) and not telemetry.
fn worth_recording(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some_and(|h| {
                !TELEMETRY_SUFFIXES
                    .iter()
                    .any(|s| h == *s || h.ends_with(&format!(".{s}")))
            })
    })
}

/// A Chromium network error name (`net::ERR_ABORTED`) is kept; anything else is masked.
fn is_net_error(text: &str) -> bool {
    text.strip_prefix("net::ERR_").is_some_and(|rest| {
        !rest.is_empty() && rest.chars().all(|c| c.is_ascii_uppercase() || c == '_')
    })
}

/// An HTTP method is a short upper-case word; anything else is masked.
fn mask_method(method: &str) -> String {
    if !method.is_empty() && method.len() <= 10 && method.chars().all(|c| c.is_ascii_uppercase()) {
        method.to_string()
    } else {
        mask_string(method)
    }
}

/// `host`, `path` and `query_keys` of an address, as the shape recorder writes them, with a tenant's own name in the
/// host masked.
fn mask_url(url: &str) -> Value {
    let Ok(u) = url::Url::parse(url) else {
        return json!({ "host": null, "path": mask_string(url), "query_keys": [] });
    };
    let host = u.host_str().unwrap_or("");
    let host = TENANT_SUFFIXES
        .iter()
        .find_map(|s| {
            host.strip_suffix(s)
                .map(|tenant| format!("{}{s}", mask_string(tenant)))
        })
        .unwrap_or_else(|| host.to_string());
    let keys: Vec<String> = u
        .query_pairs()
        .map(|(k, _)| {
            if plain_key(&k) {
                k.into_owned()
            } else {
                mask_string(&k)
            }
        })
        .collect();
    json!({ "host": host, "path": mask_path(u.path()), "query_keys": keys })
}

/// A DevTools header object with each value masked, credentials replaced, and framing values kept.
fn mask_headers(headers: &Value) -> Value {
    let Some(map) = headers.as_object() else {
        return Value::Null;
    };
    let mut out = Map::new();
    for (name, value) in map {
        let lower = name.to_ascii_lowercase();
        let text = value.as_str().unwrap_or("");
        let shown = if secret_key(&lower)
            || CREDENTIAL_HEADERS.contains(&lower.as_str())
            || lower.contains("auth")
            || lower.ends_with("-key")
            || lower.contains("signature")
        {
            match token_audience(text) {
                Some(who) => json!(format!("<redacted, {} chars, {who}>", text.len())),
                None => json!(format!("<redacted, {} chars>", text.len())),
            }
        } else if PLAIN_HEADERS.contains(&lower.as_str()) {
            json!(plain_header(&lower, text))
        } else if lower == "location" || lower == "content-location" {
            mask_url(text)
        } else {
            json!(mask_string(text))
        };
        let key = if plain_key(&lower) {
            lower
        } else {
            mask_string(&lower)
        };
        out.insert(key, shown);
    }
    Value::Object(out)
}

/// Whom a bearer token is for: its `aud` and `scp` claims, which name a service and its permissions, never a person.
/// An audience that is an address has a tenant's own name in its host masked; anything that is not plainly a service
/// name or a permission is masked. The rest of the token, its signature included, is never read.
fn token_audience(value: &str) -> Option<String> {
    let token = value
        .strip_prefix("Bearer ")
        .or(value.strip_prefix("bearer "))?;
    let claims = super::auth::jwt_claims(token.trim())?;
    let aud = claims["aud"].as_str()?;
    let aud = match url::Url::parse(aud) {
        Ok(u) if u.scheme() == "https" => {
            let host = mask_url(aud)["host"].as_str().unwrap_or("").to_string();
            let path = if u.path() == "/" { "" } else { u.path() };
            format!("https://{host}{}", mask_path(path))
        }
        _ if aud.len() == 36 && aud.chars().all(|c| c.is_ascii_hexdigit() || c == '-') => {
            aud.to_string()
        }
        _ => mask_string(aud),
    };
    let scopes: Vec<String> = claims["scp"]
        .as_str()
        .unwrap_or("")
        .split_whitespace()
        .map(|s| {
            if plain_key(s) {
                s.to_string()
            } else {
                mask_string(s)
            }
        })
        .collect();
    Some(if scopes.is_empty() {
        format!("aud {aud}")
    } else {
        format!("aud {aud}, scp {}", scopes.join(" "))
    })
}

/// A framing header's value. Only its media type and parameter names are kept from a `Content-Type`, since a
/// parameter (a multipart boundary, a file name) can be anything; any other is kept when it is plainly a framing value.
fn plain_header(name: &str, value: &str) -> String {
    if name == "content-type" || name == "accept" {
        return value
            .split(',')
            .map(|item| {
                let mut parts = item.split(';').map(str::trim);
                let media = media_type(parts.next().unwrap_or(""));
                let params: Vec<String> = parts
                    .map(|p| {
                        let key = p.split('=').next().unwrap_or("").trim();
                        if plain_key(key) {
                            format!("{key}=…")
                        } else {
                            "…".to_string()
                        }
                    })
                    .collect();
                std::iter::once(media)
                    .chain(params)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .collect::<Vec<_>>()
            .join(", ");
    }
    if value.len() <= 80
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '/' | '*' | ',' | '.' | '=')
        })
    {
        value.to_string()
    } else {
        mask_string(value)
    }
}

/// A media type (`application/json`) is kept when it is one; anything else is masked.
fn media_type(text: &str) -> String {
    let t = text.trim().to_ascii_lowercase();
    let ok = t.len() <= 80
        && t.split_once('/').is_some_and(|(a, b)| {
            [a, b].iter().all(|s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.' | '*'))
            })
        });
    if ok { t } else { mask_string(text) }
}

/// The value of a header, whatever the case of its name.
fn header<'v>(headers: &'v Value, name: &str) -> Option<&'v str> {
    headers
        .as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .and_then(|(_, v)| v.as_str())
}

/// The shape of a request's body: JSON masked as structure, a form as its key names, anything else (a file, a
/// picture) as its size and media type only.
fn request_body(request: &Value, content_type: &str) -> Value {
    let text = request["postData"].as_str();
    let has_body = text.is_some() || request["hasPostData"].as_bool().unwrap_or(false);
    if !has_body {
        return Value::Null;
    }
    let kind = media_type(content_type.split(';').next().unwrap_or(""));
    if let Some(text) = text {
        let trimmed = text.trim_start();
        if (kind.contains("json") || trimmed.starts_with('{') || trimmed.starts_with('['))
            && let Ok(v) = serde_json::from_str::<Value>(text)
        {
            return mask_value(&v);
        }
        if kind == "application/x-www-form-urlencoded" {
            let keys: Vec<String> = url::form_urlencoded::parse(text.as_bytes())
                .map(|(k, _)| {
                    if plain_key(&k) {
                        k.into_owned()
                    } else {
                        mask_string(&k)
                    }
                })
                .collect();
            return json!({ "form_keys": keys });
        }
        return json!({ "bytes": text.len(), "type": kind });
    }
    // Too large, or not text: the browser gives only its pieces, base64-encoded. Their size is enough.
    let bytes: usize = request["postDataEntries"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| e["bytes"].as_str())
                .map(|b| b.len() / 4 * 3)
                .sum()
        })
        .unwrap_or(0);
    json!({ "bytes": if bytes > 0 { json!(bytes) } else { Value::Null }, "type": kind })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    fn recorded(dir: &TestDir) -> Vec<Value> {
        let mut files: Vec<_> = std::fs::read_dir(&**dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        files
            .iter()
            .map(|f| serde_json::from_slice(&std::fs::read(f).unwrap()).unwrap())
            .collect()
    }

    fn event(session: &str, method: &str, params: Value) -> Value {
        json!({ "sessionId": session, "method": method, "params": params })
    }

    fn attach(
        rec: &mut Recording<'_>,
        session: &str,
        target: &str,
        kind: &str,
        waiting: bool,
    ) -> Vec<Value> {
        rec.on_message(&json!({
            "method": "Target.attachedToTarget",
            "params": { "sessionId": session, "waitingForDebugger": waiting,
                        "targetInfo": { "targetId": target, "type": kind, "url": "https://teams.microsoft.com/v2/" } }
        }))
    }

    fn methods(out: &[Value]) -> Vec<(&str, Option<&str>)> {
        out.iter()
            .map(|c| (c["method"].as_str().unwrap(), c["sessionId"].as_str()))
            .collect()
    }

    #[test]
    fn a_new_target_has_its_network_on_before_it_is_let_go_and_one_reached_twice_is_followed_once()
    {
        let dir = TestDir::new("webrec-attach");
        let recorder = ShapeRecorder::new(&*dir).unwrap();
        let mut rec = Recording::new(&recorder);
        let first = attach(&mut rec, "S1", "T1", "page", true);
        assert_eq!(
            methods(&first),
            [
                ("Network.enable", Some("S1")),
                ("Target.setAutoAttach", Some("S1")),
                ("Runtime.runIfWaitingForDebugger", Some("S1")),
            ]
        );
        let again = attach(&mut rec, "S2", "T1", "page", true);
        assert_eq!(
            methods(&again),
            [
                ("Runtime.runIfWaitingForDebugger", Some("S2")),
                ("Target.detachFromTarget", None)
            ]
        );
        assert_eq!(rec.pages(), 1);
        // A discovered target that is attached already is left alone; a new service worker is attached.
        let known = json!({ "method": "Target.targetCreated", "params": { "targetInfo": { "targetId": "T1", "type": "page" } } });
        assert!(rec.on_message(&known).is_empty());
        let worker = json!({ "method": "Target.targetCreated", "params": { "targetInfo": { "targetId": "W", "type": "service_worker" } } });
        assert_eq!(
            methods(&rec.on_message(&worker)),
            [("Target.attachToTarget", None)]
        );
        rec.on_message(&json!({ "method": "Target.detachedFromTarget", "params": { "sessionId": "S1", "targetId": "T1" } }));
        assert_eq!(rec.pages(), 0);
        assert!(rec.had_page);
    }

    const SECRETS: [&str; 8] = [
        "eyJhbGciOiJSUzI1NiJ9.payload.signature",
        "skypetoken-value",
        "Quarterly plan.docx",
        "secret cookie",
        "Ada Lovelace",
        "contoso",
        "PNGDATA",
        "boundary-xyz",
    ];

    #[test]
    fn an_upload_is_recorded_as_its_shape_with_no_token_name_tenant_or_file_content() {
        let dir = TestDir::new("webrec-upload");
        let recorder = ShapeRecorder::new(&*dir).unwrap();
        let mut rec = Recording::new(&recorder);
        attach(&mut rec, "S", "T", "page", false);
        // A JSON request naming the file, then the file's bytes, each answered.
        rec.on_message(&event("S", "Network.requestWillBeSent", json!({
            "requestId": "1", "type": "Fetch",
            "request": { "url": "https://contoso-my.sharepoint.com/personal/ada_contoso_com/_api/v2.0/drive/items/root:/Quarterly%20plan.docx:/createUploadSession?select=id",
                         "method": "POST",
                         "headers": { "Authorization": "Bearer eyJhbGciOiJSUzI1NiJ9.payload.signature",
                                      "Content-Type": "application/json",
                                      "X-Skypetoken": "skypetoken-value",
                                      "Cookie": "secret cookie",
                                      "X-Client-Name": "Ada Lovelace" },
                         "postData": r#"{"item":{"name":"Quarterly plan.docx","@microsoft.graph.conflictBehavior":"rename"}}"# }
        })));
        rec.on_message(&event("S", "Network.responseReceived", json!({
            "requestId": "1", "type": "Fetch",
            "response": { "status": 200, "mimeType": "application/json",
                          "headers": { "Set-Cookie": "secret cookie", "Content-Type": "application/json; charset=utf-8" } }
        })));
        let read = rec.on_message(&event(
            "S",
            "Network.loadingFinished",
            json!({ "requestId": "1", "encodedDataLength": 300 }),
        ));
        assert_eq!(methods(&read), [("Network.getResponseBody", Some("S"))]);
        rec.on_message(&json!({ "id": read[0]["id"], "result": {
            "body": r#"{"uploadUrl":"https://contoso-my.sharepoint.com/upload?tempauth=eyJhbGciOiJSUzI1NiJ9.payload.signature","name":"Quarterly plan.docx"}"#,
            "base64Encoded": false } }));
        rec.on_message(&event("S", "Network.requestWillBeSent", json!({
            "requestId": "2", "type": "XHR",
            "request": { "url": "https://contoso-my.sharepoint.com/upload?tempauth=eyJhbGciOiJSUzI1NiJ9.payload.signature",
                         "method": "PUT",
                         "headers": { "Content-Type": "multipart/form-data; boundary=boundary-xyz", "Content-Range": "bytes 0-6/7" },
                         "postData": "PNGDATA" }
        })));
        rec.on_message(&event("S", "Network.responseReceived", json!({
            "requestId": "2", "response": { "status": 201, "mimeType": "image/png", "headers": {} } })));
        assert!(
            rec.on_message(&event(
                "S",
                "Network.loadingFinished",
                json!({ "requestId": "2", "encodedDataLength": 7 })
            ))
            .is_empty()
        );
        // A stylesheet and telemetry are not recorded.
        for (id, kind, url) in [
            ("3", "Stylesheet", "https://teams.microsoft.com/a.css"),
            (
                "4",
                "XHR",
                "https://browser.events.data.microsoft.com/OneCollector",
            ),
        ] {
            rec.on_message(&event("S", "Network.requestWillBeSent", json!({ "requestId": id, "type": kind, "request": { "url": url, "method": "POST", "headers": {} } })));
            rec.on_message(&event(
                "S",
                "Network.loadingFinished",
                json!({ "requestId": id, "encodedDataLength": 1 }),
            ));
        }
        let summary = rec.finish();
        assert_eq!(
            summary,
            WebRecording {
                recorded: 2,
                dropped: 0
            }
        );

        let files = recorded(&dir);
        let all: String = files.iter().map(Value::to_string).collect();
        for secret in SECRETS {
            assert!(!all.contains(secret), "{secret} reached a record: {all}");
        }
        let (create, put) = (&files[0], &files[1]);
        assert_eq!(create["method"], "POST");
        assert_eq!(create["host"], "aaaaaaa-aa.sharepoint.com");
        assert_eq!(create["query_keys"], json!(["select"]));
        assert_eq!(create["status"], 200);
        assert!(
            create["request_headers"]["authorization"]
                .as_str()
                .unwrap()
                .starts_with("<redacted")
        );
        assert!(
            create["request_headers"]["x-skypetoken"]
                .as_str()
                .unwrap()
                .starts_with("<redacted")
        );
        assert_eq!(
            create["request_headers"]["content-type"],
            "application/json"
        );
        assert_eq!(
            create["response_headers"]["content-type"],
            "application/json; charset=…"
        );
        assert!(
            create["request"]["item"]
                .get("@microsoft.graph.conflictBehavior")
                .is_some()
        );
        assert!(create["response"].get("uploadUrl").is_some());
        assert_eq!(put["method"], "PUT");
        assert_eq!(put["query_keys"], json!(["tempauth"]));
        assert_eq!(
            put["request"],
            json!({ "bytes": 7, "type": "multipart/form-data" })
        );
        assert_eq!(
            put["request_headers"]["content-type"],
            "multipart/form-data; boundary=…"
        );
        assert_eq!(put["request_headers"]["content-range"], "bytes 0-6/7");
        assert_eq!(put["response"], json!({ "bytes": 7, "type": "image/png" }));
    }

    #[test]
    fn a_form_keeps_only_its_key_names_and_a_failure_only_a_network_error_name() {
        let dir = TestDir::new("webrec-form");
        let recorder = ShapeRecorder::new(&*dir).unwrap();
        let mut rec = Recording::new(&recorder);
        attach(&mut rec, "S", "T", "page", false);
        rec.on_message(&event("S", "Network.requestWillBeSent", json!({
            "requestId": "1", "type": "XHR",
            "request": { "url": "https://login.microsoftonline.com/common/oauth2/v2.0/token", "method": "POST",
                         "headers": { "content-type": "application/x-www-form-urlencoded" },
                         "postData": "grant_type=refresh_token&refresh_token=skypetoken-value&client_id=contoso" } })));
        rec.on_message(&event(
            "S",
            "Network.loadingFailed",
            json!({ "requestId": "1", "errorText": "net::ERR_ABORTED" }),
        ));
        rec.on_message(&event("S", "Network.requestWillBeSent", json!({
            "requestId": "2", "type": "Fetch",
            "request": { "url": "https://teams.microsoft.com/api/x", "method": "GET", "headers": {} } })));
        rec.on_message(&event(
            "S",
            "Network.loadingFailed",
            json!({ "requestId": "2", "errorText": "Ada Lovelace" }),
        ));
        let files = recorded(&dir);
        let all: String = files.iter().map(Value::to_string).collect();
        for secret in SECRETS {
            assert!(!all.contains(secret), "{secret} reached a record: {all}");
        }
        assert_eq!(
            files[0]["request"],
            json!({ "form_keys": ["grant_type", "refresh_token", "client_id"] })
        );
        assert_eq!(
            files[0]["response"],
            json!({ "failed": "net::ERR_ABORTED" })
        );
        assert_eq!(files[1]["response"], json!({ "failed": "Aaa Aaaaaaaa" }));
    }

    #[test]
    fn a_redirect_ends_the_first_exchange_and_requests_still_open_at_the_end_are_dropped() {
        let dir = TestDir::new("webrec-redirect");
        let recorder = ShapeRecorder::new(&*dir).unwrap();
        let mut rec = Recording::new(&recorder);
        attach(&mut rec, "S", "T", "page", false);
        let sent = |location: &str, redirect: Option<Value>| {
            let mut p = json!({ "requestId": "1", "type": "Fetch",
                "request": { "url": location, "method": "GET", "headers": {} } });
            if let Some(r) = redirect {
                p["redirectResponse"] = r;
            }
            event("S", "Network.requestWillBeSent", p)
        };
        rec.on_message(&sent("https://teams.microsoft.com/a", None));
        rec.on_message(&sent(
            "https://teams.microsoft.com/b",
            Some(json!({ "status": 302, "headers": { "Location": "https://contoso.sharepoint.com/sites/Ada/x?sig=abc" } })),
        ));
        let files = recorded(&dir);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["status"], 302);
        assert_eq!(
            files[0]["response_headers"]["location"]["host"],
            "aaaaaaa.sharepoint.com"
        );
        assert_eq!(
            rec.finish(),
            WebRecording {
                recorded: 1,
                dropped: 1
            }
        );
    }

    #[test]
    fn a_bearer_token_shows_only_whom_it_is_for() {
        use base64::Engine;
        let token = |claims: Value| {
            let b64 =
                |v: &Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string());
            format!(
                "Bearer {}.{}.c2lnbmF0dXJl",
                b64(&json!({"alg": "RS256"})),
                b64(&claims)
            )
        };
        let headers = json!({
            "Authorization": token(json!({ "aud": "https://contoso-my.sharepoint.com", "scp": "AllSites.Write Files.ReadWrite",
                                          "name": "Ada Lovelace", "upn": "ada@contoso.com" })),
            "authorization-guid": token(json!({ "aud": "00000003-0000-0ff1-ce00-000000000000" })),
            "x-odd": "Bearer not-a-jwt",
        });
        let masked = mask_headers(&headers);
        assert!(
            masked["authorization"].as_str().unwrap().ends_with(
                " chars, aud https://aaaaaaa-aa.sharepoint.com, scp AllSites.Write Files.ReadWrite>"
            ),
            "{masked}"
        );
        assert!(
            masked["authorization-guid"]
                .as_str()
                .unwrap()
                .ends_with("aud 00000003-0000-0ff1-ce00-000000000000>")
        );
        let all = masked.to_string();
        for secret in ["Ada", "contoso", "c2lnbmF0dXJl", "not-a-jwt"] {
            assert!(!all.contains(secret), "{secret}: {all}");
        }
    }

    #[test]
    fn framing_values_are_kept_only_when_they_are_plainly_framing() {
        assert_eq!(plain_header("content-length", "1234"), "1234");
        assert_eq!(plain_header("x-ms-blob-type", "BlockBlob"), "BlockBlob");
        assert_eq!(
            plain_header("content-range", "bytes Ada\"Lovelace"),
            "aaaaa Aaa\"Aaaaaaaa"
        );
        assert_eq!(
            plain_header("accept", "application/json, text/plain; q=0.9"),
            "application/json, text/plain; q=…"
        );
        assert_eq!(media_type("Ada Lovelace"), "Aaa Aaaaaaaa");
        assert!(
            is_net_error("net::ERR_CONNECTION_RESET")
                && !is_net_error("net::ERR_")
                && !is_net_error("Ada")
        );
        assert_eq!(mask_method("PATCH"), "PATCH");
        assert_eq!(mask_method("ada"), "aaa");
    }
}
