//! Which assistant sessions a run had, so the next run can load them again.
//!
//! The agent keeps the conversation itself and replays it when asked to load a session by its id. This stores the
//! profile and working directory, each session's id and binding, turn times, and per-chat assistant settings (including
//! the person's instructions). It holds no chat message text, prompt or title. One file holds a set for each agent
//! profile and working directory, because an agent only knows the sessions of its own: switching to another agent
//! leaves the first one's set as it was, for when it is chosen again.
//!
//! What the file says is checked as untrusted when it is read: a file that does not parse, or a set whose ids are not
//! plain, is dropped and that agent starts fresh.

use crate::agent::SessionKind;
use crate::agent::briefing::plain_id;
use crate::chat_settings::ChatSettings;
use crate::vault::{EncryptedStore, KeyProvider};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use teams_client::{CredentialStore, FileStore};

/// The format written; a file of any other version is ignored.
const VERSION: u32 = 2;
const SEALED_FILE: &str = "assistant-sessions.enc";
const PLAIN_FILE: &str = "assistant-sessions.json";
/// More sessions than the app ever keeps (one for each chat that has an assistant, and the main one), so a larger set is
/// not ours.
const MAX_SAVED: usize = 256;
/// The most agent setups kept; the one saved longest ago is dropped for a new one.
const MAX_SETS: usize = 8;
/// The most turn times kept for one session.
const MAX_TURNS: usize = 10_000;
/// Maximum bytes read from the plaintext assistant-session file before parsing.
const MAX_SAVED_FILE_BYTES: usize = 8 * 1024 * 1024;
/// The longest agent session id taken.
const MAX_REMOTE_ID: usize = 256;

/// Store assistant state sealed whenever a key provider is available; without one, use plaintext only if sealed state
/// is confirmed absent.
///
/// `credentials = file` still selects plaintext sign-in storage. It does not disable a usable OS key provider for
/// assistant state; a keyless installation uses plaintext only while no sealed state exists.
#[cfg(test)]
pub fn saved_session_store(
    cache_dir: &Path,
    keys: Option<Arc<dyn KeyProvider>>,
) -> Arc<dyn CredentialStore> {
    saved_session_store_with_status(cache_dir, keys, None).store
}

/// The assistant-state store and a startup notice when existing state cannot be safely used.
pub struct SavedSessionStore {
    /// Store to install in the app.
    pub store: Arc<dyn CredentialStore>,
    /// Persistent warning for the app footer, if saving is disabled to protect existing state.
    pub notice: Option<String>,
}

impl std::fmt::Debug for SavedSessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedSessionStore")
            .field("notice", &self.notice)
            .finish_non_exhaustive()
    }
}

/// Select storage without falling back to plaintext when sealed state may already exist.
///
/// `key_error` is the reason opening the OS key provider failed, when `credentials = file` allowed startup to continue.
pub fn saved_session_store_with_status(
    cache_dir: &Path,
    keys: Option<Arc<dyn KeyProvider>>,
    key_error: Option<&str>,
) -> SavedSessionStore {
    saved_session_store_with_presence(cache_dir, keys, key_error, sealed_presence)
}

fn saved_session_store_with_presence(
    cache_dir: &Path,
    keys: Option<Arc<dyn KeyProvider>>,
    key_error: Option<&str>,
    presence: impl FnOnce(&Path) -> SealedPresence,
) -> SavedSessionStore {
    let plain = cache_dir.join(PLAIN_FILE);
    let sealed_path = cache_dir.join(SEALED_FILE);
    let sealed_presence = presence(&sealed_path);
    match keys {
        Some(keys) => {
            let key_check = if matches!(&sealed_presence, SealedPresence::Absent) {
                keys.get().map(|_| ())
            } else {
                Ok(())
            };
            let sealed =
                SafeEncryptedStore(EncryptedStore::new(sealed_path.clone(), keys, "assistant"));
            match sealed_presence {
                SealedPresence::Unknown(error) => blocked_store(
                    sealed_path,
                    format!(
                        "could not safely determine whether sealed assistant state exists ({error})"
                    ),
                ),
                SealedPresence::Present => match sealed.load_bounded(MAX_SAVED_FILE_BYTES) {
                    Ok(Some(_)) => match inspect_plaintext_with_sealed(&FileStore::new(plain)) {
                        Ok(()) => SavedSessionStore {
                            store: Arc::new(sealed),
                            notice: None,
                        },
                        Err(error) => blocked_store(
                            sealed_path,
                            format!(
                                "plaintext assistant state could not be safely inspected ({error})"
                            ),
                        ),
                    },
                    Ok(None) => blocked_store(
                        sealed_path,
                        "sealed assistant state was present but could not be loaded; migration was refused"
                            .into(),
                    ),
                    Err(error) => blocked_store(
                        sealed_path,
                        format!("sealed assistant state could not be opened ({error})"),
                    ),
                },
                SealedPresence::Absent => match key_check {
                    Ok(_) => {
                        migrate_and_select(&FileStore::new(plain), sealed, SealedPresence::Absent)
                    }
                    Err(error) => blocked_store(
                        sealed_path,
                        format!("the OS key provider could not be read ({error})"),
                    ),
                },
            }
        }
        None => match sealed_presence {
            SealedPresence::Absent => SavedSessionStore {
                store: Arc::new(SafePlaintextStore {
                    plain: FileStore::new(plain),
                    sealed_path: sealed_path.clone(),
                }),
                notice: None,
            },
            SealedPresence::Present => blocked_store(
                sealed_path,
                format!(
                    "sealed assistant state exists but the OS key provider is unavailable{}",
                    key_error.map_or_else(String::new, |error| format!(": {error}"))
                ),
            ),
            SealedPresence::Unknown(error) => blocked_store(
                sealed_path,
                format!(
                    "sealed assistant state may exist, but its presence could not be safely determined ({error}){}",
                    key_error.map_or_else(String::new, |why| {
                        format!("; the OS key provider is unavailable: {why}")
                    })
                ),
            ),
        },
    }
}

#[derive(Debug)]
enum SealedPresence {
    Present,
    Absent,
    Unknown(std::io::Error),
}

fn sealed_presence(path: &Path) -> SealedPresence {
    match std::fs::symlink_metadata(path) {
        Ok(_) => SealedPresence::Present,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => SealedPresence::Absent,
        Err(error) => SealedPresence::Unknown(error),
    }
}

/// Prevent new state from obscuring legacy or unreadable sealed state.
struct StorageBlocked {
    path: PathBuf,
    reason: String,
}

impl StorageBlocked {
    fn error(&self) -> teams_client::StoreError {
        teams_client::StoreError::Io {
            action: "access",
            path: self.path.clone(),
            source: std::io::Error::other(self.reason.clone()),
        }
    }
}

impl CredentialStore for StorageBlocked {
    fn load(&self) -> Result<Option<Vec<u8>>, teams_client::StoreError> {
        Err(self.error())
    }

    fn load_bounded(&self, _: usize) -> Result<Option<Vec<u8>>, teams_client::StoreError> {
        Err(self.error())
    }

    fn save(&self, _: &[u8]) -> Result<(), teams_client::StoreError> {
        Err(self.error())
    }

    fn clear(&self) -> Result<bool, teams_client::StoreError> {
        Err(self.error())
    }
}

/// Keep a keyless installation from continuing to write plaintext if sealed state appears after selection.
struct SafePlaintextStore {
    plain: FileStore,
    sealed_path: PathBuf,
}

impl SafePlaintextStore {
    fn ensure_no_sealed_state(&self) -> Result<(), teams_client::StoreError> {
        let error = match sealed_presence(&self.sealed_path) {
            SealedPresence::Absent => return Ok(()),
            SealedPresence::Present => std::io::Error::other(
                "sealed assistant state appeared after plaintext storage was selected",
            ),
            SealedPresence::Unknown(error) => error,
        };
        Err(teams_client::StoreError::Io {
            action: "access",
            path: self.sealed_path.clone(),
            source: error,
        })
    }
}

impl CredentialStore for SafePlaintextStore {
    fn load(&self) -> Result<Option<Vec<u8>>, teams_client::StoreError> {
        self.ensure_no_sealed_state()?;
        self.plain.load()
    }

    fn load_bounded(&self, max_bytes: usize) -> Result<Option<Vec<u8>>, teams_client::StoreError> {
        self.ensure_no_sealed_state()?;
        self.plain.load_bounded(max_bytes)
    }

    fn save(&self, bytes: &[u8]) -> Result<(), teams_client::StoreError> {
        self.ensure_no_sealed_state()?;
        self.plain.save(bytes)
    }

    fn clear(&self) -> Result<bool, teams_client::StoreError> {
        self.ensure_no_sealed_state()?;
        self.plain.clear()
    }
}

/// Avoid replacing or clearing sealed state when a later key-provider operation cannot read it.
struct SafeEncryptedStore(EncryptedStore);

impl SafeEncryptedStore {
    fn presence_before_load(&self) -> Result<SealedPresence, teams_client::StoreError> {
        match sealed_presence(self.0.path()) {
            SealedPresence::Unknown(error) => Err(teams_client::StoreError::Io {
                action: "access",
                path: self.0.path().to_path_buf(),
                source: error,
            }),
            presence => Ok(presence),
        }
    }

    fn confirm_loaded<T>(
        &self,
        before: SealedPresence,
        loaded: Result<Option<T>, teams_client::StoreError>,
    ) -> Result<Option<T>, teams_client::StoreError> {
        let after = match sealed_presence(self.0.path()) {
            SealedPresence::Unknown(error) => {
                return Err(teams_client::StoreError::Io {
                    action: "access",
                    path: self.0.path().to_path_buf(),
                    source: error,
                });
            }
            presence => presence,
        };
        let loaded = loaded?;
        if loaded.is_none()
            && (matches!(before, SealedPresence::Present)
                || matches!(after, SealedPresence::Present))
        {
            return Err(teams_client::StoreError::Io {
                action: "access",
                path: self.0.path().to_path_buf(),
                source: std::io::Error::other(
                    "sealed assistant state was present but could not be loaded",
                ),
            });
        }
        Ok(loaded)
    }
}

impl CredentialStore for SafeEncryptedStore {
    fn load(&self) -> Result<Option<Vec<u8>>, teams_client::StoreError> {
        let before = self.presence_before_load()?;
        self.confirm_loaded(before, self.0.load())
    }

    fn load_bounded(&self, max_bytes: usize) -> Result<Option<Vec<u8>>, teams_client::StoreError> {
        let before = self.presence_before_load()?;
        self.confirm_loaded(before, self.0.load_bounded(max_bytes))
    }

    fn save(&self, bytes: &[u8]) -> Result<(), teams_client::StoreError> {
        let _ = self.load_bounded(MAX_SAVED_FILE_BYTES)?;
        self.0.save(bytes)
    }

    fn clear(&self) -> Result<bool, teams_client::StoreError> {
        let _ = self.load_bounded(MAX_SAVED_FILE_BYTES)?;
        self.0.clear()
    }
}

fn blocked_store(path: PathBuf, reason: String) -> SavedSessionStore {
    let notice = format!(
        "assistant session state is NOT being saved: {reason}; existing files were preserved, with no plaintext fallback. Restore storage access and restart to recover."
    );
    log::warn!("assistant: {notice}");
    SavedSessionStore {
        store: Arc::new(StorageBlocked { path, reason }),
        notice: Some(notice),
    }
}

fn migrate_and_select(
    plain: &FileStore,
    sealed: SafeEncryptedStore,
    presence: SealedPresence,
) -> SavedSessionStore {
    if !matches!(presence, SealedPresence::Absent) {
        return blocked_store(
            sealed.0.path().to_path_buf(),
            "sealed assistant state presence was not confirmed absent before migration".into(),
        );
    }
    if migrate_plaintext(plain, &sealed) {
        SavedSessionStore {
            store: Arc::new(sealed),
            notice: None,
        }
    } else {
        blocked_store(
            sealed.0.path().to_path_buf(),
            "plaintext assistant state could not be safely migrated".into(),
        )
    }
}

/// Copy legacy state only when there is no sealed file; never discard it on a failed migration.
fn migrate_plaintext(plain: &FileStore, sealed: &SafeEncryptedStore) -> bool {
    let bytes = match plain.load_bounded(MAX_SAVED_FILE_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return true,
        Err(error) => {
            log::warn!("assistant: plaintext session state was preserved: {error}");
            return false;
        }
    };
    match sealed.load_bounded(MAX_SAVED_FILE_BYTES) {
        Ok(None) => {}
        Ok(Some(_)) => {
            log::warn!(
                "assistant: both plaintext and sealed session state exist; plaintext was preserved"
            );
            return true;
        }
        Err(error) => {
            log::warn!("assistant: plaintext session state was preserved: {error}");
            return false;
        }
    }
    if let Err(error) = sealed.save(&bytes) {
        log::warn!("assistant: plaintext session state was preserved: {error}");
        return false;
    }
    if let Err(error) = plain.clear() {
        log::warn!("assistant: could not remove migrated plaintext session state: {error}");
    }
    true
}

/// Preserve the old sealed-plus-plaintext behavior, but refuse updates if the legacy file cannot be inspected safely.
fn inspect_plaintext_with_sealed(plain: &FileStore) -> Result<(), teams_client::StoreError> {
    if plain.load_bounded(MAX_SAVED_FILE_BYTES)?.is_some() {
        log::warn!(
            "assistant: both plaintext and sealed session state exist; plaintext was preserved"
        );
    }
    Ok(())
}

/// The file: a set of sessions for each agent profile and working directory.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    sets: Vec<Saved>,
}

/// One agent's sessions from a run, as written to disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Saved {
    profile: String,
    cwd: String,
    sessions: Vec<SavedSession>,
}

/// One session: the agent's id for it and what its tab is bound to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedSession {
    /// The agent's own id, which it can be asked to load. Empty for a tab that has never had a session of its own.
    pub remote_id: String,
    kind: String,
    #[serde(default)]
    conversation: Option<String>,
    /// Whether anything was ever said in the session. The agent keeps a session only once it has been used, so an unused
    /// one has nothing to load and its id is not asked for. A record without the field is from before it was kept, when
    /// every session was assumed used.
    #[serde(default = "assumed_used")]
    used: bool,
    /// When each turn began (milliseconds since the Unix epoch), from the first turn on, and none where it is not
    /// known. The agent replays what was said but not when, so this is what lets a later run put the turns among the
    /// chat's messages again. Times only: no text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    turns: Vec<Option<i64>>,
    /// What the person set for this chat's assistant (folders, instructions, model, effort, mode); empty for a session
    /// that has none. It is theirs, not the agent's, so it is kept here and not in the agent's own session.
    #[serde(default, skip_serializing_if = "ChatSettings::is_default")]
    settings: ChatSettings,
}

fn assumed_used() -> bool {
    true
}

impl SavedSession {
    /// A session of `kind` that the agent knows as `remote_id`, `used` if anything was said in it.
    pub fn new(remote_id: impl Into<String>, kind: &SessionKind, used: bool) -> Self {
        let (kind, conversation) = match kind {
            SessionKind::Main => ("main", None),
            SessionKind::Workspace => ("workspace", None),
            SessionKind::Chat(id) => ("chat", Some(id.clone())),
            SessionKind::Channel(id) => ("channel", Some(id.clone())),
        };
        Self {
            remote_id: remote_id.into(),
            kind: kind.to_owned(),
            conversation,
            used,
            turns: Vec::new(),
            settings: ChatSettings::default(),
        }
    }

    /// The same session with the settings of its chat.
    #[must_use]
    pub fn with_settings(mut self, settings: &ChatSettings) -> Self {
        self.settings = settings.clone();
        self
    }

    /// What was set for the chat.
    pub fn settings(&self) -> &ChatSettings {
        &self.settings
    }

    /// The same session with the times its turns began.
    #[must_use]
    pub fn with_turn_times(mut self, times: &[Option<DateTime<Utc>>]) -> Self {
        self.turns = times
            .iter()
            .take(MAX_TURNS)
            .map(|time| time.map(|time| time.timestamp_millis()))
            .collect();
        self
    }

    /// When each turn began, from the first on.
    pub fn turn_times(&self) -> Vec<Option<DateTime<Utc>>> {
        self.turns
            .iter()
            .map(|millis| millis.and_then(DateTime::from_timestamp_millis))
            .collect()
    }

    /// Whether anything was said in the session, so that the agent has something to load.
    pub fn used(&self) -> bool {
        self.used
    }

    /// What the tab is bound to.
    pub fn kind(&self) -> Option<SessionKind> {
        match (self.kind.as_str(), &self.conversation) {
            ("main", None) => Some(SessionKind::Main),
            ("workspace", None) => Some(SessionKind::Workspace),
            ("chat", Some(id)) => Some(SessionKind::Chat(id.clone())),
            ("channel", Some(id)) => Some(SessionKind::Channel(id.clone())),
            _ => None,
        }
    }

    fn is_valid(&self) -> bool {
        // A used session has its agent id; an unused tab may have none yet.
        (self.remote_id.is_empty() && !self.used || !self.remote_id.is_empty())
            && self.turns.len() <= MAX_TURNS
            && self.settings.is_valid()
            && self.remote_id.len() <= MAX_REMOTE_ID
            && !self.remote_id.chars().any(char::is_control)
            && match self.kind() {
                Some(SessionKind::Chat(id) | SessionKind::Channel(id)) => plain_id(&id),
                Some(SessionKind::Main | SessionKind::Workspace) => true,
                None => false,
            }
    }
}

impl Saved {
    /// The sessions of this run, main first and the others in tab order.
    pub fn new(profile: &str, cwd: &str, sessions: Vec<SavedSession>) -> Self {
        Self {
            profile: profile.to_owned(),
            cwd: cwd.to_owned(),
            sessions,
        }
    }

    /// The saved sessions, main first.
    pub fn sessions(&self) -> &[SavedSession] {
        &self.sessions
    }

    fn is_for(&self, profile: &str, cwd: &str) -> bool {
        self.profile == profile && self.cwd == cwd
    }

    /// Whether the set is the shape the app writes: one main session first, no more than the app opens, plain ids.
    fn is_valid(&self) -> bool {
        let mains = self
            .sessions
            .iter()
            .filter(|session| session.kind() == Some(SessionKind::Main))
            .count();
        (1..=MAX_SAVED).contains(&self.sessions.len())
            && mains == 1
            && self.sessions[0].kind() == Some(SessionKind::Main)
            && self.sessions.iter().all(SavedSession::is_valid)
    }

    /// Every set in the file that is usable, oldest first. An unreadable file returns `None` so saving cannot overwrite it.
    fn read_all(store: &dyn CredentialStore) -> Option<Vec<Self>> {
        let bytes = match store.load_bounded(MAX_SAVED_FILE_BYTES) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Some(Vec::new()),
            Err(error) => {
                log::warn!("assistant: saved sessions could not be read: {error}");
                return None;
            }
        };
        let file: File = match serde_json::from_slice(&bytes) {
            Ok(file) => file,
            Err(_) => {
                log::warn!("assistant: the saved sessions are not readable; starting fresh");
                return None;
            }
        };
        if file.version != VERSION || file.sets.len() > MAX_SETS {
            log::info!("assistant: saved sessions are of another version; starting fresh");
            return None;
        }
        Some(file.sets.into_iter().filter(Self::is_valid).collect())
    }

    fn write_all(store: &dyn CredentialStore, sets: Vec<Self>) {
        let written = if sets.is_empty() {
            store.clear().map(|_| ()).map_err(|error| error.to_string())
        } else {
            serde_json::to_vec(&File {
                version: VERSION,
                sets,
            })
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                if bytes.len() > MAX_SAVED_FILE_BYTES {
                    return Err(format!(
                        "saved sessions are larger than the {MAX_SAVED_FILE_BYTES}-byte limit"
                    ));
                }
                store.save(&bytes).map_err(|error| error.to_string())
            })
        };
        if let Err(error) = written {
            log::warn!("assistant: saved sessions could not be written: {error}");
        }
    }

    /// What an earlier run saved for this agent profile and working directory, if it is usable.
    pub fn load(store: &dyn CredentialStore, profile: &str, cwd: &str) -> Option<Self> {
        let found = Self::read_all(store)?
            .into_iter()
            .find(|set| set.is_for(profile, cwd));
        if found.is_none() {
            log::info!("assistant: nothing usable was saved for this agent; starting fresh");
        }
        found
    }

    /// Write these sessions, replacing this agent's earlier set and leaving every other agent's as it was.
    pub fn save(&self, store: &dyn CredentialStore) {
        let Some(mut sets) = Self::read_all(store) else {
            return;
        };
        sets.retain(|set| !set.is_for(&self.profile, &self.cwd));
        sets.push(self.clone());
        while sets.len() > MAX_SETS {
            sets.remove(0);
        }
        Self::write_all(store, sets);
    }

    /// Forget what was saved for this agent profile and working directory; other agents keep theirs.
    pub fn forget(store: &dyn CredentialStore, profile: &str, cwd: &str) {
        let Some(mut sets) = Self::read_all(store) else {
            return;
        };
        sets.retain(|set| !set.is_for(profile, cwd));
        Self::write_all(store, sets);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use teams_client::{FileStore, MemoryStore};

    fn sample() -> Saved {
        Saved::new(
            "claude",
            "/work/assistant",
            vec![
                SavedSession::new("main-remote", &SessionKind::Main, true),
                SavedSession::new(
                    "chat-remote",
                    &SessionKind::Chat("19:abc@thread.v2".into()),
                    true,
                ),
                SavedSession::new(
                    "chan-remote",
                    &SessionKind::Channel("19:xyz@thread.tacv2".into()),
                    true,
                ),
                SavedSession::new("ws-remote", &SessionKind::Workspace, true),
            ],
        )
    }

    #[test]
    fn legacy_plaintext_state_is_migrated_only_after_a_successful_sealed_write() {
        use crate::vault::{KeyError, MemoryKeys};
        let dir = crate::testdir::TestDir::new("assistant-state-migration");
        let plain = FileStore::new(dir.join(PLAIN_FILE));
        sample().save(&plain);
        let original = plain.load().unwrap().unwrap();
        let broken = MemoryKeys::broken(KeyError::Unavailable("test failure".into()));
        let store = saved_session_store(&dir, Some(broken));
        assert_eq!(plain.load().unwrap().as_deref(), Some(original.as_slice()));
        assert!(store.load().is_err());
        sample().save(store.as_ref());
        assert!(!dir.join(SEALED_FILE).exists());

        let store = saved_session_store(&dir, Some(MemoryKeys::new()));
        assert_eq!(store.load().unwrap().as_deref(), Some(original.as_slice()));
        assert_eq!(
            Saved::load(store.as_ref(), "claude", "/work/assistant"),
            Some(sample())
        );
        assert!(!plain.path().exists());
    }

    #[test]
    fn sealed_assistant_state_is_preserved_until_the_key_provider_recovers() {
        use crate::settings::CredentialsMode;
        use crate::vault::{KeyError, MemoryKeys};
        let dir = crate::testdir::TestDir::new("assistant-state-key-recovery");
        let keys = MemoryKeys::new();
        let first = saved_session_store(&dir, Some(keys.clone()));
        sample().save(first.as_ref());
        let sealed_path = dir.join(SEALED_FILE);
        let original_sealed = std::fs::read(&sealed_path).unwrap();
        let plain_path = dir.join(PLAIN_FILE);

        let vault = crate::config::open_vault_with(CredentialsMode::File, || {
            Err(KeyError::Unavailable(
                "test key provider open failure".into(),
            ))
        })
        .unwrap();
        let unavailable =
            saved_session_store_with_status(&dir, vault.keys, vault.key_error.as_deref());
        assert!(
            unavailable
                .notice
                .as_deref()
                .unwrap()
                .contains("NOT being saved")
        );
        assert!(unavailable.store.load().is_err());
        sample().save(unavailable.store.as_ref());
        assert_eq!(std::fs::read(&sealed_path).unwrap(), original_sealed);
        assert!(
            !plain_path.exists(),
            "unavailable keys never select plaintext"
        );

        let recovered = saved_session_store_with_status(&dir, Some(keys), None);
        assert!(recovered.notice.is_none());
        assert_eq!(
            Saved::load(recovered.store.as_ref(), "claude", "/work/assistant"),
            Some(sample())
        );
        sample().save(recovered.store.as_ref());
        assert!(!plain_path.exists());
    }

    #[test]
    fn key_operation_failure_does_not_overwrite_existing_sealed_state() {
        use crate::vault::{KeyError, MemoryKeys};
        let dir = crate::testdir::TestDir::new("assistant-state-key-operation-failure");
        let keys = MemoryKeys::new();
        let initial = saved_session_store(&dir, Some(keys.clone()));
        sample().save(initial.as_ref());
        let sealed_path = dir.join(SEALED_FILE);
        let original = std::fs::read(&sealed_path).unwrap();

        *keys.broken.lock().unwrap() = Some(KeyError::Failed("test operation failure".into()));
        assert!(initial.save(b"must not replace sealed state").is_err());
        sample().save(initial.as_ref());
        assert_eq!(
            std::fs::read(&sealed_path).unwrap(),
            original,
            "a later key failure must not replace an existing sealed file"
        );
        let unavailable = saved_session_store_with_status(&dir, Some(keys.clone()), None);
        assert!(
            unavailable
                .notice
                .as_deref()
                .unwrap()
                .contains("could not be opened")
        );
        sample().save(unavailable.store.as_ref());
        assert_eq!(std::fs::read(&sealed_path).unwrap(), original);
        assert!(!dir.join(PLAIN_FILE).exists());

        *keys.broken.lock().unwrap() = None;
        let recovered = saved_session_store_with_status(&dir, Some(keys), None);
        assert_eq!(
            Saved::load(recovered.store.as_ref(), "claude", "/work/assistant"),
            Some(sample())
        );
    }

    #[test]
    fn unknown_sealed_file_stat_blocks_plaintext_fallback() {
        let dir = crate::testdir::TestDir::new("assistant-state-unknown-sealed-stat");
        let plain_path = dir.join(PLAIN_FILE);
        std::fs::write(&plain_path, b"legacy state").unwrap();
        let setup = saved_session_store_with_presence(
            &dir,
            None,
            Some("test provider unavailable"),
            |_| {
                SealedPresence::Unknown(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "test stat failure",
                ))
            },
        );
        assert!(
            setup
                .notice
                .as_deref()
                .unwrap()
                .contains("could not be safely determined")
        );
        sample().save(setup.store.as_ref());
        assert_eq!(std::fs::read(&plain_path).unwrap(), b"legacy state");
        assert!(!dir.join(SEALED_FILE).exists());
    }

    #[test]
    fn confirmed_but_unreadable_sealed_presence_blocks_plaintext_migration() {
        use crate::vault::MemoryKeys;
        let dir = crate::testdir::TestDir::new("assistant-state-sealed-disappeared");
        let plain_path = dir.join(PLAIN_FILE);
        std::fs::write(&plain_path, b"legacy state").unwrap();
        let setup = saved_session_store_with_presence(&dir, Some(MemoryKeys::new()), None, |_| {
            SealedPresence::Present
        });
        assert!(setup.store.load().is_err());
        sample().save(setup.store.as_ref());
        assert_eq!(std::fs::read(&plain_path).unwrap(), b"legacy state");
        assert!(!dir.join(SEALED_FILE).exists());
    }

    #[test]
    fn migration_preserves_sealed_state_that_appears_after_selection() {
        use crate::vault::MemoryKeys;
        let keys = MemoryKeys::new();
        let source_dir = crate::testdir::TestDir::new("assistant-state-migration-source");
        let source_store = saved_session_store(&source_dir, Some(keys.clone()));
        sample().save(source_store.as_ref());
        let sealed_bytes = std::fs::read(source_dir.join(SEALED_FILE)).unwrap();

        let dir = crate::testdir::TestDir::new("assistant-state-migration-race");
        let plain = FileStore::new(dir.join(PLAIN_FILE));
        sample().save(&plain);
        let original_plain = plain.load().unwrap().unwrap();
        let setup = saved_session_store_with_presence(&dir, Some(keys), None, |sealed_path| {
            std::fs::write(sealed_path, &sealed_bytes).unwrap();
            SealedPresence::Absent
        });

        assert!(setup.notice.is_none());
        assert_eq!(
            std::fs::read(dir.join(SEALED_FILE)).unwrap(),
            sealed_bytes,
            "migration must preserve the sealed file found after initial selection"
        );
        assert_eq!(
            plain.load().unwrap().as_deref(),
            Some(original_plain.as_slice())
        );
        assert_eq!(
            Saved::load(setup.store.as_ref(), "claude", "/work/assistant"),
            Some(sample())
        );
    }

    #[cfg(unix)]
    #[test]
    fn encrypted_store_rejects_dangling_sealed_symlink_before_mutations() {
        use crate::vault::MemoryKeys;
        use std::os::unix::fs::symlink;
        let dir = crate::testdir::TestDir::new("assistant-state-dangling-sealed-symlink");
        let setup = saved_session_store_with_status(&dir, Some(MemoryKeys::new()), None);
        let sealed_path = dir.join(SEALED_FILE);
        symlink("missing-sealed-target", &sealed_path).unwrap();

        assert!(setup.store.load().is_err());
        assert!(setup.store.load_bounded(MAX_SAVED_FILE_BYTES).is_err());
        assert!(setup.store.save(b"replacement").is_err());
        assert!(setup.store.clear().is_err());
        assert!(
            std::fs::symlink_metadata(&sealed_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn no_key_and_no_sealed_state_keeps_genuine_plaintext_storage() {
        let dir = crate::testdir::TestDir::new("assistant-state-no-key-plaintext");
        let setup = saved_session_store_with_status(&dir, None, Some("no credential store"));
        assert!(setup.notice.is_none());
        sample().save(setup.store.as_ref());
        assert_eq!(
            Saved::load(setup.store.as_ref(), "claude", "/work/assistant"),
            Some(sample())
        );
        assert!(dir.join(PLAIN_FILE).exists());
        assert!(!dir.join(SEALED_FILE).exists());
    }

    #[test]
    fn existing_sealed_and_oversized_plaintext_session_files_are_preserved() {
        use crate::vault::MemoryKeys;
        let dir = crate::testdir::TestDir::new("assistant-state-migration-preserved");
        let keys = MemoryKeys::new();
        let store = saved_session_store(&dir, Some(keys.clone()));
        sample().save(store.as_ref());
        let sealed = std::fs::read(dir.join(SEALED_FILE)).unwrap();
        let plain = dir.join(PLAIN_FILE);
        std::fs::write(&plain, b"separate legacy state").unwrap();
        let _ = saved_session_store(&dir, Some(keys.clone()));
        assert_eq!(std::fs::read(&plain).unwrap(), b"separate legacy state");
        assert_eq!(std::fs::read(dir.join(SEALED_FILE)).unwrap(), sealed);

        let oversized_dir = crate::testdir::TestDir::new("assistant-state-migration-oversized");
        let oversized = vec![b'x'; MAX_SAVED_FILE_BYTES + 1];
        let plain = oversized_dir.join(PLAIN_FILE);
        std::fs::write(&plain, &oversized).unwrap();
        let store = saved_session_store(&oversized_dir, Some(keys.clone()));
        sample().save(store.as_ref());
        assert_eq!(std::fs::read(plain).unwrap(), oversized);
        assert!(!oversized_dir.join(SEALED_FILE).exists());

        let both_dir = crate::testdir::TestDir::new("assistant-state-sealed-oversized-plaintext");
        let sealed_store = saved_session_store(&both_dir, Some(keys.clone()));
        sample().save(sealed_store.as_ref());
        let sealed_path = both_dir.join(SEALED_FILE);
        let original_sealed = std::fs::read(&sealed_path).unwrap();
        let plain_path = both_dir.join(PLAIN_FILE);
        std::fs::write(&plain_path, &oversized).unwrap();
        let blocked = saved_session_store(&both_dir, Some(keys));
        assert!(blocked.load().is_err());
        sample().save(blocked.as_ref());
        assert_eq!(std::fs::read(&plain_path).unwrap(), oversized);
        assert_eq!(std::fs::read(&sealed_path).unwrap(), original_sealed);
    }

    #[test]
    fn keyless_plaintext_store_stops_when_sealed_state_appears() {
        let dir = crate::testdir::TestDir::new("assistant-state-plaintext-sealed-transition");
        let setup = saved_session_store_with_status(&dir, None, Some("no key provider"));
        let plain_path = dir.join(PLAIN_FILE);
        std::fs::write(&plain_path, b"existing plaintext").unwrap();
        let sealed_path = dir.join(SEALED_FILE);
        std::fs::write(&sealed_path, b"sealed state from another instance").unwrap();

        assert!(setup.store.load().is_err());
        assert!(setup.store.load_bounded(MAX_SAVED_FILE_BYTES).is_err());
        assert!(setup.store.save(b"replacement plaintext").is_err());
        assert!(setup.store.clear().is_err());
        assert_eq!(std::fs::read(&plain_path).unwrap(), b"existing plaintext");
        assert_eq!(
            std::fs::read(&sealed_path).unwrap(),
            b"sealed state from another instance"
        );
    }

    #[test]
    fn session_storage_uses_a_vault_key_when_available_and_plain_json_without_one() {
        use crate::settings::CredentialsMode;
        use crate::vault::{KeyError, MemoryKeys};

        let sealed_dir = crate::testdir::TestDir::new("assistant-state-sealed");
        let keys = MemoryKeys::new();
        let provider: Arc<dyn KeyProvider> = keys.clone();
        let vault = crate::config::open_vault_with(CredentialsMode::File, || Ok(provider)).unwrap();
        assert!(
            !vault.mode.encrypts(),
            "file mode still selects plain sign-in storage"
        );
        assert!(vault.keys.is_some());
        assert!(
            !keys.has_key(),
            "file mode does not create a sign-in key at startup"
        );
        let credentials =
            crate::config::open_credentials(&sealed_dir, crate::config::Service::Teams, &vault);
        assert!(!credentials.encrypted);
        assert_eq!(
            credentials.path,
            sealed_dir.join("teams-session.json"),
            "the selected sign-in policy stays plaintext"
        );

        let plain_path = sealed_dir.join(PLAIN_FILE);
        let store = saved_session_store(&sealed_dir, vault.keys.clone());
        assert!(!plain_path.exists());
        let mut saved = sample();
        let settings = ChatSettings {
            instructions: "private chat instruction".into(),
            ..ChatSettings::default()
        };
        saved.sessions[1] = saved.sessions[1].clone().with_settings(&settings);
        saved.save(store.as_ref());
        assert!(
            keys.has_key(),
            "saving assistant state creates the independent storage key"
        );
        let sealed = std::fs::read(sealed_dir.join(SEALED_FILE)).unwrap();
        assert!(sealed.starts_with(b"VTSE"), "state is sealed");
        assert!(
            !sealed
                .windows(b"private chat instruction".len())
                .any(|window| window == b"private chat instruction"),
            "instructions are not readable in the sealed state file"
        );
        assert_eq!(
            Saved::load(store.as_ref(), "claude", "/work/assistant"),
            Some(saved)
        );

        let plain_dir = crate::testdir::TestDir::new("assistant-state-plain");
        let vault = crate::config::open_vault_with(CredentialsMode::File, || {
            Err(KeyError::Unavailable("no credential store".into()))
        })
        .unwrap();
        assert!(!vault.mode.encrypts());
        assert!(vault.keys.is_none());
        let store = saved_session_store(&plain_dir, vault.keys);
        let mut saved = sample();
        let settings = ChatSettings {
            instructions: "plaintext by explicit file policy without a key".into(),
            ..ChatSettings::default()
        };
        saved.sessions[1] = saved.sessions[1].clone().with_settings(&settings);
        saved.save(store.as_ref());
        let plaintext = std::fs::read(plain_dir.join(PLAIN_FILE)).unwrap();
        assert!(
            plaintext
                .windows(settings.instructions.len())
                .any(|window| window == settings.instructions.as_bytes()),
            "no-key file mode stores the instructions as readable JSON"
        );
        assert_eq!(
            Saved::load(store.as_ref(), "claude", "/work/assistant"),
            Some(saved)
        );
        assert!(!plain_dir.join(SEALED_FILE).exists());
    }

    #[test]
    fn a_session_nobody_used_is_kept_as_a_tab_without_asking_the_agent_for_it() {
        let store = MemoryStore::new();
        let saved = Saved::new(
            "claude",
            "/work/assistant",
            vec![
                SavedSession::new("main-remote", &SessionKind::Main, false),
                // A bound tab that has never had a session of its own: no id at all.
                SavedSession::new("", &SessionKind::Chat("19:abc@thread.v2".into()), false),
                SavedSession::new("ws-remote", &SessionKind::Workspace, true),
            ],
        );
        saved.save(&store);
        let loaded = Saved::load(&store, "claude", "/work/assistant").unwrap();
        let used = loaded
            .sessions()
            .iter()
            .map(SavedSession::used)
            .collect::<Vec<_>>();
        assert_eq!(used, [false, false, true]);
        assert_eq!(loaded, saved);
        // A used session cannot be without its agent id: there would be nothing to load it by.
        let mut bad = sample();
        bad.sessions[1].remote_id = String::new();
        let store = MemoryStore::new();
        bad.save(&store);
        assert!(Saved::load(&store, "claude", "/work/assistant").is_none());
    }

    #[test]
    fn the_times_turns_began_are_kept_with_the_session_and_nothing_else() {
        let store = MemoryStore::new();
        let at = DateTime::from_timestamp_millis(1_700_000_123_456).unwrap();
        let session = SavedSession::new("main-remote", &SessionKind::Main, true)
            .with_turn_times(&[Some(at), None]);
        Saved::new("claude", "/work/assistant", vec![session.clone()]).save(&store);
        let loaded = Saved::load(&store, "claude", "/work/assistant").unwrap();
        assert_eq!(loaded.sessions()[0].turn_times(), vec![Some(at), None]);
        assert_eq!(loaded.sessions()[0], session);
        // A record from before the times were kept has none, and a sessions with no turns writes no field.
        assert!(
            SavedSession::new("x", &SessionKind::Main, true)
                .turn_times()
                .is_empty()
        );
        let text = String::from_utf8(store.load().unwrap().unwrap()).unwrap();
        assert!(text.contains("turns") && !text.contains("title"), "{text}");
        let no_turns = MemoryStore::new();
        sample().save(&no_turns);
        let text = String::from_utf8(no_turns.load().unwrap().unwrap()).unwrap();
        assert!(!text.contains("turns"), "{text}");
        // More times than turns could ever have been is not ours.
        let mut bad = sample();
        bad.sessions[0].turns = vec![None; MAX_TURNS + 1];
        let flood = MemoryStore::new();
        bad.save(&flood);
        assert!(Saved::load(&flood, "claude", "/work/assistant").is_none());
    }

    #[test]
    fn saved_turn_time_builder_caps_the_vector() {
        let at = Utc::now();
        let times = vec![Some(at); MAX_TURNS + 1];
        let session =
            SavedSession::new("main-remote", &SessionKind::Main, true).with_turn_times(&times);
        assert_eq!(session.turns.len(), MAX_TURNS);
        assert_eq!(session.turn_times().len(), MAX_TURNS);
    }

    #[test]
    fn what_was_set_for_a_chat_is_kept_with_its_session_and_a_bad_record_is_dropped() {
        let store = MemoryStore::new();
        let settings = ChatSettings {
            instructions: "Be brief.".into(),
            model: Some("opus".into()),
            ..ChatSettings::default()
        };
        let chat = SavedSession::new("c", &SessionKind::Chat("19:abc@thread.v2".into()), true)
            .with_settings(&settings);
        Saved::new(
            "claude",
            "/work/assistant",
            vec![SavedSession::new("m", &SessionKind::Main, true), chat],
        )
        .save(&store);
        let loaded = Saved::load(&store, "claude", "/work/assistant").unwrap();
        assert_eq!(loaded.sessions()[1].settings(), &settings);
        assert!(loaded.sessions()[0].settings().is_default());
        let text = String::from_utf8(store.load().unwrap().unwrap()).unwrap();
        assert!(text.contains("Be brief."), "{text}");
        // Settings out of bounds make the whole set unusable, like any other bad field.
        let bad = ChatSettings {
            directories: vec!["relative".into()],
            ..ChatSettings::default()
        };
        let mut set = sample();
        set.sessions[1] = set.sessions[1].clone().with_settings(&bad);
        let flood = MemoryStore::new();
        set.save(&flood);
        assert!(Saved::load(&flood, "claude", "/work/assistant").is_none());
    }

    #[test]
    fn saved_instructions_with_a_bidi_override_are_rejected_on_restore() {
        let store = MemoryStore::new();
        let settings = ChatSettings {
            instructions: "visible \u{202e} hidden".into(),
            ..ChatSettings::default()
        };
        let mut saved = sample();
        saved.sessions[1] = saved.sessions[1].clone().with_settings(&settings);
        let file = File {
            version: VERSION,
            sets: vec![saved],
        };
        store.save(&serde_json::to_vec(&file).unwrap()).unwrap();
        assert!(Saved::load(&store, "claude", "/work/assistant").is_none());
    }

    #[test]
    fn a_record_from_before_use_was_kept_counts_every_session_as_used() {
        let store = MemoryStore::new();
        store
            .save(
                br#"{"version":2,"sets":[{"profile":"claude","cwd":"/work/assistant","sessions":[
                    {"remote_id":"a","kind":"main","conversation":null},
                    {"remote_id":"b","kind":"workspace","conversation":null}]}]}"#,
            )
            .unwrap();
        let loaded = Saved::load(&store, "claude", "/work/assistant").unwrap();
        assert!(loaded.sessions().iter().all(SavedSession::used));
    }

    #[test]
    fn an_oversized_plaintext_session_file_is_rejected_by_the_bounded_store_read() {
        let dir = crate::testdir::TestDir::new("assistant-state-oversized");
        let store = FileStore::new(dir.join("assistant-sessions.json"));
        std::fs::write(store.path(), vec![b'x'; MAX_SAVED_FILE_BYTES + 1]).unwrap();
        assert!(Saved::load(&store, "claude", "/work/assistant").is_none());
    }

    #[test]
    fn oversized_existing_session_files_are_preserved_by_save_and_forget() {
        let dir = crate::testdir::TestDir::new("assistant-state-preserved");
        let store = FileStore::new(dir.join("assistant-sessions.json"));
        let original = vec![b'x'; MAX_SAVED_FILE_BYTES + 1];
        std::fs::write(store.path(), &original).unwrap();

        sample().save(&store);
        assert_eq!(std::fs::read(store.path()).unwrap(), original);
        Saved::forget(&store, "claude", "/work/assistant");
        assert_eq!(std::fs::read(store.path()).unwrap(), original);
    }

    #[test]
    fn oversized_serialized_session_state_is_not_saved_over_existing_data() {
        let store = MemoryStore::new();
        sample().save(&store);
        let original = store.load().unwrap();
        let oversized_profile = "p".repeat(MAX_SAVED_FILE_BYTES + 1);
        let oversized = Saved::new(
            &oversized_profile,
            "/work/assistant",
            vec![SavedSession::new("large", &SessionKind::Main, true)],
        );

        oversized.save(&store);
        assert_eq!(store.load().unwrap(), original);
    }

    #[test]
    fn saved_sessions_use_bounded_load_without_calling_unbounded_load_or_parsing() {
        struct BoundedOnlyStore;

        impl teams_client::CredentialStore for BoundedOnlyStore {
            fn load(&self) -> std::result::Result<Option<Vec<u8>>, teams_client::StoreError> {
                panic!("assistant sessions must not use unbounded load");
            }

            fn load_bounded(
                &self,
                max_bytes: usize,
            ) -> std::result::Result<Option<Vec<u8>>, teams_client::StoreError> {
                assert_eq!(max_bytes, MAX_SAVED_FILE_BYTES);
                Err(teams_client::StoreError::TooLarge {
                    limit_bytes: max_bytes,
                })
            }

            fn save(&self, _: &[u8]) -> std::result::Result<(), teams_client::StoreError> {
                Ok(())
            }

            fn clear(&self) -> std::result::Result<bool, teams_client::StoreError> {
                Ok(false)
            }
        }

        assert!(Saved::load(&BoundedOnlyStore, "claude", "/work/assistant").is_none());
    }

    #[test]
    fn what_was_saved_comes_back_in_order_with_its_bindings() {
        let store = MemoryStore::new();
        sample().save(&store);
        let loaded = Saved::load(&store, "claude", "/work/assistant").unwrap();
        assert_eq!(loaded, sample());
        let kinds = loaded
            .sessions()
            .iter()
            .map(|session| session.kind().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                SessionKind::Main,
                SessionKind::Chat("19:abc@thread.v2".into()),
                SessionKind::Channel("19:xyz@thread.tacv2".into()),
                SessionKind::Workspace,
            ]
        );
    }

    #[test]
    fn the_file_holds_ids_and_no_text() {
        let store = MemoryStore::new();
        sample().save(&store);
        let text = String::from_utf8(store.load().unwrap().unwrap()).unwrap();
        for key in [
            "remote_id",
            "kind",
            "conversation",
            "profile",
            "cwd",
            "version",
        ] {
            assert!(text.contains(key), "{key}: {text}");
        }
        assert!(
            !text.contains("title") && !text.contains("prompt") && !text.contains("body"),
            "{text}"
        );
    }

    #[test]
    fn another_profile_or_directory_or_version_starts_fresh() {
        let store = MemoryStore::new();
        sample().save(&store);
        assert!(Saved::load(&store, "codex", "/work/assistant").is_none());
        assert!(Saved::load(&store, "claude", "/elsewhere").is_none());
        store
            .save(br#"{"version":1,"profile":"claude","cwd":"/work/assistant","sessions":[]}"#)
            .unwrap();
        assert!(Saved::load(&store, "claude", "/work/assistant").is_none());
        store.save(br#"{"version":3,"sets":[]}"#).unwrap();
        assert!(Saved::load(&store, "claude", "/work/assistant").is_none());
    }

    fn another_agent() -> Saved {
        Saved::new(
            "codex",
            "/work/assistant",
            vec![
                SavedSession::new("codex-main", &SessionKind::Main, true),
                SavedSession::new("codex-ws", &SessionKind::Workspace, true),
            ],
        )
    }

    #[test]
    fn each_agent_keeps_its_own_sessions_when_another_is_used() {
        let store = MemoryStore::new();
        sample().save(&store);
        another_agent().save(&store);
        // Going back to the first agent finds what it left.
        assert_eq!(
            Saved::load(&store, "claude", "/work/assistant"),
            Some(sample())
        );
        assert_eq!(
            Saved::load(&store, "codex", "/work/assistant"),
            Some(another_agent())
        );
        // Saving one again replaces only its own set.
        let mut changed = sample();
        changed.sessions.pop();
        changed.save(&store);
        assert_eq!(
            Saved::load(&store, "claude", "/work/assistant"),
            Some(changed)
        );
        assert_eq!(
            Saved::load(&store, "codex", "/work/assistant"),
            Some(another_agent())
        );
        // The same agent in another folder is another set.
        assert!(Saved::load(&store, "claude", "/elsewhere").is_none());
    }

    #[test]
    fn forgetting_one_agent_leaves_the_others_and_the_last_removes_the_file() {
        let store = MemoryStore::new();
        sample().save(&store);
        another_agent().save(&store);
        Saved::forget(&store, "claude", "/work/assistant");
        assert!(Saved::load(&store, "claude", "/work/assistant").is_none());
        assert_eq!(
            Saved::load(&store, "codex", "/work/assistant"),
            Some(another_agent())
        );
        Saved::forget(&store, "codex", "/work/assistant");
        assert!(store.load().unwrap().is_none(), "nothing left, no file");
    }

    #[test]
    fn a_set_that_is_not_plain_does_not_take_the_others_with_it() {
        let store = MemoryStore::new();
        let mut bad = another_agent();
        bad.sessions[1].remote_id = "id\u{1b}[31m".into();
        // Written straight, since `save` would not keep it.
        let file = File {
            version: VERSION,
            sets: vec![sample(), bad],
        };
        store.save(&serde_json::to_vec(&file).unwrap()).unwrap();
        assert_eq!(
            Saved::load(&store, "claude", "/work/assistant"),
            Some(sample())
        );
        assert!(Saved::load(&store, "codex", "/work/assistant").is_none());
    }

    #[test]
    fn only_so_many_agent_setups_are_kept_and_the_oldest_goes() {
        let store = MemoryStore::new();
        for number in 0..=MAX_SETS {
            Saved::new(
                &format!("agent{number}"),
                "/work",
                vec![SavedSession::new("m", &SessionKind::Main, true)],
            )
            .save(&store);
        }
        assert!(Saved::load(&store, "agent0", "/work").is_none());
        assert!(Saved::load(&store, "agent1", "/work").is_some());
        assert!(Saved::load(&store, &format!("agent{MAX_SETS}"), "/work").is_some());
    }
    #[test]
    fn a_file_that_is_not_ours_or_not_plain_is_dropped_whole() {
        let load = |saved: &Saved| {
            let store = MemoryStore::new();
            saved.save(&store);
            Saved::load(&store, "claude", "/work/assistant")
        };
        let mut bad = sample();
        bad.sessions[1] = SavedSession::new("x", &SessionKind::Chat("19:a\nb".into()), true);
        assert!(load(&bad).is_none(), "a conversation id with a newline");
        let mut bad = sample();
        bad.sessions[2].remote_id = "id\u{1b}[31m".into();
        assert!(load(&bad).is_none(), "a control character in an agent id");
        let mut bad = sample();
        bad.sessions[0].remote_id = "x".repeat(MAX_REMOTE_ID + 1);
        assert!(load(&bad).is_none(), "an over-long agent id");
        let mut bad = sample();
        bad.sessions.swap(0, 1);
        assert!(load(&bad).is_none(), "main must come first");
        let mut bad = sample();
        bad.sessions
            .push(SavedSession::new("again", &SessionKind::Main, true));
        assert!(load(&bad).is_none(), "one main only");
        let mut bad = sample();
        bad.sessions[1].kind = "banana".into();
        assert!(load(&bad).is_none(), "an unknown kind");
        assert!(load(&Saved::new("claude", "/work/assistant", Vec::new())).is_none());
        let store = MemoryStore::new();
        store.save(b"not json").unwrap();
        assert!(Saved::load(&store, "claude", "/work/assistant").is_none());
        store.save(br#"{"version":2,"sets":[{"profile":"claude","cwd":"/work/assistant","sessions":[],"extra":1}]}"#).unwrap();
        assert!(
            Saved::load(&store, "claude", "/work/assistant").is_none(),
            "unknown fields"
        );
    }
}
