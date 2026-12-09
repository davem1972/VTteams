//! Target resolution, confirmation and one-shot dispatch for assistant Teams writes.

use super::{App, Overlay, PendingAgentWrite, describe_side, send_tool_response};
use crate::agent::SessionId;
use crate::agent::confirm::{WriteFinish, WriteState};
use crate::agent::mcp::McpResponse;
use crate::agent::permit::WritePermit;
use crate::agent::reads::{self, Place, Who};
use crate::agent::tools::{self, PreparedWrite, WriteInput, WriteIntent, WriteOperation};
use std::sync::mpsc::SyncSender;
use std::time::Instant;
use teams_client::{Channel, Delivery, EmojiInfo, Msg, OutMention, ReplyTarget, same_emoji};

pub(super) struct FinishedAgentWrite {
    pub(super) session: SessionId,
    pub(super) id: u64,
    pub(super) action: String,
    pub(super) conversation: String,
    pub(super) fingerprints: Vec<String>,
    pub(super) result: Result<Option<String>, teams_client::Error>,
    pub(super) response: SyncSender<McpResponse>,
    pub(super) edited: Option<String>,
}

/// The row a dialog shows when session mode is on but this write's approval cannot cover later ones.
fn withheld_notice(reason: &str) -> String {
    format!(
        "Session mode: Allow covers this write only, because {reason}. Later writes will ask again."
    )
}

/// `permit` with the rows a person must see before allowing: why this approval cannot cover later writes (in session
/// mode only), then what the session has read.
fn with_notices(mut permit: WritePermit, withheld: Option<&str>, rows: &[String]) -> WritePermit {
    if let Some(reason) = withheld {
        permit = permit.with_notice(withheld_notice(reason));
    }
    for row in rows {
        permit = permit.with_notice(row.clone());
    }
    permit
}

impl App {
    /// Who can see a conversation, leaving out the signed-in person: a chat's members, if the roster is known.
    fn who_sees(&self, id: &str) -> Who {
        let me = self.me_id();
        match self.chats.items().iter().find(|chat| chat.id == id) {
            Some(chat) if !chat.members.is_empty() => Who::People(
                chat.members
                    .iter()
                    .filter(|member| member.id != me)
                    .map(|member| member.id.clone())
                    .collect(),
            ),
            _ => Who::Unknown,
        }
    }

    /// A conversation the assistant read, named for a dialog row and with who can see it.
    fn read_place(&self, id: &str) -> Place {
        let label = if let Some(chat) = self.chats.items().iter().find(|chat| chat.id == id) {
            chat.title(self.me_id())
        } else if let Some((team, channel, _)) = self.channel_target(id) {
            format!("{team} › {}", channel.name)
        } else {
            "a conversation that is no longer listed".to_owned()
        };
        Place {
            label: reads::short_label(&crate::inline_style::strip(&teams_client::clean(&label))),
            who: self.who_sees(id),
        }
    }

    /// What the person must be shown beside a write to `conversation` from `session`, from what it has read: other
    /// conversations the people who will see the message cannot see, whatever vtteams could not compare, and the
    /// assistant's own tools. Empty when there is nothing to say.
    fn write_rows(&self, session: SessionId, conversation: &str) -> Vec<String> {
        let Some(reads) = self
            .agent
            .as_ref()
            .and_then(|agent| agent.reads.get(&session))
        else {
            return Vec::new();
        };
        reads::notes(reads, conversation, &self.who_sees(conversation), |id| {
            self.read_place(id)
        })
    }

    pub(super) fn prepare_agent_write(
        &self,
        name: &str,
        arguments: &serde_json::Value,
        catalog: Option<&[EmojiInfo]>,
    ) -> Result<PreparedWrite, tools::ToolResult> {
        let input = tools::parse_write(
            name,
            arguments,
            tools::Capabilities::of(self.backend.as_ref()),
        )?;
        self.prepare_agent_write_input(input, catalog)
    }

    pub(super) fn prepare_agent_write_input(
        &self,
        input: WriteInput,
        catalog: Option<&[EmojiInfo]>,
    ) -> Result<PreparedWrite, tools::ToolResult> {
        if self.me_id().is_empty() {
            return Err(tools::ToolResult::error(
                "the signed-in account is not known yet; retry after teams_me returns",
            ));
        }
        let source = input.clone();
        let conversation = input.conversation.clone();
        let channel = self.channel_target(&conversation);
        let chat = self
            .chats
            .items()
            .iter()
            .find(|chat| chat.id == conversation);
        let (recipient, is_channel) = match (&channel, chat) {
            // The name only: the id is the first of the details, where it has a row to itself.
            (Some((team, channel, _)), _) => (format!("{} › {}", team, channel.name), true),
            (None, Some(chat)) => (teams_client::clean(&chat.title(self.me_id())), false),
            (None, None) => {
                return Err(tools::ToolResult::error(
                    "conversation_id is not a known chat or channel; no write was prepared",
                ));
            }
        };
        let state = self.states.get(&conversation);
        let target = |message_id: &str| {
            state.and_then(|state| {
                state
                    .messages()
                    .iter()
                    .find(|message| message.id == message_id)
            })
        };
        let target_error = || {
            tools::ToolResult::error(
                "target message is not in the loaded conversation; read it first, then retry",
            )
        };
        let invalid_target = |message: &Msg| {
            message.system
                || message.deleted
                || !matches!(&message.delivery, Delivery::Sent)
                || message.id.starts_with("local-")
        };
        let candidates = self.mention_candidates_for(&conversation);
        let convert_body = |body: &str| {
            crate::convert::markdown_to_html_noting(
                body,
                &candidates,
                self.me_id(),
                self.backend.code_block_style(),
            )
        };
        let mut details = vec![format!("Conversation id: {conversation}")];
        let (action, payload, audience, operation) = match input.intent {
            WriteIntent::Send => {
                if is_channel {
                    return Err(tools::ToolResult::error(
                        "teams_send is for chats; use teams_post for a channel",
                    ));
                }
                let body = input.body.as_deref().unwrap_or_default();
                let (html, mentions, ambiguous) = convert_body(body);
                mention_details(&mut details, &mentions, &ambiguous);
                (
                    "Send chat message".to_owned(),
                    html.clone(),
                    None,
                    WriteOperation::Send {
                        conversation: conversation.clone(),
                        html,
                        mentions,
                        reply_to: None,
                    },
                )
            }
            WriteIntent::Reply { message_id } => {
                if is_channel {
                    return Err(tools::ToolResult::error(
                        "teams_reply is for quoted chat replies; use teams_post with thread_id for a channel",
                    ));
                }
                let message = target(&message_id).ok_or_else(target_error)?;
                if invalid_target(message) {
                    return Err(tools::ToolResult::error(
                        "quoted message is not a sent message; no plain send was attempted",
                    ));
                }
                let reply = ReplyTarget {
                    id: message.id.clone(),
                    from_id: message.from_id.clone(),
                    from_name: teams_client::clean(&message.from_name),
                    preview: bounded_preview(message),
                };
                let (html, mentions, ambiguous) =
                    convert_body(input.body.as_deref().unwrap_or_default());
                mention_details(&mut details, &mentions, &ambiguous);
                details.push(format!("Quoted message: {} — {}", reply.id, reply.preview));
                (
                    "Send quoted reply".to_owned(),
                    html.clone(),
                    None,
                    WriteOperation::Send {
                        conversation: conversation.clone(),
                        html,
                        mentions,
                        reply_to: Some(reply),
                    },
                )
            }
            WriteIntent::Edit { message_id } => {
                if is_channel || !self.backend.can_edit() {
                    return Err(tools::ToolResult::error(
                        "unsupported: edit message: this backend cannot edit this chat message",
                    ));
                }
                let message = target(&message_id).ok_or_else(target_error)?;
                if invalid_target(message) || message.from_id.as_deref() != Some(self.me_id()) {
                    return Err(tools::ToolResult::error(
                        "only your own sent chat messages can be edited",
                    ));
                }
                let (html, mentions, ambiguous) =
                    convert_body(input.body.as_deref().unwrap_or_default());
                mention_details(&mut details, &mentions, &ambiguous);
                details.push(format!("Message id: {message_id}"));
                (
                    "Edit chat message".to_owned(),
                    html.clone(),
                    None,
                    WriteOperation::Edit {
                        conversation: conversation.clone(),
                        message_id,
                        html,
                        mentions,
                    },
                )
            }
            WriteIntent::React {
                message_id,
                emoji,
                on,
            } => {
                let offered = catalog.ok_or_else(|| {
                    tools::ToolResult::error(
                        "the backend reaction list is unavailable; no reaction was prepared",
                    )
                })?;
                let accepted = offered
                    .iter()
                    .find(|entry| same_emoji(&emoji, &entry.emoji))
                    .ok_or_else(|| {
                        tools::ToolResult::error(
                            "invalid reaction: the backend does not accept this emoji",
                        )
                    })?;
                let message = target(&message_id).ok_or_else(target_error)?;
                if invalid_target(message) {
                    return Err(tools::ToolResult::error(
                        "reaction target is not a sent message",
                    ));
                }
                details.push(format!("Message id: {message_id}"));
                details.push(format!(
                    "{} reaction {}",
                    if on { "Add" } else { "Remove" },
                    accepted.emoji
                ));
                (
                    if on {
                        "Add reaction".to_owned()
                    } else {
                        "Remove reaction".to_owned()
                    },
                    String::new(),
                    None,
                    WriteOperation::React {
                        conversation: conversation.clone(),
                        message_id,
                        emoji: accepted.emoji.clone(),
                        on,
                    },
                )
            }
            WriteIntent::Post { thread_id, subject } => {
                let Some((team, channel, team_archived)) = channel else {
                    return Err(tools::ToolResult::error(
                        "teams_post requires a channel conversation",
                    ));
                };
                if team_archived || channel.archived || !self.backend.can_post_to_channels() {
                    return Err(tools::ToolResult::error(
                        "unsupported: post to channel: this channel is archived or posting is unavailable",
                    ));
                }
                if let Some(thread_id) = &thread_id {
                    let root = target(thread_id).ok_or_else(target_error)?;
                    if invalid_target(root) || root.root_id.is_some() {
                        return Err(tools::ToolResult::error(
                            "thread_id must identify a loaded top-level channel post",
                        ));
                    }
                }
                let (html, mentions, ambiguous) =
                    convert_body(input.body.as_deref().unwrap_or_default());
                mention_details(&mut details, &mentions, &ambiguous);
                if let Some(subject) = &subject {
                    details.push(format!("Subject: {subject}"));
                } else {
                    details.push("Subject: none".to_owned());
                }
                if let Some(thread_id) = &thread_id {
                    details.push(format!("Thread root id: {thread_id}"));
                }
                let audience = format!("Everyone in {team} › {} will see this.", channel.name);
                (
                    if thread_id.is_some() {
                        "Post channel thread reply".to_owned()
                    } else {
                        "Create channel post".to_owned()
                    },
                    html.clone(),
                    Some(audience),
                    WriteOperation::Post {
                        channel: conversation.clone(),
                        html,
                        mentions,
                        subject,
                        thread_id,
                    },
                )
            }
            WriteIntent::EditPost { message_id } => {
                let Some((team, channel, team_archived)) = channel else {
                    return Err(tools::ToolResult::error(
                        "teams_edit_post requires a channel conversation",
                    ));
                };
                if team_archived || channel.archived || !self.backend.can_edit_posts() {
                    return Err(tools::ToolResult::error(
                        "unsupported: edit post: editing posts is unavailable for this channel",
                    ));
                }
                let message = target(&message_id).ok_or_else(target_error)?;
                if invalid_target(message)
                    || message.root_id.is_some()
                    || message.from_id.as_deref() != Some(self.me_id())
                {
                    return Err(tools::ToolResult::error(
                        "only your own sent top-level channel posts can be edited",
                    ));
                }
                let subject = message.subject.clone();
                let (html, mentions, ambiguous) =
                    convert_body(input.body.as_deref().unwrap_or_default());
                mention_details(&mut details, &mentions, &ambiguous);
                details.push(format!("Post id: {message_id}"));
                details.push(format!(
                    "Subject retained: {}",
                    subject.as_deref().unwrap_or("none")
                ));
                (
                    "Edit channel post".to_owned(),
                    html.clone(),
                    Some(format!(
                        "Everyone in {team} › {} will see the edited post.",
                        channel.name
                    )),
                    WriteOperation::EditPost {
                        channel: conversation.clone(),
                        message_id,
                        subject,
                        html,
                        mentions,
                    },
                )
            }
        };
        Ok(PreparedWrite::new(
            conversation,
            recipient,
            action,
            payload,
            details,
            audience,
            operation,
        )
        .with_source(source))
    }

    pub(super) fn validate_agent_reaction_target(
        &self,
        input: &WriteInput,
    ) -> Result<(), tools::ToolResult> {
        let WriteIntent::React { message_id, .. } = &input.intent else {
            return Ok(());
        };
        let known_conversation = self.channel_target(&input.conversation).is_some()
            || self
                .chats
                .items()
                .iter()
                .any(|chat| chat.id == input.conversation);
        if !known_conversation {
            return Err(tools::ToolResult::error(
                "conversation_id is not a known chat or channel",
            ));
        }
        let message = self
            .states
            .get(&input.conversation)
            .and_then(|state| {
                state
                    .messages()
                    .iter()
                    .find(|message| message.id == *message_id)
            })
            .ok_or_else(|| {
                tools::ToolResult::error(
                    "reaction target is not in the loaded conversation; read it first, then retry",
                )
            })?;
        if message.system
            || message.deleted
            || !matches!(&message.delivery, Delivery::Sent)
            || message.id.starts_with("local-")
        {
            return Err(tools::ToolResult::error(
                "reaction target is not a sent message",
            ));
        }
        Ok(())
    }

    fn channel_target(&self, id: &str) -> Option<(String, Channel, bool)> {
        if let Some((team, channel)) = self.teams.channel(id) {
            return Some((
                teams_client::clean(&team.name),
                channel.clone(),
                team.archived,
            ));
        }
        self.current_channel()
            .filter(|opened| opened.id == id)
            .map(|opened| {
                (
                    teams_client::clean(&opened.team),
                    Channel {
                        id: opened.id.clone(),
                        name: teams_client::clean(&opened.name),
                        general: false,
                        kind: opened.kind,
                        archived: opened.archived,
                        shown: true,
                        pinned: false,
                        muted: false,
                        followed: false,
                        favorite: None,
                        unread: false,
                        last: None,
                    },
                    false,
                )
            })
    }

    pub(super) fn queue_agent_write(
        &mut self,
        session: SessionId,
        prepared: PreparedWrite,
        response: SyncSender<McpResponse>,
    ) {
        self.queue_prepared_write(session, prepared, response, None);
    }

    /// [`queue_agent_write`](Self::queue_agent_write), for a write whose text the person changed (`edited`): it is always
    /// shown to be allowed, whatever the session policy, and the agent is told what was really sent.
    pub(super) fn queue_prepared_write(
        &mut self,
        session: SessionId,
        prepared: PreparedWrite,
        response: SyncSender<McpResponse>,
        edited: Option<String>,
    ) {
        if let Some(reason) = self.prepared_agent_write_block_reason(&prepared) {
            send_tool_response(response, tools::ToolResult::error(reason));
            return;
        }
        let rows = self.write_rows(session, &prepared.conversation);
        let withheld = self.session_approval_withheld(session, &rows);
        let session_mode = self.assistant_confirm == crate::settings::AssistantConfirm::Session;
        let session_policy = session_mode && withheld.is_none();
        let Some(agent) = self.agent.as_mut() else {
            send_tool_response(
                response,
                tools::ToolResult::error("assistant ACP session ended before approval"),
            );
            return;
        };
        let session_ready = if session == agent.session {
            agent.ready && !agent.dead
        } else {
            agent
                .additional_sessions
                .get(&session)
                .is_some_and(|state| state.ready && !state.dead)
        };
        if !session_ready {
            send_tool_response(
                response,
                tools::ToolResult::error("assistant ACP session ended before approval"),
            );
            return;
        }
        // Session approval covers later link-free writes only: every destination must be reviewed, and an
        // unverified payload must reach the fail-closed dialog rather than bypassing it.
        let requires_target_review = crate::convert::outgoing_html_targets(&prepared.payload)
            .is_none_or(|targets| !targets.is_empty());
        // A draft the person asked for the changes of is theirs and opens at once.
        let drafted_by_person = edited.is_some();
        let watching = agent.watching_turns.contains(&session);
        let confirm_always = self.assistant_confirm == crate::settings::AssistantConfirm::Always
            || requires_target_review
            || edited.is_some()
            || withheld.is_some();
        let registered = agent.confirm.register_aliases(
            session,
            prepared.conversation.clone(),
            prepared.fingerprints(),
            confirm_always,
        );
        let (id, needs_modal) = match registered {
            Ok(value) => value,
            Err(()) => {
                send_tool_response(
                    response,
                    tools::ToolResult::error(
                        "this exact Teams write is blocked or the approval gate is full; no write was dispatched",
                    ),
                );
                return;
            }
        };
        // What a watching assistant writes answers other people's messages, which they choose when it happens. A dialog
        // for each would let anyone who posts in the chat take the screen, so it waits for the person to ask for it.
        let parked = needs_modal && watching && !drafted_by_person;
        let pending = PendingAgentWrite {
            session,
            prepared: prepared.clone(),
            response,
            edited,
            rows: rows.clone(),
            parked,
        };
        agent.pending_writes.insert(id, pending);
        if parked {
            self.set_status(
                "the assistant has a draft waiting; review it with :agent drafts",
                false,
            );
        } else if needs_modal {
            let permit = WritePermit::new(id, &prepared, session_policy)
                .with_session_approval_unavailable(session_policy && !agent.confirm.can_arm(id));
            let permit = with_notices(permit, session_mode.then_some(withheld).flatten(), &rows);
            self.overlay = Overlay::AgentWrite(permit);
            self.set_status("assistant Teams write awaits approval", false);
        } else {
            self.dispatch_agent_write(id);
        }
    }

    fn prepared_agent_write_block_reason(&self, prepared: &PreparedWrite) -> Option<&'static str> {
        if self.uncertain_agent_writes_saturated
            || self.uncertain_agent_writes.len() >= crate::agent::confirm::MAX_UNCERTAIN_WRITES
        {
            return Some(
                "write safety capacity is exhausted after ambiguous delivery; inspect the conversation before restarting",
            );
        }
        let fingerprints = prepared.fingerprints();
        if fingerprints.iter().any(|fingerprint| {
            self.uncertain_agent_writes
                .contains(&(prepared.conversation.clone(), fingerprint.clone()))
        }) {
            return Some(
                "delivery of this exact Teams write was unknown; inspect the conversation before taking any further action",
            );
        }
        if self
            .active_agent_writes
            .values()
            .any(|(conversation, active)| {
                *conversation == prepared.conversation
                    && fingerprints
                        .iter()
                        .any(|fingerprint| active.contains(fingerprint))
            })
        {
            return Some("this exact Teams write is already in progress; no write was dispatched");
        }
        if self.active_agent_writes.len() >= crate::agent::confirm::MAX_ACTIVE_WRITES {
            return Some(
                "too many assistant Teams writes are in progress; no write was dispatched",
            );
        }
        None
    }

    fn agent_write_block_reason(&self, id: u64) -> Option<&'static str> {
        let pending = self.agent.as_ref()?.pending_writes.get(&id)?;
        self.prepared_agent_write_block_reason(&pending.prepared)
    }

    fn reject_agent_write_before_dispatch(&mut self, id: u64, reason: &str) {
        let Some(agent) = self.agent.as_mut() else {
            return;
        };
        if !agent.confirm.cancel(id) {
            return;
        }
        if let Some(pending) = agent.pending_writes.remove(&id) {
            send_tool_response(pending.response, tools::ToolResult::error(reason));
        }
        if matches!(&self.overlay, Overlay::AgentWrite(write) if write.id == id) {
            self.overlay = Overlay::None;
        }
        self.set_status(reason, true);
        self.restore_agent_modal();
    }

    /// Why an approval given for a conversation cannot cover the later writes of `session`, if it cannot.
    ///
    /// An approval stands for "I have seen what this assistant is doing and trust the next write like it". That holds
    /// while the person is prompting it and reading what it reads. It does not hold while the assistant is watching a
    /// conversation, where the next write answers a message the person has not seen, nor in a session that came back
    /// from the agent's saved history, where vtteams has no record of what was read. Nor does it hold once the session
    /// has taken in what the people who will see the next message may not be able to see: `rows` is what
    /// [`write_rows`](Self::write_rows) found for this write.
    fn session_approval_withheld(
        &self,
        session: SessionId,
        rows: &[String],
    ) -> Option<&'static str> {
        let agent = self.agent.as_ref()?;
        if agent.watching_turns.contains(&session) {
            Some("the assistant is watching a conversation and answering other people's messages")
        } else if agent.restored_sessions.contains(&session) {
            Some("this session came back from earlier history that vtteams has no record of")
        } else if !rows.is_empty() {
            Some(
                "what this session has read may not be visible to everyone who will see this message",
            )
        } else {
            None
        }
    }

    /// Whether approving write `id` may arm its conversation for the session's later link-free writes.
    fn session_approval_applies(&self, id: u64) -> bool {
        self.assistant_confirm == crate::settings::AssistantConfirm::Session
            && self
                .agent
                .as_ref()
                .and_then(|agent| agent.pending_writes.get(&id))
                .is_some_and(|pending| {
                    self.session_approval_withheld(pending.session, &pending.rows)
                        .is_none()
                })
    }

    /// When what the session has read changed while write `id` waited, the dialog is shown again with the new rows
    /// and the write is not allowed by this press. Returns whether it did.
    fn rows_changed_while_waiting(&mut self, id: u64) -> bool {
        let Some((session, conversation, shown)) = self
            .agent
            .as_ref()
            .and_then(|agent| agent.pending_writes.get(&id))
            .map(|pending| {
                (
                    pending.session,
                    pending.prepared.conversation.clone(),
                    pending.rows.clone(),
                )
            })
        else {
            return false;
        };
        let now = self.write_rows(session, &conversation);
        if now == shown {
            return false;
        }
        if let Some(pending) = self
            .agent
            .as_mut()
            .and_then(|agent| agent.pending_writes.get_mut(&id))
        {
            pending.rows = now;
        }
        if matches!(&self.overlay, Overlay::AgentWrite(write) if write.id == id)
            && let Some(permit) = self.write_permit(id)
        {
            self.overlay = Overlay::AgentWrite(permit);
        }
        self.set_status(
            "what the assistant has read changed; review the updated notice before allowing",
            true,
        );
        true
    }

    pub(super) fn answer_agent_write(&mut self, id: u64, allow: bool) {
        if allow && self.rows_changed_while_waiting(id) {
            return;
        }
        let session_policy = self.session_approval_applies(id);
        if allow && let Some(reason) = self.agent_write_block_reason(id) {
            self.reject_agent_write_before_dispatch(id, reason);
            return;
        }
        if !allow {
            let Some(agent) = self.agent.as_mut() else {
                return;
            };
            if !agent.confirm.cancel(id) {
                return;
            }
            if let Some(pending) = agent.pending_writes.remove(&id) {
                send_tool_response(
                    pending.response,
                    tools::ToolResult::error("cancelled before dispatch; no Teams write was sent"),
                );
            }
            self.overlay = Overlay::None;
            self.set_status("assistant Teams write rejected before dispatch", false);
            self.restore_agent_modal();
            return;
        }
        let Some(can_arm) = self
            .agent
            .as_ref()
            .map(|agent| !session_policy || agent.confirm.can_arm(id))
        else {
            return;
        };
        if session_policy
            && let Overlay::AgentWrite(write) = &mut self.overlay
            && write.id == id
            && write.session_approval_unavailable == can_arm
        {
            write.set_session_approval_unavailable(!can_arm);
            self.set_status(
                "session approval capacity changed; review the updated notice after redraw",
                true,
            );
            return;
        }
        if !self
            .agent
            .as_mut()
            .is_some_and(|agent| agent.confirm.approve(id, session_policy && can_arm))
        {
            return;
        }
        self.overlay = Overlay::None;
        let dispatched = self.dispatch_agent_write(id);
        if dispatched && session_policy && !can_arm {
            self.set_status(
                "session approval capacity is full; this write was approved once only, and future writes will ask again",
                false,
            );
        }
        self.restore_agent_modal();
    }

    fn dispatch_agent_write(&mut self, id: u64) -> bool {
        if let Some(reason) = self.agent_write_block_reason(id) {
            self.reject_agent_write_before_dispatch(id, reason);
            return false;
        }
        let Some(agent) = self.agent.as_mut() else {
            return false;
        };
        let session = agent.pending_writes.get(&id).map(|pending| pending.session);
        let session_ready = session.is_some_and(|session| {
            if session == agent.session {
                agent.ready && !agent.dead
            } else {
                agent
                    .additional_sessions
                    .get(&session)
                    .is_some_and(|state| state.ready && !state.dead)
            }
        });
        if !session_ready || !self.sign_in.is_online() {
            if agent.confirm.cancel(id)
                && let Some(pending) = agent.pending_writes.remove(&id)
            {
                send_tool_response(
                    pending.response,
                    tools::ToolResult::error(
                        "assistant session or Teams sign-in ended before dispatch; no write was sent",
                    ),
                );
            }
            return false;
        }
        if !agent.confirm.dispatch(id) {
            return false;
        }
        let Some(pending) = agent.pending_writes.remove(&id) else {
            return false;
        };
        let action = pending.prepared.action.clone();
        let conversation = pending.prepared.conversation.clone();
        let fingerprints = pending.prepared.fingerprints();
        let response = pending.response;
        let session = pending.session;
        let edited = pending.edited;
        self.active_agent_writes
            .insert((session, id), (conversation.clone(), fingerprints.clone()));
        self.set_status(format!("assistant write dispatched: {action}"), false);
        self.spawn_action(
            move |backend| tools::run_write(pending.prepared, backend),
            move |result| super::Ev::AgentWriteFinished {
                session,
                id,
                action,
                conversation,
                fingerprints,
                result,
                response,
                edited,
            },
        );
        true
    }

    pub(super) fn on_agent_write_finished(&mut self, finished: FinishedAgentWrite) {
        let FinishedAgentWrite {
            session,
            id,
            action,
            conversation,
            fingerprints,
            result,
            response,
            edited,
        } = finished;
        self.active_agent_writes.remove(&(session, id));
        let outcome = match &result {
            Ok(_) => WriteFinish::Succeeded,
            Err(error) if error.delivery_unknown() => WriteFinish::DeliveryUnknown,
            Err(_) => WriteFinish::Failed,
        };
        if outcome == WriteFinish::DeliveryUnknown {
            for fingerprint in fingerprints {
                let key = (conversation.clone(), fingerprint);
                if !self.uncertain_agent_writes.contains(&key)
                    && self.uncertain_agent_writes.len()
                        < crate::agent::confirm::MAX_UNCERTAIN_WRITES
                {
                    self.uncertain_agent_writes.insert(key);
                }
                if self.uncertain_agent_writes.len() >= crate::agent::confirm::MAX_UNCERTAIN_WRITES
                {
                    self.uncertain_agent_writes_saturated = true;
                }
            }
        }
        let current_session = if let Some(agent) = self.agent.as_mut() {
            let exists =
                session == agent.session || agent.additional_sessions.contains_key(&session);
            if exists {
                let _ = agent.confirm.finish(id, outcome);
            }
            exists
        } else {
            false
        };
        let mut tool_result = tools::finish_write(&action, result);
        // The agent is told when what was sent is not what it wrote.
        if let Some(sent) = edited.filter(|_| !tool_result.is_error) {
            tool_result.text.push_str(&format!(
                " The user edited your draft before it was sent. What was sent, as Markdown:\n{sent}"
            ));
            if let Some(object) = tool_result.structured.as_object_mut() {
                object.insert("edited_by_user".into(), serde_json::Value::Bool(true));
                object.insert("sent_markdown".into(), serde_json::Value::String(sent));
            }
        }
        let error = tool_result.is_error;
        let status = if !current_session {
            format!(
                "assistant Teams write result after session replacement: {}",
                tool_result.text
            )
        } else if error {
            format!("assistant Teams write: {}", tool_result.text)
        } else {
            format!("assistant Teams write completed: {action}")
        };
        send_tool_response(response, tool_result);
        self.set_status(status, error);
        self.restore_agent_modal();
    }

    pub(super) fn on_agent_reaction_catalog(
        &mut self,
        session: SessionId,
        name: String,
        arguments: serde_json::Value,
        response: SyncSender<McpResponse>,
        result: Result<Vec<EmojiInfo>, teams_client::Error>,
    ) {
        let offered = match result {
            Ok(offered) => offered,
            Err(error) => {
                send_tool_response(
                    response,
                    tools::ToolResult::error(&format!(
                        "cannot validate reaction before approval: {}",
                        describe_side(&error)
                    )),
                );
                return;
            }
        };
        self.reactions.receive_catalog(offered.clone());
        match self.prepare_agent_write(&name, &arguments, Some(&offered)) {
            Ok(prepared) => self.queue_agent_write(session, prepared, response),
            Err(error) => send_tool_response(response, error),
        }
    }

    pub(super) fn cancel_agent_writes(&mut self, session: SessionId, reason: &str) {
        let Some(agent) = self.agent.as_mut() else {
            return;
        };
        let ids = agent
            .pending_writes
            .iter()
            .filter_map(|(id, pending)| (pending.session == session).then_some(*id))
            .collect::<Vec<_>>();
        let mut cancelled_visible = false;
        for id in ids {
            if !agent.confirm.cancel(id) {
                continue;
            }
            if let Some(pending) = agent.pending_writes.remove(&id) {
                send_tool_response(pending.response, tools::ToolResult::error(reason));
            }
            cancelled_visible |= matches!(
                &self.overlay,
                super::Overlay::AgentWrite(write) if write.id == id
            );
        }
        if cancelled_visible {
            self.overlay = super::Overlay::None;
            self.restore_agent_modal();
        }
        self.drop_agent_write_edit_if_gone();
    }

    pub(super) fn move_agent_write(&mut self, allow: bool) {
        let super::Overlay::AgentWrite(mut write) = self.overlay.clone() else {
            return;
        };
        if write.allow_selected != allow {
            write.layout_stale = true;
        }
        write.select_allow(allow);
        self.overlay = super::Overlay::AgentWrite(write);
    }

    /// A write's Markdown laid out as a Teams message is: emphasis, code and lists drawn, and the backslashes an escaped
    /// character comes with gone. Nothing in it is fetched. Drawing and scrolling both use this, so they agree.
    pub fn write_preview_lines(
        &self,
        write: &WritePermit,
        width: usize,
    ) -> Vec<ratatui::text::Line<'static>> {
        let width = width.max(1);
        if write.payload.is_empty() {
            return crate::render::wrap_line(
                &ratatui::text::Line::from("(No text payload; reaction only.)"),
                width,
            );
        }
        let never = |_: &str| false;
        let ctx = crate::render::Ctx {
            images: self.images.store(),
            mode: crate::imgart::ImgMode::Off,
            spinner: crate::theme::SPINNER[0],
            fetchable: &never,
            keymap: self.keymap,
        };
        // Not stripped of inline-style markers: the preview is the outgoing HTML converted back, and that conversion
        // removes any marker the HTML carried, so the ones here are its own (underline, strike, colour, highlight).
        crate::render::render_write_preview(
            &write.preview,
            write
                .payload_targets_verified
                .then_some(write.preview_targets.as_slice()),
            width,
            &ctx,
        )
    }

    pub fn write_preview_line_count(
        &self,
        write: &WritePermit,
        plan: &crate::agent::permit::WritePlan,
    ) -> usize {
        self.write_preview_lines(write, usize::from(plan.payload_text().width))
            .len()
            .max(1)
    }

    pub(super) fn write_preview_fits(
        &self,
        write: &WritePermit,
        plan: &crate::agent::permit::WritePlan,
    ) -> bool {
        let width = usize::from(plan.payload_text().width);
        self.write_preview_lines(write, width)
            .iter()
            .all(|line| crate::render::line_width(line) <= width)
    }

    pub(super) fn scroll_agent_write(&mut self, delta: isize) {
        let super::Overlay::AgentWrite(mut write) = self.overlay.clone() else {
            return;
        };
        let area = self.view.screen;
        let plan = crate::agent::permit::write_plan(area, &write);
        let total = self.write_preview_line_count(&write, &plan);
        let max = plan.payload_scroll_limit(total);
        let scroll = ((write.scroll as isize).saturating_add(delta))
            .clamp(0, max as isize)
            .min(u16::MAX as isize) as u16;
        if scroll != write.scroll {
            write.layout_stale = true;
            write.scroll = scroll;
        }
        self.overlay = super::Overlay::AgentWrite(write);
    }

    pub(super) fn confirm_agent_write(&mut self, write: WritePermit, allow: bool) {
        if allow {
            if !write.payload_targets_verified {
                self.overlay = super::Overlay::AgentWrite(write);
                self.set_status(
                    "could not verify outgoing link targets in this Teams payload; reject this write",
                    true,
                );
                return;
            }
            if matches!(
                &self.overlay,
                super::Overlay::AgentWrite(current) if current.layout_stale
            ) {
                self.set_status(
                    "Teams write preview changed; wait for it to redraw before allowing",
                    true,
                );
                return;
            }
            let plan = crate::agent::permit::write_plan(self.view.screen, &write);
            let labels_fit = crate::agent::permit::labels_fit(&plan, &write);
            let text_viewport = plan.payload_text();
            let preview_is_reviewable = plan.allow.width >= 10
                && plan.reject.width >= 10
                && plan.payload_label.height > 0
                && text_viewport.width >= 16
                && plan.payload.height > 0
                && labels_fit
                && self.write_preview_fits(&write, &plan);
            if !preview_is_reviewable {
                self.overlay = super::Overlay::AgentWrite(write);
                self.set_status(
                    "terminal is too small to review this Teams write; resize to allow it or reject with Esc",
                    true,
                );
                return;
            }
            let total = self.write_preview_line_count(&write, &plan);
            if !write.preview_coverage_complete(&plan, total) {
                self.overlay = super::Overlay::AgentWrite(write);
                self.set_status(
                    "review every row of the Teams write preview before allowing it",
                    true,
                );
                return;
            }
            if write.since.elapsed() < super::post::POST_CONFIRM_GAP {
                let mut write = write;
                write.since = Instant::now();
                self.overlay = super::Overlay::AgentWrite(write);
                return;
            }
        }
        self.answer_agent_write(write.id, allow);
    }

    /// The dialog for write `id`, if it is waiting to be allowed.
    pub(super) fn write_permit(&self, id: u64) -> Option<WritePermit> {
        let agent = self.agent.as_ref()?;
        let pending = agent.pending_writes.get(&id)?;
        (agent.confirm.state(id) == Some(WriteState::AwaitingApproval)).then(|| {
            let session_policy = self.session_approval_applies(id);
            let permit = WritePermit::new(id, &pending.prepared, session_policy)
                .with_session_approval_unavailable(session_policy && !agent.confirm.can_arm(id));
            let withheld = self.session_approval_withheld(pending.session, &pending.rows);
            let session_mode = self.assistant_confirm == crate::settings::AssistantConfirm::Session;
            with_notices(
                permit,
                session_mode.then_some(withheld).flatten(),
                &pending.rows,
            )
        })
    }

    /// How many drafts the assistant made while watching that wait for the person to ask to see them.
    pub fn parked_drafts(&self) -> usize {
        self.agent.as_ref().map_or(0, |agent| {
            agent
                .pending_writes
                .iter()
                .filter(|(id, pending)| {
                    pending.parked
                        && agent.confirm.state(**id) == Some(WriteState::AwaitingApproval)
                })
                .count()
        })
    }

    /// `:agent drafts`: open the oldest draft that waits, as the dialog it would have been.
    pub(super) fn review_parked_draft(&mut self) {
        if self.overlay != Overlay::None || self.write_edit.is_some() {
            self.set_status("close this first, then ask for the draft again", true);
            return;
        }
        let oldest = self.agent.as_ref().and_then(|agent| {
            agent
                .pending_writes
                .iter()
                .filter(|(id, pending)| {
                    pending.parked
                        && agent.confirm.state(**id) == Some(WriteState::AwaitingApproval)
                })
                .map(|(id, _)| *id)
                .min()
        });
        let Some(id) = oldest else {
            self.set_status("the assistant has no draft waiting", false);
            return;
        };
        if let Some(pending) = self
            .agent
            .as_mut()
            .and_then(|agent| agent.pending_writes.get_mut(&id))
        {
            pending.parked = false;
        }
        match self.write_permit(id) {
            Some(permit) => self.overlay = Overlay::AgentWrite(permit),
            None => self.set_status("that draft is no longer waiting", true),
        }
    }

    pub(super) fn restore_agent_modal(&mut self) {
        // A draft is being edited: the dialog comes back when that is done.
        if self.write_edit.is_some() {
            return;
        }
        let waiting_write = self.agent.as_ref().and_then(|agent| {
            agent
                .pending_writes
                .iter()
                .filter(|(_, pending)| !pending.parked)
                .find_map(|(id, _)| self.write_permit(*id))
        });
        if let Some(write) = waiting_write {
            self.overlay = super::Overlay::AgentWrite(write);
            return;
        }
        if let Some(permission) = self
            .agent
            .as_ref()
            .and_then(|agent| agent.permissions.front())
            .cloned()
        {
            self.overlay = super::Overlay::AgentPermission(permission);
        } else {
            self.overlay = super::Overlay::None;
        }
    }
}

fn mention_details(details: &mut Vec<String>, mentions: &[OutMention], ambiguous: &[String]) {
    if mentions.is_empty() {
        details.push("Resolved mentions: none".to_owned());
    } else {
        details.push(format!(
            "Resolved mentions: {}",
            mentions
                .iter()
                .map(|mention| format!("@{} ({})", mention.name, mention.user_id))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for name in ambiguous {
        details.push(format!("Ambiguous mention left as text: @{name}"));
    }
}

fn bounded_preview(message: &Msg) -> String {
    teams_client::preview_text(&message.body, message.html)
        .chars()
        .take(120)
        .collect()
}
