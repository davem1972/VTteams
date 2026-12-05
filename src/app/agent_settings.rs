//! The dialog for one chat's assistant: folders, instructions and the model, effort and mode it asks for.
//!
//! It opens when a chat is given an assistant (so that the folders and instructions are there from the start, which is
//! the only time an agent takes them without loading the session again) and again from `:agent settings`. The form is
//! the reusable one in `form/`; this file says what is in it and what a saved form does.

use super::{App, Overlay};
use crate::agent::{ConfigChoice, Outbound};
use crate::chat_settings::{
    ChatSettings, MAX_DIRECTORIES, MAX_INSTRUCTIONS_CHARS, MAX_NAME_CHARS, expand_home,
};
use crate::form::{Field, Form, FormEvent};
use ratatui::crossterm::event::{KeyEvent, MouseEvent};
use ratatui::layout::Rect;

/// An open dialog: the form, the chat it is for and whether that chat has no assistant yet (OK then starts one).
pub(super) struct AgentSettingsDialog {
    pub(super) form: Form,
    chat: String,
    creating: bool,
}

impl App {
    /// Turn the assistant on for the open chat: with the dialog first if it has none, since its folders and instructions
    /// can only be given before it starts. One it already has is simply shown, with the box a prompt.
    pub fn start_assistant_here(&mut self) {
        match self.current.clone() {
            Some(id) if self.bound_session_of(&id).is_some() => self.agent_on(),
            _ => self.open_agent_settings(),
        }
    }

    /// Open the settings of the open chat's assistant, or, for a chat without one, the dialog that starts it.
    pub fn open_agent_settings(&mut self) {
        if self.agent.is_none() {
            self.set_status("the assistant is not enabled", true);
            return;
        }
        let Some(chat) = self.current.clone() else {
            self.set_status("open a chat or channel first", true);
            return;
        };
        let session = self.bound_session_of(&chat);
        let current = session
            .and_then(|session| {
                self.agent
                    .as_ref()?
                    .additional_sessions
                    .get(&session)
                    .map(|state| state.settings.clone())
            })
            .or_else(|| self.pending_agent_settings.get(&chat).cloned())
            .unwrap_or_default();
        let name = self
            .current_channel()
            .map(|channel| teams_client::clean(&channel.name))
            .or_else(|| {
                self.current_chat()
                    .map(|chat| teams_client::clean(&chat.title(self.me_id())))
            })
            .unwrap_or_default();
        let creating = session.is_none();
        let title = if creating {
            format!("Assistant for {name}")
        } else {
            format!("Assistant settings: {name}")
        };
        let defaults = self
            .agent
            .as_ref()
            .map_or_else(Defaults::default, |agent| Defaults {
                model: Shown::of(agent.model.as_ref(), &agent.reported.model),
                effort: Shown::of(agent.effort.as_ref(), &agent.reported.effort),
                mode: Shown::of(agent.mode.as_ref(), &agent.reported.mode),
            });
        let form = Form::new(&title, self.keymap, settings_fields(&current, &defaults))
            .with_buttons(if creating { "Start" } else { "Save" }, "Cancel");
        self.agent_settings = Some(Box::new(AgentSettingsDialog {
            form,
            chat,
            creating,
        }));
        self.overlay = Overlay::AgentSettings;
    }

    pub(super) fn on_agent_settings_key(&mut self, key: KeyEvent) {
        let clipboard = self.clipboard.get().or_else(|| self.last_yank.clone());
        let Some(dialog) = self.agent_settings.as_mut() else {
            self.overlay = Overlay::None;
            return;
        };
        dialog.form.set_clipboard(clipboard);
        let event = dialog.form.handle_key(key);
        self.after_agent_settings_event(event);
    }

    pub(super) fn on_agent_settings_mouse(&mut self, mouse: MouseEvent) {
        let area = self.view.screen;
        let Some(dialog) = self.agent_settings.as_mut() else {
            self.overlay = Overlay::None;
            return;
        };
        let event = dialog.form.handle_mouse(area, mouse);
        self.after_agent_settings_event(event);
    }

    pub(super) fn on_agent_settings_paste(&mut self, text: &str) {
        if let Some(dialog) = self.agent_settings.as_mut() {
            dialog.form.paste(text);
        }
    }

    /// What the form's answer means: still open, cancelled, or saved.
    fn after_agent_settings_event(&mut self, event: FormEvent) {
        // What was copied in the form is on the system clipboard too, and where Ctrl-V in the message box finds it.
        let yanked = self
            .agent_settings
            .as_mut()
            .and_then(|dialog| dialog.form.take_yanked());
        if let Some(text) = yanked {
            self.copy_to_clipboard(&text, None);
        }
        match event {
            FormEvent::Pending => {}
            FormEvent::Cancelled => {
                self.agent_settings = None;
                self.overlay = Overlay::None;
            }
            FormEvent::Accepted => {
                let Some(dialog) = self.agent_settings.take() else {
                    self.overlay = Overlay::None;
                    return;
                };
                self.overlay = Overlay::None;
                let settings = read_settings(&dialog.form);
                self.apply_agent_settings(&dialog.chat, dialog.creating, settings);
            }
        }
    }

    /// Give a chat these settings. A new assistant starts with them; one that is running takes the model, effort and mode
    /// at once, the instructions with the next prompt, and the folders when it next loads.
    fn apply_agent_settings(&mut self, chat: &str, creating: bool, new: ChatSettings) {
        if creating {
            self.pending_agent_settings.insert(chat.to_owned(), new);
            self.agent_hidden.remove(chat);
            self.show_bound_agent_tab();
            return;
        }
        let Some(session) = self.bound_session_of(chat) else {
            return;
        };
        let Some(agent) = self.agent.as_mut() else {
            return;
        };
        let Some(state) = agent.additional_sessions.get_mut(&session) else {
            return;
        };
        let old = std::mem::replace(&mut state.settings, new.clone());
        if old == new {
            self.set_status("assistant settings unchanged", false);
            return;
        }
        let mut notes: Vec<&str> = Vec::new();
        // A setting that was given a value is asked for now; one that was emptied can only go back to the profile's the
        // next time the assistant starts.
        let changed = |before: &Option<String>, after: &Option<String>| {
            if before == after { None } else { after.clone() }
        };
        let (model, effort, mode) = (
            changed(&old.model, &new.model),
            changed(&old.effort, &new.effort),
            changed(&old.mode, &new.mode),
        );
        if (old.model.is_some() && new.model.is_none())
            || (old.effort.is_some() && new.effort.is_none())
            || (old.mode.is_some() && new.mode.is_none())
        {
            notes.push(
                "an emptied model, effort or mode returns to the profile's at the next start",
            );
        }
        if model.is_some() || effort.is_some() || mode.is_some() {
            if state.ready && !state.dead {
                let sent = agent.link.request(Outbound::Configure {
                    session,
                    model,
                    effort,
                    mode,
                });
                if let Err(error) = sent {
                    notes.push("the assistant did not take the new model, effort or mode now");
                    log::warn!("assistant: settings change was not accepted: {error}");
                }
            } else {
                notes.push("model, effort and mode apply when the assistant has started");
            }
        }
        let state = agent.additional_sessions.get_mut(&session);
        if let Some(state) = state {
            if old.instructions != new.instructions || old.all_chats != new.all_chats {
                // The next prompt carries the briefing again, with the new instructions and reach in it.
                state.briefed = false;
            }
            if old.directories != new.directories {
                notes.push("folders apply when the assistant next loads");
            }
        }
        if old.all_chats && !new.all_chats {
            // A watch on another conversation was allowed by the setting that has just been taken away.
            self.end_watches(
                Some(session),
                "the person no longer allows this assistant to reach other chats",
            );
            notes.push("its waiting watches ended");
        }
        self.save_agent_sessions();
        let said = if notes.is_empty() {
            "assistant settings saved".to_owned()
        } else {
            format!("assistant settings saved; {}", notes.join("; "))
        };
        self.set_status(said, false);
    }

    /// Lay the open dialog out for `area`, once per frame (drawing only reads it).
    pub fn fit_agent_settings(&mut self, area: Rect) {
        if self.overlay == Overlay::AgentSettings
            && let Some(dialog) = self.agent_settings.as_mut()
        {
            dialog.form.fit(area);
        }
    }

    /// The open dialog's form, for drawing.
    pub fn agent_settings_form(&self) -> Option<&Form> {
        self.agent_settings.as_ref().map(|dialog| &dialog.form)
    }
}

/// What the main session reports for each setting, once it is set up: its current value (the agent's own default where
/// the profile asks for nothing) and the values it accepts.
#[derive(Default)]
pub(super) struct Reported {
    pub(super) model: ConfigChoice,
    pub(super) effort: ConfigChoice,
    pub(super) mode: ConfigChoice,
}

/// What an empty field shows and what can be typed in it.
#[derive(Default)]
struct Shown {
    /// The profile's value, else what the agent reports as its own, else that the agent chooses.
    placeholder: String,
    choices: Vec<String>,
}

impl Shown {
    fn of(profile: Option<&String>, reported: &ConfigChoice) -> Self {
        let placeholder = profile
            .cloned()
            .or_else(|| reported.current.clone())
            .unwrap_or_else(|| "(the agent's own default)".to_owned());
        Self {
            placeholder,
            choices: reported.values.clone(),
        }
    }

    /// `help`, followed by the values the agent offers when it has said.
    fn help(&self, help: &str) -> String {
        if self.choices.is_empty() {
            help.to_owned()
        } else {
            format!("{help} Offered: {}.", self.choices.join(", "))
        }
    }
}

/// What the profile and the agent make of an empty field.
#[derive(Default)]
struct Defaults {
    model: Shown,
    effort: Shown,
    mode: Shown,
}

fn settings_fields(current: &ChatSettings, defaults: &Defaults) -> Vec<Field> {
    vec![
        Field::list("directories", "Folders")
            .items(&current.directories)
            .help(&format!(
                "More folders the agent may work in, absolute (~ is your home), at most {MAX_DIRECTORIES}. Its own folder is the profile's."
            ))
            .validate_text(ChatSettings::directory_error),
        Field::multiline("instructions", "Instructions")
            .value(&current.instructions)
            .max_chars(MAX_INSTRUCTIONS_CHARS)
            .help("What to tell the agent about this chat, after vtteams's own briefing."),
        Field::text("model", "Model")
            .value(current.model.as_deref().unwrap_or(""))
            .max_chars(MAX_NAME_CHARS)
            .placeholder(&defaults.model.placeholder)
            .help(&defaults.model.help(
                "In the agent's own name (opus, sonnet, ...). Empty keeps the one shown.",
            ))
            .validate_text(ChatSettings::name_error),
        Field::text("effort", "Effort")
            .value(current.effort.as_deref().unwrap_or(""))
            .max_chars(MAX_NAME_CHARS)
            .placeholder(&defaults.effort.placeholder)
            .help(&defaults.effort.help(
                "low, medium, high ... as the agent names them. Empty keeps the one shown.",
            ))
            .validate_text(ChatSettings::name_error),
        Field::text("mode", "Permission mode")
            .value(current.mode.as_deref().unwrap_or(""))
            .max_chars(MAX_NAME_CHARS)
            .placeholder(&defaults.mode.placeholder)
            .help(&defaults.mode.help(
                "The agent's own (Claude: default, acceptEdits, plan). Empty keeps the one shown.",
            ))
            .validate_text(ChatSettings::name_error),
        Field::checkbox("all_chats", "Reach all chats", current.all_chats).help(
            "Off: the assistant reads, searches and watches only this chat, and cannot list your others. \
             On: it can reach every chat and channel you can, and what it reads goes to its provider.",
        ),
    ]
}
/// What the form holds, as settings: trimmed, and empty meaning "not set".
fn read_settings(form: &Form) -> ChatSettings {
    let name = |id: &str| {
        form.text(id)
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    ChatSettings {
        directories: form
            .items("directories")
            .unwrap_or_default()
            .into_iter()
            .map(|path| expand_home(&path))
            .filter(|path| !path.is_empty())
            .collect(),
        instructions: form
            .text("instructions")
            .map(|text| text.trim().to_owned())
            .unwrap_or_default(),
        model: name("model"),
        effort: name("effort"),
        mode: name("mode"),
        all_chats: form.checked("all_chats").unwrap_or(false),
    }
}
