//! Files and pictures attached to what is in the message box, shown as chips on its bottom border: a prompt to the open
//! chat's assistant, or a message to the chat.
//!
//! A prompt takes three ways in: a paste whose text is a list of existing files (`attach::paths_in_paste`: Explorer's
//! "Copy as path", files dragged onto the terminal), Ctrl-V with no text on the clipboard but files or a picture (a file
//! manager's copy, a screenshot), and Alt-V, which only ever attaches. The clipboard is the machine's own, so over SSH
//! only the first works, and only for files that machine has. A paste that names anything else is text.
//!
//! What goes to the agent: a picture as an image block when the agent takes them (the bytes are in the prompt, so
//! they reach its provider), anything else as a link to the file (`file://`), which the agent may open itself. A picture
//! with no file behind it cannot be a link, so an agent that takes no pictures cannot have it. Nothing is sent until the
//! prompt is.
//!
//! A message takes a picture from the clipboard (Ctrl-V with no text there, or Alt-V) when the service shows pictures in
//! a message (`UploadSupport::pictures`), as Teams does with a pasted picture, and files when it takes them
//! (`UploadSupport::files`): a paste of their paths, files copied in a file manager, or `:attach <path>` (a name relative
//! to the home folder; Tab completes it). A file is a file whatever it holds, a picture file included, as in Teams. Its
//! bytes are read only when the message is sent, on a worker; everything goes up to the service then, and comes back to
//! the box if the send is refused. A channel takes none.

use super::App;
use crate::agent::{PromptAttachment, SessionId};
use crate::attach::{self, ImageKind};
use crate::clipboard::Attachable;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The most attachments one prompt carries.
pub const MAX_ATTACHMENTS: usize = 8;
/// The largest picture sent in a prompt. Model APIs take about 5 MB of base64 per picture; this is that, decoded.
pub const MAX_PICTURE_BYTES: usize = 3_750_000;
/// All the pictures of one prompt together, which keeps the prompt's frame under what the link writes in one go.
pub const MAX_PICTURES_BYTES: usize = 7_000_000;

/// One attachment, as its chip shows it and as it is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attached {
    /// The file's name, or "pasted picture N".
    pub name: String,
    /// Its size in bytes, when known.
    pub size: Option<u64>,
    pub what: PromptAttachment,
    /// The file it is, for one attached by name; a message's is read from here when the message is sent.
    pub path: Option<PathBuf>,
}

impl Attached {
    /// The chip's words: the name and the size ("shot.png 76 KB").
    pub fn label(&self) -> String {
        match self.size {
            Some(bytes) => format!("{} {}", self.name, size_words(bytes)),
            None => self.name.clone(),
        }
    }

    fn picture_bytes(&self) -> usize {
        match &self.what {
            PromptAttachment::Image { data, .. } => data.len(),
            PromptAttachment::Link { .. } => 0,
        }
    }
}

/// `bytes` as a person reads it: `812 B`, `76 KB`, `3.4 MB`.
pub fn size_words(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{} KB", bytes.div_ceil(1_000)),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.0),
    }
}

/// A file name to show, without control characters, at most 60 characters.
fn shown_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let clean: String = teams_client::clean(&name).chars().take(60).collect();
    if clean.is_empty() {
        "file".to_owned()
    } else {
        clean
    }
}

impl App {
    /// The session the box is a prompt to, if it is one.
    fn prompt_session(&self) -> Option<SessionId> {
        self.assistant_tab_active()
            .then(|| self.active_agent_session())
            .flatten()
    }

    /// What is attached to the prompt in the box; nothing while the box is a message.
    pub fn prompt_attachments(&self) -> &[Attached] {
        let attached = self
            .prompt_session()
            .zip(self.agent.as_ref())
            .and_then(|(session, agent)| agent.attachments.get(&session));
        attached.map_or(&[], Vec::as_slice)
    }

    /// What is attached to the message in the box; nothing while it is a prompt.
    pub fn message_attachments(&self) -> &[Attached] {
        if self.prompt_session().is_some() {
            return &[];
        }
        self.current
            .as_ref()
            .and_then(|chat| self.message_attachments.get(chat))
            .map_or(&[], Vec::as_slice)
    }

    /// What is attached to whatever the box holds, for its chips.
    pub fn box_attachments(&self) -> &[Attached] {
        if self.prompt_session().is_some() {
            self.prompt_attachments()
        } else {
            self.message_attachments()
        }
    }

    /// Whether the box is a message that can take a picture now, for the key hints.
    pub fn message_can_take_pictures(&self) -> bool {
        self.prompt_session().is_none() && self.message_takes_pictures().is_ok()
    }

    /// Whether the box is a message that can take a file now, for the key hints.
    pub fn message_can_take_files(&self) -> bool {
        self.prompt_session().is_none() && self.message_takes_files().is_ok()
    }

    /// Whether the box is a message that can take a file now, or the reason it cannot.
    fn message_takes_files(&self) -> Result<String, &'static str> {
        let chat = self.current.clone().ok_or("open a chat first")?;
        if !self.backend.uploads().files {
            return Err("this service takes no files with a message");
        }
        if self.current_channel().is_some() {
            return Err("files go to chats; a channel post cannot have one yet");
        }
        if self.editing.is_some() {
            return Err("a file cannot be added to a message being edited");
        }
        Ok(chat)
    }

    /// Whether the box is a message that can take a picture now, or the reason it cannot.
    fn message_takes_pictures(&self) -> Result<String, &'static str> {
        let chat = self.current.clone().ok_or("open a chat first")?;
        if !self.backend.uploads().pictures {
            return Err("this service takes no pictures in a message");
        }
        if self.current_channel().is_some() {
            return Err("pictures go to chats; a channel post cannot have one yet");
        }
        if self.editing.is_some() {
            return Err("a picture cannot be added to a message being edited");
        }
        Ok(chat)
    }

    /// Whether the open chat's assistant takes pictures in a prompt.
    fn agent_takes_pictures(&self) -> bool {
        self.agent
            .as_ref()
            .is_some_and(|agent| agent.takes_pictures)
    }

    /// A paste that names existing files attaches them instead of typing their names, to a prompt or to a message that
    /// can take files. True if it did.
    pub(super) fn paste_paths(&mut self, text: &str) -> bool {
        let to_message = match self.prompt_session() {
            Some(_) => None,
            None => match self.message_takes_files() {
                Ok(chat) => Some(chat),
                Err(_) => return false,
            },
        };
        let home = self.home_dir.clone();
        let Some(paths) = attach::paths_in_paste(text, home.as_deref(), &|p| file_exists(p)) else {
            return false;
        };
        match to_message {
            Some(chat) => self.attach_message_files(chat, paths),
            None => self.attach_paths(paths),
        }
        true
    }

    /// `:attach <name>`: attach one file, named as [`attach::typed_path`] reads it, to the prompt or the message.
    pub(super) fn attach_command(&mut self, arg: &str) {
        if arg.trim().is_empty() {
            self.set_status(
                "say which file: :attach <path> (relative to your home folder; Tab completes it)",
                true,
            );
            return;
        }
        let home = self.home_dir.clone();
        let Some(path) = attach::typed_path(arg, home.as_deref()) else {
            self.set_status("that is not a file name", true);
            return;
        };
        if !file_exists(&path) {
            self.set_status(format!("{}: no such file", shown_name(&path)), true);
            return;
        }
        if self.prompt_session().is_some() {
            self.attach_paths(vec![path]);
            return;
        }
        match self.message_takes_files() {
            Ok(chat) => self.attach_message_files(chat, vec![path]),
            Err(why) => self.set_status(why, true),
        }
    }

    /// Tab on `:attach <name>`: complete the name. `line` is the whole command line; the completed one comes back,
    /// with the matches in the status line when there are several.
    pub(super) fn complete_command_line(&mut self, line: &str) -> Option<String> {
        let (lead, rest) = line.split_at(line.len() - line.trim_start().len());
        let rest = rest.strip_prefix(':').unwrap_or(rest);
        let (name, arg) = rest.split_once(' ')?;
        if name != "attach" {
            return None;
        }
        let arg = arg.trim_start();
        let home = self.home_dir.clone();
        let done = attach::complete_path(arg, home.as_deref(), &list_folder);
        if done.choices.is_empty() && done.text == arg {
            self.set_status("no file or folder of that name", true);
        } else if !done.choices.is_empty() {
            self.set_status(done.choices.join("   "), false);
        }
        let colon = if line.trim_start().starts_with(':') {
            ":"
        } else {
            ""
        };
        Some(format!("{lead}{colon}attach {}", done.text))
    }

    /// Attach what the clipboard holds besides text (files, a picture) to the prompt. `explicit` is Alt-V, which says
    /// so when there is nothing; Ctrl-V falls back to pasting text instead. True if something was attached.
    pub(super) fn attach_from_clipboard(&mut self, explicit: bool) -> bool {
        if self.prompt_session().is_none() {
            return self.attach_to_message(explicit);
        }
        match self.clipboard.attachable() {
            Some(Attachable::Files(paths)) => {
                self.attach_paths(paths);
                true
            }
            Some(Attachable::Png(png)) => {
                self.attach_picture(png);
                true
            }
            None => {
                if explicit {
                    self.set_status("the clipboard holds no files or picture to attach", true);
                }
                false
            }
        }
    }

    /// Attach the clipboard's picture or files to the message in the box. With Ctrl-V (`explicit` false) a refusal says
    /// nothing, so the paste falls back to text.
    fn attach_to_message(&mut self, explicit: bool) -> bool {
        if self.current.is_none() || !self.backend.uploads().any() {
            if explicit {
                self.set_status(
                    "this service takes no pictures or files with a message",
                    true,
                );
            }
            return false;
        }
        let (took, refused) = match self.clipboard.attachable() {
            Some(Attachable::Png(png)) => match self.message_takes_pictures() {
                Ok(chat) => {
                    self.attach_message_picture(chat, png);
                    (true, None)
                }
                Err(why) => (false, Some(why)),
            },
            Some(Attachable::Files(paths)) => match self.message_takes_files() {
                Ok(chat) => {
                    self.attach_message_files(chat, paths);
                    (true, None)
                }
                Err(why) => (false, Some(why)),
            },
            None => (
                false,
                Some("the clipboard holds no picture or files to attach"),
            ),
        };
        if let Some(why) = refused.filter(|_| explicit) {
            self.set_status(why, true);
        }
        took
    }

    /// Attach each of `paths` to the message for `chat` as a file, all or none, within the service's limit and
    /// [`MAX_ATTACHMENTS`]. Only the name and size are read now.
    fn attach_message_files(&mut self, chat: String, paths: Vec<PathBuf>) {
        let limit = self.backend.uploads().max_bytes;
        let mut added = Vec::new();
        for path in paths {
            let name = shown_name(&path);
            let size = match std::fs::metadata(&path) {
                Ok(meta) if meta.is_file() => meta.len(),
                Ok(_) => return self.set_status(format!("{name}: is not a file"), true),
                Err(_) => return self.set_status(format!("{name}: cannot be read"), true),
            };
            if size > limit {
                return self.set_status(
                    format!(
                        "{name} is {}, more than the {} this service takes",
                        size_words(size),
                        size_words(limit)
                    ),
                    true,
                );
            }
            let Some(uri) = path.to_str().and_then(attach::file_uri) else {
                return self
                    .set_status(format!("{name}: has a path that cannot be read here"), true);
            };
            added.push(Attached {
                name: name.clone(),
                size: Some(size),
                what: PromptAttachment::Link {
                    uri,
                    name,
                    size: Some(size),
                },
                path: Some(path),
            });
        }
        let attached = self.message_attachments.entry(chat).or_default();
        if attached.len() + added.len() > MAX_ATTACHMENTS {
            self.set_status(
                format!("a message takes at most {MAX_ATTACHMENTS} pictures and files"),
                true,
            );
            return;
        }
        let said = match added.as_slice() {
            [] => return,
            [one] => format!("attached {}", one.label()),
            many => format!("attached {} files", many.len()),
        };
        attached.extend(added);
        self.set_status(
            format!(
                "{said}; it goes with the next message, shared with the people in this chat (Backspace in an empty box takes it off)"
            ),
            false,
        );
    }

    /// Add a pasted picture to the message for `chat`, within the service's limit and [`MAX_ATTACHMENTS`].
    fn attach_message_picture(&mut self, chat: String, png: Vec<u8>) {
        let limit = self.backend.uploads().max_picture_bytes;
        if png.len() as u64 > limit {
            self.set_status(
                format!(
                    "the picture is {}, more than the {} this service takes",
                    size_words(png.len() as u64),
                    size_words(limit)
                ),
                true,
            );
            return;
        }
        let attached = self.message_attachments.entry(chat).or_default();
        if attached.len() >= MAX_ATTACHMENTS {
            self.set_status(
                format!("a message takes at most {MAX_ATTACHMENTS} pictures and files"),
                true,
            );
            return;
        }
        let number = attached
            .iter()
            .filter(|a| a.name.starts_with("pasted picture"))
            .count()
            + 1;
        let picture = Attached {
            name: format!("pasted picture {number}.png"),
            size: Some(png.len() as u64),
            what: PromptAttachment::Image {
                mime: ImageKind::Png.mime(),
                data: Arc::new(png),
            },
            path: None,
        };
        let label = picture.label();
        attached.push(picture);
        self.set_status(
            format!(
                "attached {label}; it goes with the next message (Backspace in an empty box takes it off)"
            ),
            false,
        );
    }

    /// The pictures that go with the message being sent to `chat`, taken off the box.
    pub(super) fn take_message_attachments(&mut self, chat: &str) -> Vec<Attached> {
        self.message_attachments.remove(chat).unwrap_or_default()
    }

    /// Put a refused message's pictures back on its box, unless others have been attached since.
    pub(super) fn restore_message_attachments(&mut self, chat: &str, attached: Vec<Attached>) {
        if attached.is_empty() {
            return;
        }
        let slot = self
            .message_attachments
            .entry(chat.to_string())
            .or_default();
        if slot.is_empty() {
            *slot = attached;
        }
    }

    /// Attach each of `paths`: a picture's bytes when the agent takes pictures and it is small enough, else a link.
    pub(super) fn attach_paths(&mut self, paths: Vec<PathBuf>) {
        let pictures = self.agent_takes_pictures();
        let mut added = Vec::new();
        for path in paths {
            match read_attachment(&path, pictures) {
                Ok(attached) => added.push(attached),
                Err(why) => {
                    self.set_status(format!("{}: {why}", shown_name(&path)), true);
                    return;
                }
            }
        }
        self.add_attachments(added);
    }

    /// Attach a picture that has no file (a screenshot): only an agent that takes pictures can have one.
    fn attach_picture(&mut self, png: Vec<u8>) {
        if !self.agent_takes_pictures() {
            self.set_status(
                "this assistant takes no pictures in a prompt; save the picture as a file and paste its path",
                true,
            );
            return;
        }
        if png.len() > MAX_PICTURE_BYTES {
            self.set_status(
                format!(
                    "the picture is {}, more than the {} a prompt takes",
                    size_words(png.len() as u64),
                    size_words(MAX_PICTURE_BYTES as u64)
                ),
                true,
            );
            return;
        }
        let number = self
            .prompt_attachments()
            .iter()
            .filter(|a| a.name.starts_with("pasted picture"))
            .count()
            + 1;
        self.add_attachments(vec![Attached {
            name: format!("pasted picture {number}.png"),
            size: Some(png.len() as u64),
            what: PromptAttachment::Image {
                mime: ImageKind::Png.mime(),
                data: Arc::new(png),
            },
            path: None,
        }]);
    }

    /// Add `added` to the prompt's attachments, all or none, within the limits.
    fn add_attachments(&mut self, added: Vec<Attached>) {
        let Some(session) = self.prompt_session() else {
            return;
        };
        if added.is_empty() {
            return;
        }
        let current = self.prompt_attachments();
        if current.len() + added.len() > MAX_ATTACHMENTS {
            self.set_status(
                format!("a prompt takes at most {MAX_ATTACHMENTS} attachments"),
                true,
            );
            return;
        }
        let pictures: usize = current
            .iter()
            .chain(&added)
            .map(Attached::picture_bytes)
            .sum();
        if pictures > MAX_PICTURES_BYTES {
            self.set_status(
                format!(
                    "the pictures come to {}, more than the {} one prompt takes",
                    size_words(pictures as u64),
                    size_words(MAX_PICTURES_BYTES as u64)
                ),
                true,
            );
            return;
        }
        let said = match added.as_slice() {
            [one] => format!("attached {}", one.label()),
            many => format!("attached {} files", many.len()),
        };
        if let Some(agent) = self.agent.as_mut() {
            agent.attachments.entry(session).or_default().extend(added);
        }
        self.set_status(
            format!(
                "{said}; it goes with the next prompt (Backspace in an empty box takes it off)"
            ),
            false,
        );
    }

    /// Backspace in an empty box takes the last attachment off. True if there was one.
    pub(super) fn detach_last(&mut self) -> bool {
        let removed = match self.prompt_session() {
            Some(session) => self
                .agent
                .as_mut()
                .and_then(|agent| agent.attachments.get_mut(&session))
                .and_then(Vec::pop),
            None => self
                .current
                .clone()
                .and_then(|chat| self.message_attachments.get_mut(&chat))
                .and_then(Vec::pop),
        };
        match removed {
            Some(gone) => {
                self.set_status(format!("took off {}", gone.name), false);
                true
            }
            None => false,
        }
    }

    /// `:detach`: take every attachment off the box.
    pub(super) fn detach_all(&mut self) {
        let removed = match self.prompt_session() {
            Some(session) => self
                .agent
                .as_mut()
                .and_then(|agent| agent.attachments.remove(&session)),
            None => self
                .current
                .clone()
                .and_then(|chat| self.message_attachments.remove(&chat)),
        };
        let count = removed.map_or(0, |gone| gone.len());
        self.set_status(
            match count {
                0 => "nothing is attached".to_owned(),
                1 => "took off the attachment".to_owned(),
                n => format!("took off {n} attachments"),
            },
            false,
        );
    }

    /// The attachments that go with the prompt being sent, taken off the box.
    pub(super) fn take_attachments(&mut self, session: SessionId) -> Vec<Attached> {
        self.agent
            .as_mut()
            .and_then(|agent| agent.attachments.remove(&session))
            .unwrap_or_default()
    }

    /// Put attachments back on the box after a prompt that was not accepted.
    pub(super) fn restore_attachments(&mut self, session: SessionId, attached: Vec<Attached>) {
        if attached.is_empty() {
            return;
        }
        if let Some(agent) = self.agent.as_mut() {
            agent.attachments.insert(session, attached);
        }
    }
}

/// What attaching `path` means: a picture (its bytes) when `pictures` and it is one within [`MAX_PICTURE_BYTES`],
/// else a link to the file. The file is opened only to look at its first bytes and, for a picture, read once.
fn read_attachment(path: &Path, pictures: bool) -> Result<Attached, String> {
    let meta = std::fs::metadata(path).map_err(|_| "cannot be read".to_owned())?;
    if !meta.is_file() {
        return Err("is not a file".to_owned());
    }
    let name = shown_name(path);
    let size = meta.len();
    if pictures && usize::try_from(size).is_ok_and(|s| s <= MAX_PICTURE_BYTES) {
        let mut file = std::fs::File::open(path).map_err(|_| "cannot be read".to_owned())?;
        let mut head = [0u8; 16];
        let read = file
            .read(&mut head)
            .map_err(|_| "cannot be read".to_owned())?;
        if let Some(kind) = attach::image_kind(&head[..read]) {
            let mut data = head[..read].to_vec();
            file.take(MAX_PICTURE_BYTES as u64)
                .read_to_end(&mut data)
                .map_err(|_| "cannot be read".to_owned())?;
            return Ok(Attached {
                name,
                size: Some(data.len() as u64),
                what: PromptAttachment::Image {
                    mime: kind.mime(),
                    data: Arc::new(data),
                },
                path: Some(path.to_path_buf()),
            });
        }
    }
    let uri = path
        .to_str()
        .and_then(attach::file_uri)
        .ok_or_else(|| "has a path that cannot be written as an address".to_owned())?;
    Ok(Attached {
        name: name.clone(),
        size: Some(size),
        what: PromptAttachment::Link {
            uri,
            name,
            size: Some(size),
        },
        path: Some(path.to_path_buf()),
    })
}

/// How long the screen waits to learn whether a file on another computer exists.
const NETWORK_WAIT: Duration = Duration::from_secs(2);

/// Whether `path` is an existing file. A path on another computer (`\\server\share\...`) can take a minute to be
/// answered when the computer is not there, and the key that asked would hold up every other key meanwhile, so it is
/// asked of a thread that is waited for only a moment: no answer by then is "no". The thread ends when the system gives
/// up.
fn file_exists(path: &Path) -> bool {
    let text = path.to_string_lossy();
    if !(text.starts_with(r"\\") || text.starts_with("//")) {
        return path.is_file();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let path = path.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("vtteams-network-path".into())
        .spawn(move || {
            let _ = tx.send(path.is_file());
        });
    spawned.is_ok() && rx.recv_timeout(NETWORK_WAIT).unwrap_or(false)
}

/// The entries of the folder `dir` for Tab, each with whether it is a folder; `None` if it cannot be listed. At most
/// a few thousand are looked at, so a huge folder cannot hold up a key press for long.
fn list_folder(dir: &Path) -> Option<Vec<(String, bool)>> {
    const MAX_ENTRIES: usize = 5000;
    let entries = std::fs::read_dir(dir).ok()?;
    Some(
        entries
            .take(MAX_ENTRIES)
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let is_dir = e.file_type().ok()?.is_dir() || e.path().is_dir();
                Some((name, is_dir))
            })
            .collect(),
    )
}

/// Read a message's file when the message is sent: at most `limit` bytes, and an error naming the file if it has gone,
/// cannot be read, or has grown past the limit since it was attached.
pub(super) fn read_message_file(
    path: &Path,
    name: &str,
    limit: u64,
) -> teams_client::Result<Vec<u8>> {
    let unreadable = |why: &str| teams_client::Error::InvalidInput {
        what: "attached file",
        value: format!("{name}: {why}"),
    };
    let file = std::fs::File::open(path).map_err(|_| unreadable("cannot be read any more"))?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable("cannot be read any more"))?;
    if bytes.len() as u64 > limit {
        return Err(unreadable("has grown past what the service takes"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_on_this_computer_is_found_where_it_is_and_nowhere_else() {
        let dir = crate::testdir::TestDir::new("exists");
        let here = dir.join("a.txt");
        std::fs::write(&here, b"x").unwrap();
        assert!(file_exists(&here));
        assert!(!file_exists(&dir.join("missing.txt")));
        assert!(!file_exists(&dir.join("")), "a folder is not a file");
    }

    #[test]
    fn sizes_read_as_a_person_reads_them() {
        assert_eq!(size_words(812), "812 B");
        assert_eq!(size_words(76_304), "77 KB");
        assert_eq!(size_words(3_400_000), "3.4 MB");
    }

    #[test]
    fn a_picture_file_is_sent_as_a_picture_only_when_the_agent_takes_them_and_anything_else_as_a_link()
     {
        let dir = crate::testdir::TestDir::new("attach");
        let png = dir.join("shot one.png");
        std::fs::write(
            &png,
            [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3],
        )
        .unwrap();
        let text = dir.join("notes.png");
        std::fs::write(&text, b"not a picture at all").unwrap();

        let picture = read_attachment(&png, true).unwrap();
        assert!(
            matches!(&picture.what, PromptAttachment::Image { mime: "image/png", data } if data.len() == 11)
        );
        assert_eq!(picture.name, "shot one.png");

        let linked = read_attachment(&png, false).unwrap();
        assert!(
            matches!(&linked.what, PromptAttachment::Link { uri, .. } if uri.starts_with("file://") && uri.ends_with("shot%20one.png")),
            "{linked:?}"
        );
        // The name says .png; the bytes say otherwise: a link, never a picture.
        assert!(matches!(
            read_attachment(&text, true).unwrap().what,
            PromptAttachment::Link { .. }
        ));
        assert!(read_attachment(&dir.join("missing.png"), true).is_err());
        assert!(
            read_attachment(&dir, true).is_err(),
            "a folder is not attached"
        );
    }
}
