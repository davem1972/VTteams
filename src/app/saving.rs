//! Saving the pictures and files of a message: a small popup lists what the selected message holds, and from it a
//! picture or file is saved to the Downloads folder, a picture is copied to the clipboard, or either is opened.
//!
//! The backend fetches the bytes as stored ([`teams_client::Backend::download`]), by the same rules as pictures on the
//! screen: only from the service's own hosts with its own credential, and content from outside the organisation only
//! once the person has loaded it (`L` / `Ctrl-L`). The name a sender gave is made safe before it is a path
//! (`files::safe_file_name`), and nothing is written over: a taken name gets a number. Both need the machine in front of
//! the person, so over SSH a file is saved on the machine vtteams runs on (and said so) and a picture cannot be copied.

use super::{App, Ev, Overlay};
use crate::app::input::types_text;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// One thing in a message that can be saved: a picture shown in it, or a file attached to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRow {
    /// What it is called: the attachment's name, or "picture N".
    pub name: String,
    pub url: String,
    pub picture: bool,
}

/// The open popup: what the message holds and which row is chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilesView {
    pub rows: Vec<FileRow>,
    pub sel: usize,
    /// The address of a file that could not be verified as from the person's organisation, shown again so that a
    /// second Enter (or `c`) fetches it anyway. Only this popup's keys grant that; closing it grants nothing.
    pub confirm: Option<String>,
}

/// What the popup says above its keys when it asks for that second press.
pub const OUTSIDE_NOTE: &str = "From outside your organisation, or that could not be checked. ⏎ again saves it anyway (c copies it); esc leaves it.";

/// What was being done with a file when it could not be verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Save,
    Copy,
}

impl App {
    /// What the selected message holds that can be saved, in the order it shows them: its pictures, then its files.
    fn files_of_selected(&self) -> Vec<FileRow> {
        let Some(st) = self.state() else {
            return Vec::new();
        };
        let Some(msg) = st.messages().get(st.sel) else {
            return Vec::new();
        };
        let (start, end) = (
            st.transcript
                .starts
                .get(st.sel)
                .copied()
                .unwrap_or(usize::MAX),
            st.transcript.ends.get(st.sel).copied().unwrap_or(0),
        );
        let mut rows: Vec<FileRow> = Vec::new();
        for (lines, url) in &st.transcript.image_rows {
            if lines.start >= start && lines.start <= end && !rows.iter().any(|r| &r.url == url) {
                rows.push(FileRow {
                    name: format!("picture {}", rows.len() + 1),
                    url: url.clone(),
                    picture: true,
                });
            }
        }
        for a in &msg.attachments {
            let Some(url) = a.url.clone() else { continue };
            if rows.iter().any(|r| r.url == url) {
                continue;
            }
            rows.push(FileRow {
                name: crate::convert::escape_name(&a.name),
                url,
                picture: crate::convert::is_image_attachment(&a.content_type),
            });
        }
        rows
    }

    #[cfg(test)]
    pub(super) fn files_of_selected_for_test(&self) -> Vec<FileRow> {
        self.files_of_selected()
    }

    /// Open the popup for the selected message (vim `s`, standard `Ctrl-S` in the conversation, `:files`).
    pub fn open_files(&mut self) {
        if !self.backend.can_download() {
            self.set_status("this service cannot download pictures or files", true);
            return;
        }
        let rows = self.files_of_selected();
        if rows.is_empty() {
            self.set_status("this message has no pictures or files to save", true);
            return;
        }
        self.overlay = Overlay::Files(FilesView {
            rows,
            sel: 0,
            confirm: None,
        });
    }

    /// A file the person chose could not be verified: show it again on its own, asking for a second press to fetch it
    /// anyway. A popup already open stays, and the status line says what to do instead.
    pub(super) fn on_download_outside(&mut self, row: FileRow, intent: Intent) {
        if self.overlay != Overlay::None {
            self.set_status(
                format!(
                    "{} is from outside your organisation, or that could not be checked: open it again (Ctrl-S) to {} it anyway",
                    row.name,
                    if intent == Intent::Copy { "copy" } else { "save" }
                ),
                true,
            );
            return;
        }
        let confirm = Some(row.url.clone());
        self.overlay = Overlay::Files(FilesView {
            rows: vec![row],
            sel: 0,
            confirm,
        });
    }

    /// Whether `url` may be fetched from outside the organisation: the person loaded it (`L`), or said so in this
    /// popup just now.
    fn outside_allowed(&self, url: &str, view: &FilesView) -> bool {
        self.explicit_loads.contains(url) || view.confirm.as_deref() == Some(url)
    }

    pub(super) fn on_files_key(&mut self, key: KeyEvent, mut view: FilesView) {
        let last = view.rows.len().saturating_sub(1);
        let text = types_text(key.modifiers);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') if text || key.code == KeyCode::Esc => {
                self.overlay = Overlay::None;
                return;
            }
            KeyCode::Up | KeyCode::Char('k') if key.code == KeyCode::Up || text => {
                view.sel = view.sel.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') if key.code == KeyCode::Down || text => {
                view.sel = (view.sel + 1).min(last);
            }
            KeyCode::Char(c @ '1'..='9') if text && (c as usize - '1' as usize) <= last => {
                view.sel = c as usize - '1' as usize;
            }
            KeyCode::Enter | KeyCode::Char('s') if key.code == KeyCode::Enter || text => {
                if let Some(row) = view.rows.get(view.sel).cloned() {
                    let outside = self.outside_allowed(&row.url, &view);
                    self.overlay = Overlay::None;
                    self.save_to_downloads(row, outside);
                } else {
                    self.overlay = Overlay::None;
                }
                return;
            }
            KeyCode::Char('c') if text => {
                if let Some(row) = view.rows.get(view.sel).cloned() {
                    let outside = self.outside_allowed(&row.url, &view);
                    self.overlay = Overlay::None;
                    self.copy_picture(row, outside);
                } else {
                    self.overlay = Overlay::None;
                }
                return;
            }
            KeyCode::Char('o') if text => {
                if let Some(row) = view.rows.get(view.sel).cloned() {
                    if row.picture && self.images.store().map.contains_key(&row.url) {
                        self.open_picture(&row.url);
                    } else {
                        self.open_link(&row.url);
                    }
                }
                self.overlay = Overlay::None;
                return;
            }
            _ => {}
        }
        self.overlay = Overlay::Files(view);
    }

    /// Fetch `row` as stored and write it, under a safe name nobody else's file has, in the Downloads folder.
    fn save_to_downloads(&mut self, row: FileRow, outside: bool) {
        let dir = match self.downloads_dir.clone() {
            Ok(dir) => dir,
            Err(why) => {
                self.set_status(why, true);
                return;
            }
        };
        let remote = self.remote;
        let url = row.url.clone();
        self.set_status(format!("saving {}…", row.name), false);
        self.spawn_action(
            move |backend| backend.download(&url, outside),
            move |result| match result {
                Ok(download) => {
                    let given = download.name.clone().unwrap_or_else(|| row.name.clone());
                    let name = crate::files::with_extension_for(
                        &crate::files::safe_file_name(&given, "download"),
                        &download.bytes,
                    );
                    match crate::files::save_new(&dir, &name, &download.bytes) {
                        Ok(path) => Ev::Notice {
                            text: format!(
                                "saved {} ({}){}",
                                path.display(),
                                crate::app::attachments::size_words(download.bytes.len() as u64),
                                if remote {
                                    " on the machine vtteams runs on"
                                } else {
                                    ""
                                }
                            ),
                            error: false,
                        },
                        Err(why) => Ev::Notice {
                            text: why,
                            error: true,
                        },
                    }
                }
                Err(teams_client::Error::UnverifiedContent { .. }) if !outside => {
                    Ev::DownloadOutside {
                        row,
                        intent: Intent::Save,
                    }
                }
                Err(e) => Ev::Notice {
                    text: format!("cannot save {}: {}", row.name, super::describe_side(&e)),
                    error: true,
                },
            },
        );
    }

    /// Fetch a picture and put it on the clipboard, to paste into another program.
    fn copy_picture(&mut self, row: FileRow, outside: bool) {
        if !row.picture {
            self.set_status(
                format!("{} is not a picture: save it instead (Enter)", row.name),
                true,
            );
            return;
        }
        let clipboard = std::sync::Arc::clone(&self.clipboard);
        let url = row.url.clone();
        self.set_status(format!("copying {}…", row.name), false);
        self.spawn_action(
            move |backend| backend.download(&url, outside),
            move |result| match result {
                Err(teams_client::Error::UnverifiedContent { .. }) if !outside => {
                    Ev::DownloadOutside {
                        row,
                        intent: Intent::Copy,
                    }
                }
                other => match other
                    .map_err(|e| super::describe_side(&e))
                    .and_then(|d| clipboard.set_picture(&d.bytes))
                {
                    Ok(()) => Ev::Notice {
                        text: format!("copied {} to the clipboard", row.name),
                        error: false,
                    },
                    Err(why) => Ev::Notice {
                        text: format!("cannot copy {}: {why}", row.name),
                        error: true,
                    },
                },
            },
        );
    }
}
