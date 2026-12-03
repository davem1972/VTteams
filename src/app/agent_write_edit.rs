//! Changing the text of a Teams write the assistant drafted, before it is allowed.
//!
//! `e` in the confirmation dialog turns its message into an editable one, in a form of its own (the reusable one in
//! `form/`, so it follows your keymap, vim or standard) laid over where the dialog was. Nothing else moves: the message
//! box, and whether it is a prompt or a message, are left exactly as they were. "Review" prepares the write again from the
//! new text, as it would have been prepared from the agent's, and shows the dialog once more to be allowed or rejected:
//! an edited write is never sent without being seen again. Cancel goes back to the agent's text.

use super::{App, Overlay};
use crate::agent::confirm::WriteState;
use crate::form::{Field, Form, FormEvent};
use ratatui::crossterm::event::{KeyEvent, MouseEvent};
use ratatui::layout::Rect;

/// A write whose text is being edited.
pub(super) struct WriteEdit {
    id: u64,
    /// The agent's text, to tell whether anything was changed.
    original: String,
    pub(super) form: Form,
}

/// The most a message can be, in characters: well over what Teams takes, so the limit is the service's to enforce.
const MAX_CHARS: usize = 28_000;

impl App {
    /// Start editing the draft of write `id`, which is waiting to be allowed.
    pub(super) fn begin_agent_write_edit(&mut self, id: u64) {
        let Some(agent) = self.agent.as_ref() else {
            return;
        };
        if agent.confirm.state(id) != Some(WriteState::AwaitingApproval) {
            return;
        }
        let Some((body, recipient)) = agent.pending_writes.get(&id).and_then(|pending| {
            pending
                .prepared
                .editable_body()
                .map(|body| (body.to_owned(), pending.prepared.recipient.clone()))
        }) else {
            self.set_status("this write has no text to edit", true);
            return;
        };
        let form = Form::new(
            &format!("Edit the draft to {recipient}"),
            self.keymap,
            vec![
                Field::multiline("body", "Message")
                    .value(&body)
                    .max_chars(MAX_CHARS)
                    .help("Markdown, as in the message box. It is shown to you once more before it is sent.")
                    .required(),
            ],
        )
        .with_buttons("Review", "Back");
        self.write_edit = Some(WriteEdit {
            id,
            original: body,
            form,
        });
        self.overlay = Overlay::AgentWriteEdit;
    }

    pub(super) fn on_agent_write_edit_key(&mut self, key: KeyEvent) {
        let clipboard = self.clipboard.get().or_else(|| self.last_yank.clone());
        let Some(edit) = self.write_edit.as_mut() else {
            self.overlay = Overlay::None;
            return;
        };
        edit.form.set_clipboard(clipboard);
        let event = edit.form.handle_key(key);
        self.after_agent_write_edit_event(event);
    }

    pub(super) fn on_agent_write_edit_mouse(&mut self, mouse: MouseEvent) {
        let area = self.view.screen;
        let Some(edit) = self.write_edit.as_mut() else {
            self.overlay = Overlay::None;
            return;
        };
        let event = edit.form.handle_mouse(area, mouse);
        self.after_agent_write_edit_event(event);
    }

    pub(super) fn on_agent_write_edit_paste(&mut self, text: &str) {
        if let Some(edit) = self.write_edit.as_mut() {
            edit.form.paste(text);
        }
    }

    fn after_agent_write_edit_event(&mut self, event: FormEvent) {
        let yanked = self
            .write_edit
            .as_mut()
            .and_then(|edit| edit.form.take_yanked());
        if let Some(text) = yanked {
            self.copy_to_clipboard(&text, None);
        }
        match event {
            FormEvent::Pending => {}
            FormEvent::Cancelled => self.cancel_agent_write_edit(),
            FormEvent::Accepted => self.finish_agent_write_edit(),
        }
    }

    /// Lay the open edit out for `area`, once per frame (drawing only reads it).
    pub fn fit_agent_write_edit(&mut self, area: Rect) {
        if self.overlay == Overlay::AgentWriteEdit
            && let Some(edit) = self.write_edit.as_mut()
        {
            edit.form.fit(area);
        }
    }

    /// The open edit's form, for drawing.
    pub fn agent_write_edit_form(&self) -> Option<&Form> {
        self.write_edit.as_ref().map(|edit| &edit.form)
    }

    /// "Review": prepare the write again from the new text and show it to be allowed.
    fn finish_agent_write_edit(&mut self) {
        let Some(edit) = self.write_edit.as_ref() else {
            return;
        };
        let id = edit.id;
        let text = teams_client::clean(&edit.form.text("body").unwrap_or_default())
            .trim_end()
            .to_owned();
        if text.trim().is_empty() {
            self.set_status("a message cannot be empty", true);
            return;
        }
        if text == edit.original {
            self.cancel_agent_write_edit();
            return;
        }
        let Some(pending) = self
            .agent
            .as_ref()
            .and_then(|agent| agent.pending_writes.get(&id))
        else {
            self.abort_agent_write_edit();
            self.set_status("that write is no longer waiting; nothing was sent", true);
            return;
        };
        let session = pending.session;
        let Some(input) = pending.prepared.source_with_body(text.clone()) else {
            self.abort_agent_write_edit();
            return;
        };
        let prepared = match self.prepare_agent_write_input(input, None) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.set_status(error.text, true);
                return;
            }
        };
        // The old write is let go and the new one queued as any write is, with every check it has; being edited, it is
        // always shown to be allowed. If the checks refuse it the agent is told, as for any refused write.
        let Some(agent) = self.agent.as_mut() else {
            return;
        };
        agent.confirm.cancel(id);
        let Some(old) = agent.pending_writes.remove(&id) else {
            return;
        };
        self.write_edit = None;
        self.overlay = Overlay::None;
        self.queue_prepared_write(session, prepared, old.response, Some(text));
        if matches!(self.overlay, Overlay::AgentWrite(_)) {
            self.set_status(
                "edited draft: read it once more, then allow or reject",
                false,
            );
        } else {
            self.restore_agent_modal();
        }
    }

    /// Back to the dialog with the draft as the agent wrote it.
    pub(super) fn cancel_agent_write_edit(&mut self) {
        let Some(edit) = self.write_edit.take() else {
            return;
        };
        match self.write_permit(edit.id) {
            Some(permit) => self.overlay = Overlay::AgentWrite(permit),
            None => {
                self.overlay = Overlay::None;
                self.restore_agent_modal();
            }
        }
    }

    /// Drop an edit whose write is no longer waiting (the session ended, or it was cancelled).
    pub(super) fn drop_agent_write_edit_if_gone(&mut self) {
        let gone = self.write_edit.as_ref().is_some_and(|edit| {
            self.agent
                .as_ref()
                .is_none_or(|agent| !agent.pending_writes.contains_key(&edit.id))
        });
        if gone {
            self.abort_agent_write_edit();
            self.set_status(
                "the write being edited was cancelled; nothing was sent",
                true,
            );
            self.restore_agent_modal();
        }
    }

    /// Leave the edit without going back to the dialog: the write it was for has gone.
    fn abort_agent_write_edit(&mut self) {
        self.write_edit = None;
        if self.overlay == Overlay::AgentWriteEdit {
            self.overlay = Overlay::None;
        }
    }
}
