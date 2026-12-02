//! Changing the text of a Teams write the assistant drafted, before it is allowed.
//!
//! `e` in the confirmation dialog puts the Markdown the agent wrote in the message box, which is the editor everything
//! else is written in (your keymap, Markdown colouring, mentions), labelled EDITING DRAFT. Enter prepares the write
//! again from the new text, as it would have been prepared from the agent's, and shows the dialog again to be allowed or
//! rejected: an edited write is never sent without being seen once more. Esc goes back to the dialog with the agent's
//! text. Whatever was typed in the box before waits where it was and comes back afterwards.

use super::{App, Focus, Overlay, PendingAgentWrite};
use crate::agent::confirm::WriteState;
use crate::agent::permit::WritePermit;

/// A write whose text is being edited in the message box.
pub(super) struct WriteEdit {
    id: u64,
    /// The agent's text, to tell whether anything was changed.
    original: String,
}

impl App {
    /// Whether the message box holds an assistant's draft being edited.
    pub fn editing_agent_write(&self) -> bool {
        self.write_edit.is_some()
    }

    /// Start editing the draft of write `id`, which is waiting to be allowed.
    pub(super) fn begin_agent_write_edit(&mut self, id: u64) {
        let Some(agent) = self.agent.as_ref() else {
            return;
        };
        if agent.confirm.state(id) != Some(WriteState::AwaitingApproval) {
            return;
        }
        let Some(body) = agent
            .pending_writes
            .get(&id)
            .and_then(|pending| pending.prepared.editable_body())
            .map(str::to_owned)
        else {
            self.set_status("this write has no text to edit", true);
            return;
        };
        // A message box, not a prompt, with what was being typed put by.
        self.show_teams_tab();
        self.park_current_teams_box();
        self.overlay = Overlay::None;
        self.write_edit = Some(WriteEdit {
            id,
            original: body.clone(),
        });
        self.editor.set_text(&body);
        self.focus = Focus::Editor;
        self.editor.set_mode(crate::editor::Mode::Insert);
        self.set_status(
            "editing the assistant's draft: Enter reviews it again, Esc goes back to the draft as it was",
            false,
        );
    }

    /// Enter on the draft: prepare the write again from the text in the box and show it to be allowed.
    pub(super) fn finish_agent_write_edit(&mut self) {
        let Some(edit) = self.write_edit.as_ref() else {
            return;
        };
        let id = edit.id;
        let text = teams_client::clean(&self.editor.text())
            .trim_end()
            .to_owned();
        if text.trim().is_empty() {
            self.set_status(
                "a message cannot be empty; Esc goes back to the draft",
                true,
            );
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
                self.set_status(format!("{} (still editing)", error.text), true);
                return;
            }
        };
        let Some(agent) = self.agent.as_mut() else {
            return;
        };
        // The new write is registered before the old one is let go, so a refusal (the same write already in progress)
        // leaves things as they were.
        let Ok((new_id, _)) = agent.confirm.register_aliases(
            session,
            prepared.conversation.clone(),
            prepared.fingerprints(),
            true,
        ) else {
            self.set_status(
                "this exact write is already in progress; change the text or press Esc",
                true,
            );
            return;
        };
        agent.confirm.cancel(id);
        let Some(old) = agent.pending_writes.remove(&id) else {
            return;
        };
        agent.pending_writes.insert(
            new_id,
            PendingAgentWrite {
                session,
                prepared: prepared.clone(),
                response: old.response,
                edited: Some(text),
            },
        );
        let session_approval_unavailable = self.assistant_confirm
            == crate::settings::AssistantConfirm::Session
            && !agent.confirm.can_arm(new_id);
        self.write_edit = None;
        self.editor.clear();
        self.load_current_teams_box();
        self.overlay = Overlay::AgentWrite(
            WritePermit::new(
                new_id,
                &prepared,
                self.assistant_confirm == crate::settings::AssistantConfirm::Session,
            )
            .with_session_approval_unavailable(session_approval_unavailable),
        );
        self.set_status(
            "edited draft: read it once more, then allow or reject",
            false,
        );
    }

    /// Esc: back to the dialog with the draft as the agent wrote it.
    pub(super) fn cancel_agent_write_edit(&mut self) {
        let Some(edit) = self.write_edit.take() else {
            return;
        };
        self.editor.clear();
        self.load_current_teams_box();
        let permit = self.agent.as_ref().and_then(|agent| {
            agent.pending_writes.get(&edit.id).map(|pending| {
                WritePermit::new(
                    edit.id,
                    &pending.prepared,
                    self.assistant_confirm == crate::settings::AssistantConfirm::Session,
                )
                .with_session_approval_unavailable(
                    self.assistant_confirm == crate::settings::AssistantConfirm::Session
                        && !agent.confirm.can_arm(edit.id),
                )
            })
        });
        match permit {
            Some(permit) => self.overlay = Overlay::AgentWrite(permit),
            None => self.restore_agent_modal(),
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
        }
    }

    /// Leave the edit without going back to the dialog: the write it was for has gone.
    pub(super) fn abort_agent_write_edit(&mut self) {
        if self.write_edit.take().is_some() {
            self.editor.clear();
            self.load_current_teams_box();
        }
    }
}
