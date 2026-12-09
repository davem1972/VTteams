//! Bounded, cleaned transcript state for one assistant session.

use super::{
    SessionUpdate,
    link::{PromptStop, ToolStatus},
};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

/// Maximum retained assistant transcript rows for this session.
pub const MAX_ROWS: usize = 2_000;
/// Maximum retained cleaned transcript text for this session.
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
/// Maximum retained turn timestamps, matching the saved-session format's turn cap.
pub const MAX_TURN_TIMES: usize = 10_000;
/// Longest remote stream identifier retained as a map key.
const MAX_STREAM_ID_BYTES: usize = 256;
/// Maximum raw tool-title bytes sanitized before its short display form is made.
const MAX_TOOL_TITLE_INPUT_BYTES: usize = 1024;

/// The speaker or stream kind of a transcript row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowKind {
    /// A local prompt submitted to the assistant.
    User,
    /// Text returned by the assistant.
    Assistant,
    /// A thought stream returned by the assistant.
    Thought,
    /// A tool call the assistant made; the text is what it calls it.
    Tool,
}

/// One row in the local assistant transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The host-assigned turn this row belongs to.
    pub turn: u64,
    /// The row's speaker or stream kind.
    pub kind: RowKind,
    /// Cleaned text, accumulated across chunks.
    pub text: String,
    /// How far a tool call has got; always `None` for other rows.
    pub status: Option<ToolStatus>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct StreamKey {
    kind: RowKind,
    message_id: Option<String>,
}

/// A single session's bounded, cleaned transcript and active streaming turn.
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    rows: Vec<Row>,
    total_bytes: usize,
    next_turn: u64,
    active_turn: Option<u64>,
    identified_streams: HashMap<StreamKey, usize>,
    open_unnamed_streams: HashMap<RowKind, usize>,
    /// A loaded session's history is arriving; see [`Transcript::replay`].
    replaying: bool,
    /// The last replayed update was part of a user message, so the next user chunk continues it.
    in_user_message: bool,
    /// When each turn began, by turn number. A turn of a loaded session has none until [`Transcript::finish_replay`]
    /// gives it the time saved with the session: the agent's replay carries no times.
    turn_times: HashMap<u64, DateTime<Utc>>,
    /// Times saved for the turns of the session being loaded, to be given to them once the replay is whole.
    saved_turn_times: Vec<Option<DateTime<Utc>>>,
    /// When the agent says the session was last used. A turn of a loaded session that nothing else dates is taken to have
    /// been then (a conversation from before times were kept, or one whose times were lost).
    last_updated: Option<DateTime<Utc>>,
    /// When the agent began to answer each turn, by turn number, for the turns seen live.
    reply_times: HashMap<u64, DateTime<Utc>>,
}

impl Transcript {
    /// Start taking the history of a session loaded from the agent. It rebuilds the rows that live updates would have
    /// made: each user message opens a turn, and what the agent said and did follows it.
    pub fn begin_replay(&mut self) {
        self.replaying = true;
        self.in_user_message = false;
        self.active_turn = None;
    }

    /// Take one replayed update. A turn ends where the next user message begins, because a replay carries no stop
    /// reasons.
    pub fn replay(&mut self, update: SessionUpdate) {
        if !self.replaying {
            return;
        }
        match update {
            SessionUpdate::SessionUpdated { at } => self.last_updated = Some(at),
            SessionUpdate::UserMessageChunk { text, .. } => {
                if self.in_user_message
                    && self
                        .rows
                        .last()
                        .is_some_and(|row| row.kind == RowKind::User)
                {
                    self.append_replayed_user_chunk(&text);
                } else {
                    self.begin_turn(&text);
                }
                self.in_user_message = true;
            }
            other => {
                // The user message is whole once something else follows it, so what vtteams put in front of it goes
                // now: the agent answers the load some time after the replay, and the tab is on screen meanwhile.
                if self.in_user_message {
                    self.strip_briefings();
                }
                self.in_user_message = false;
                self.append(other);
            }
        }
    }

    /// The history is complete. What vtteams put at the start of a prompt is taken out of the rows it came back in, and
    /// no turn is left open.
    pub fn finish_replay(&mut self) {
        self.replaying = false;
        self.in_user_message = false;
        self.strip_briefings();
        self.finish_turn(PromptStop::EndTurn);
        for (index, saved) in std::mem::take(&mut self.saved_turn_times)
            .into_iter()
            .enumerate()
        {
            let turn = index as u64 + 1;
            if let (Some(at), true) = (
                saved,
                turn <= self.next_turn && turn <= MAX_TURN_TIMES as u64,
            ) {
                self.turn_times.entry(turn).or_insert(at);
            }
        }
        self.date_the_undated_turns();
    }

    /// Take the briefing out of every user row that still starts with one (see `briefing::strip`).
    fn strip_briefings(&mut self) {
        for row in &mut self.rows {
            if row.kind != RowKind::User {
                continue;
            }
            let shown = super::briefing::strip(&row.text);
            if shown.len() != row.text.len() {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(row.text.len() - shown.len());
                row.text = shown.to_owned();
            }
        }
    }

    /// Give every turn that has no time one, from the ones that have. Turns happened in order, so an undated turn is no
    /// later than the next dated one (it is put at that time, so it stays before it) and a run of them at the end is
    /// at the time the agent says the session was last used, or at the last dated turn's if it does not say. With
    /// no dated turn at all they are all at the time the agent gives, if it does.
    fn date_the_undated_turns(&mut self) {
        let turns = self.next_turn.min(MAX_TURN_TIMES as u64);
        let mut next: Option<DateTime<Utc>> = None;
        for turn in (1..=turns).rev() {
            match self.turn_times.get(&turn).copied() {
                Some(at) => next = Some(at),
                None => {
                    if let Some(at) = next {
                        self.turn_times.insert(turn, at);
                    }
                }
            }
        }
        let mut previous: Option<DateTime<Utc>> = None;
        for turn in 1..=turns {
            match self.turn_times.get(&turn).copied() {
                Some(at) => previous = Some(at),
                None => {
                    if let Some(at) = self.last_updated.or(previous) {
                        self.turn_times.insert(turn, at);
                    }
                }
            }
        }
    }

    /// The newest row of the turn in progress, or `None` when there is no turn running or it has said nothing yet.
    pub fn newest_row_of_turn(&self) -> Option<&Row> {
        let turn = self.active_turn?;
        self.rows.last().filter(|row| row.turn == turn)
    }

    /// Retained rows, oldest first.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// When turn `turn` began, if known.
    pub fn turn_time(&self, turn: u64) -> Option<DateTime<Utc>> {
        self.turn_times.get(&turn).copied()
    }

    /// When the agent began to answer turn `turn`, if this run saw it.
    pub fn reply_time(&self, turn: u64) -> Option<DateTime<Utc>> {
        self.reply_times.get(&turn).copied()
    }

    /// When each turn began, from the first turn on (`None` where it is not known): what is saved with the session so
    /// that a later run can put the turns among the chat's messages again.
    pub fn turn_times(&self) -> Vec<Option<DateTime<Utc>>> {
        // A session not loaded yet (or being loaded) still holds the times it was given, so saving it does not lose them.
        let turns = self
            .next_turn
            .max(self.saved_turn_times.len() as u64)
            .min(MAX_TURN_TIMES as u64);
        (1..=turns)
            .map(|turn| {
                self.turn_time(turn).or_else(|| {
                    self.saved_turn_times
                        .get(usize::try_from(turn - 1).ok()?)
                        .copied()
                        .flatten()
                })
            })
            .collect()
    }

    /// Times saved for the turns of a session about to be loaded (the first is turn 1). They are applied when the replay
    /// has made the turns, and only to a turn that has no time yet.
    pub fn expect_turn_times(&mut self, mut saved: Vec<Option<DateTime<Utc>>>) {
        saved.truncate(MAX_TURN_TIMES);
        self.saved_turn_times = saved;
    }

    /// Add a local prompt after its outbound request has been accepted.
    pub fn begin_turn(&mut self, prompt: &str) -> u64 {
        self.next_turn = self.next_turn.saturating_add(1);
        let turn = self.next_turn;
        if !self.replaying && turn <= MAX_TURN_TIMES as u64 {
            self.turn_times.insert(turn, Utc::now());
        }
        self.active_turn = Some(turn);
        self.identified_streams.clear();
        self.open_unnamed_streams.clear();
        let text = self
            .fit_text(clean_text_limited(prompt))
            .unwrap_or_default();
        self.push_row(Row {
            turn,
            kind: RowKind::User,
            text,
            status: None,
        });
        turn
    }

    /// Show a tool call, or bring the row of one already shown up to date. A call is one row for its whole life, so a
    /// long turn reads as a short list of what the agent did and how each step went.
    fn apply_tool(
        &mut self,
        turn: u64,
        id: String,
        title: Option<String>,
        status: Option<ToolStatus>,
    ) {
        let key = if id.len() <= MAX_STREAM_ID_BYTES {
            Some(StreamKey {
                kind: RowKind::Tool,
                message_id: Some(id),
            })
        } else {
            None
        };
        let title = title
            .map(|title| one_line(&title))
            .filter(|title| !title.is_empty());
        if let Some(key) = key.as_ref()
            && let Some(&index) = self.identified_streams.get(key)
            && let Some(row) = self.rows.get_mut(index)
        {
            if let Some(title) = title {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(row.text.len())
                    .saturating_add(title.len());
                row.text = title;
            }
            if status.is_some() {
                row.status = status;
            }
            return;
        }
        let text = title.unwrap_or_else(|| "tool call".to_owned());
        let index = self.rows.len();
        self.push_row(Row {
            turn,
            kind: RowKind::Tool,
            text,
            status,
        });
        if index < self.rows.len()
            && let Some(key) = key
        {
            self.identified_streams.insert(key, index);
        }
    }

    /// Add one assistant or thought chunk to the current turn, joining identified chunks by id and consecutive
    /// ID-less chunks by kind.
    pub fn append(&mut self, update: SessionUpdate) {
        let Some(turn) = self.active_turn else {
            return;
        };
        let (kind, message_id, text) = match update {
            SessionUpdate::AgentMessageChunk { message_id, text } => {
                (RowKind::Assistant, message_id, text)
            }
            SessionUpdate::AgentThoughtChunk { message_id, text } => {
                (RowKind::Thought, message_id, text)
            }
            SessionUpdate::ToolCall {
                id, title, status, ..
            } => {
                self.apply_tool(turn, id, title, status);
                return;
            }
            // Only a replay carries these, and `replay` handles them before they get here.
            SessionUpdate::UserMessageChunk { .. } | SessionUpdate::SessionUpdated { .. } => return,
        };
        let Some(text) = self.fit_text(clean_text_limited(&text)) else {
            return;
        };
        if message_id.is_some() {
            self.open_unnamed_streams.remove(&kind);
        }
        let track_stream = message_id
            .as_ref()
            .is_none_or(|message_id| message_id.len() <= MAX_STREAM_ID_BYTES);
        let index = if !track_stream {
            None
        } else if let Some(message_id) = message_id.as_ref() {
            let key = StreamKey {
                kind,
                message_id: Some(message_id.clone()),
            };
            self.identified_streams.get(&key).copied()
        } else {
            self.open_unnamed_streams.get(&kind).copied()
        };
        if let Some(index) = index {
            if let Some(row) = self.rows.get_mut(index) {
                row.text.push_str(&text);
                self.total_bytes = self.total_bytes.saturating_add(text.len());
                return;
            }
            self.identified_streams
                .retain(|_, row_index| *row_index != index);
            self.open_unnamed_streams
                .retain(|_, row_index| *row_index != index);
        }
        let index = self.rows.len();
        self.push_row(Row {
            turn,
            kind,
            text,
            status: None,
        });
        if index < self.rows.len() && track_stream {
            match message_id {
                Some(message_id) => {
                    self.identified_streams.insert(
                        StreamKey {
                            kind,
                            message_id: Some(message_id),
                        },
                        index,
                    );
                }
                None => {
                    self.open_unnamed_streams.insert(kind, index);
                }
            }
        }
    }

    /// Mark the current turn complete and stop grouping any later chunks with it.
    pub fn finish_turn(&mut self, _stop: PromptStop) {
        self.active_turn = None;
        self.identified_streams.clear();
        self.open_unnamed_streams.clear();
    }

    fn push_row(&mut self, row: Row) {
        if row.kind == RowKind::Assistant && !self.replaying && row.turn <= MAX_TURN_TIMES as u64 {
            self.reply_times.entry(row.turn).or_insert_with(Utc::now);
        }
        self.total_bytes = self.total_bytes.saturating_add(row.text.len());
        self.rows.push(row);
        self.trim();
    }

    fn fit_text(&mut self, text: String) -> Option<String> {
        if text.is_empty() {
            return None;
        }
        self.trim_for(1, text.len());
        let available = MAX_TEXT_BYTES.saturating_sub(self.total_bytes);
        let end = floor_char_boundary(&text, available);
        if end == 0 {
            return None;
        }
        Some(text[..end].to_string())
    }

    fn trim(&mut self) {
        self.trim_for(0, 0);
    }

    fn trim_for(&mut self, extra_rows: usize, extra_bytes: usize) {
        self.trim_for_protected(extra_rows, extra_bytes, None);
    }

    fn append_replayed_user_chunk(&mut self, text: &str) {
        let Some(turn) = self.active_turn else {
            return;
        };
        let mut more = clean_text_limited(text);
        if more.is_empty() {
            return;
        }
        self.trim_for_protected(0, more.len(), Some(turn));
        let Some(index) = self
            .rows
            .iter()
            .rposition(|row| row.kind == RowKind::User && row.turn == turn)
        else {
            return;
        };
        let available = MAX_TEXT_BYTES.saturating_sub(self.total_bytes);
        let end = floor_char_boundary(&more, available);
        if end == 0 {
            return;
        }
        more.truncate(end);
        self.rows[index].text.push_str(&more);
        self.total_bytes = self.total_bytes.saturating_add(more.len());
    }

    fn trim_for_protected(
        &mut self,
        extra_rows: usize,
        extra_bytes: usize,
        protected_turn: Option<u64>,
    ) {
        while self.rows.len().saturating_add(extra_rows) > MAX_ROWS
            || self.total_bytes.saturating_add(extra_bytes) > MAX_TEXT_BYTES
        {
            let Some(index) = self
                .rows
                .iter()
                .position(|row| row.kind != RowKind::User && Some(row.turn) != protected_turn)
                .or_else(|| {
                    self.rows
                        .iter()
                        .position(|row| Some(row.turn) != protected_turn)
                })
            else {
                break;
            };
            let removed = self.rows.remove(index);
            self.total_bytes = self.total_bytes.saturating_sub(removed.text.len());
            self.identified_streams
                .retain(|_, row_index| *row_index != index);
            self.open_unnamed_streams
                .retain(|_, row_index| *row_index != index);
            for row_index in self
                .identified_streams
                .values_mut()
                .chain(self.open_unnamed_streams.values_mut())
            {
                if *row_index > index {
                    *row_index -= 1;
                }
            }
        }
    }
}

/// A tool call's title as one short line: the agent writes it, and it may hold anything.
fn one_line(text: &str) -> String {
    let input_end = floor_char_boundary(text, MAX_TOOL_TITLE_INPUT_BYTES);
    let cleaned = clean_text(&text[..input_end]).replace('\n', " ");
    let cleaned = cleaned.trim();
    let end = cleaned
        .char_indices()
        .nth(160)
        .map_or(cleaned.len(), |(index, _)| index);
    cleaned[..end].to_owned()
}

fn clean_text(text: &str) -> String {
    // `clean` drops line separators. Map them to newlines first so a break in assistant text stays a break.
    let breaks = text.replace(['\u{2028}', '\u{2029}'], "\n");
    teams_client::clean(&breaks).replace('\t', "    ")
}

fn clean_text_limited(text: &str) -> String {
    let input_end = floor_char_boundary(text, MAX_TEXT_BYTES);
    let cleaned = clean_text(&text[..input_end]);
    let output_end = floor_char_boundary(&cleaned, MAX_TEXT_BYTES);
    cleaned[..output_end].to_owned()
}

fn floor_char_boundary(text: &str, limit: usize) -> usize {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_group_by_turn_and_kind_without_merging_thoughts() {
        let mut transcript = Transcript::default();
        let first = transcript.begin_turn("hello");
        transcript.append(SessionUpdate::AgentMessageChunk {
            message_id: None,
            text: "one".into(),
        });
        transcript.append(SessionUpdate::AgentThoughtChunk {
            message_id: None,
            text: "thinking".into(),
        });
        transcript.append(SessionUpdate::AgentMessageChunk {
            message_id: None,
            text: " two".into(),
        });
        assert_eq!(
            transcript.rows(),
            [
                Row {
                    turn: first,
                    kind: RowKind::User,
                    text: "hello".into(),
                    status: None,
                },
                Row {
                    turn: first,
                    kind: RowKind::Assistant,
                    text: "one two".into(),
                    status: None,
                },
                Row {
                    turn: first,
                    kind: RowKind::Thought,
                    text: "thinking".into(),
                    status: None,
                }
            ]
        );
        transcript.finish_turn(PromptStop::EndTurn);
        let second = transcript.begin_turn("again");
        transcript.append(SessionUpdate::AgentMessageChunk {
            message_id: None,
            text: "new turn".into(),
        });
        assert_ne!(first, second);
        assert_eq!(transcript.rows().last().map(|row| row.turn), Some(second));
    }

    #[test]
    fn identified_streams_join_only_the_same_kind_and_message_id() {
        let mut transcript = Transcript::default();
        transcript.begin_turn("prompt");
        for (kind, text) in [
            (RowKind::Assistant, "a"),
            (RowKind::Thought, "t"),
            (RowKind::Assistant, "b"),
        ] {
            let update = match kind {
                RowKind::Assistant => SessionUpdate::AgentMessageChunk {
                    message_id: Some("opaque".into()),
                    text: text.into(),
                },
                RowKind::Thought => SessionUpdate::AgentThoughtChunk {
                    message_id: Some("opaque".into()),
                    text: text.into(),
                },
                RowKind::User | RowKind::Tool => unreachable!(),
            };
            transcript.append(update);
        }
        assert_eq!(transcript.rows()[1].text, "ab");
        assert_eq!(transcript.rows()[2].text, "t");
    }

    fn tool(id: &str, title: Option<&str>, status: Option<ToolStatus>) -> SessionUpdate {
        SessionUpdate::ToolCall {
            id: id.into(),
            title: title.map(str::to_owned),
            status,
            kind: None,
            announced: true,
        }
    }

    #[test]
    fn a_turn_remembers_when_it_began_and_a_loaded_session_gets_its_saved_times() {
        let mut live = Transcript::default();
        let before = Utc::now();
        live.begin_turn("one");
        live.finish_turn(PromptStop::EndTurn);
        live.begin_turn("two");
        let times = live.turn_times();
        assert_eq!(times.len(), 2);
        assert!(times.iter().all(|t| t.is_some_and(|t| t >= before)));

        // The next run: the agent replays the turns without times, and the saved ones are given back.
        let mut loaded = Transcript::default();
        loaded.expect_turn_times(vec![times[0], None, times[1]]);
        loaded.begin_replay();
        loaded.replay(user("one"));
        loaded.replay(said("a"));
        loaded.replay(user("two"));
        assert_eq!(loaded.turn_time(1), None, "not before the replay is whole");
        loaded.finish_replay();
        assert_eq!(loaded.turn_time(1), times[0]);
        assert_eq!(
            loaded.turn_time(2),
            times[0],
            "an undated turn takes its dated neighbour's time"
        );
        assert_eq!(
            loaded.turn_time(3),
            None,
            "a saved time for a turn the replay did not make is dropped"
        );
        assert_eq!(loaded.turn_times(), vec![times[0], times[0]]);
    }
    #[test]
    fn turns_nothing_else_dates_are_taken_to_be_when_the_agent_says_the_session_was_last_used() {
        let at = |text: &str| {
            DateTime::parse_from_rfc3339(text)
                .unwrap()
                .with_timezone(&Utc)
        };
        let (kept, last) = (at("2026-11-30T10:00:00Z"), at("2026-11-30T15:30:00Z"));
        let mut loaded = Transcript::default();
        // Turn 1 has a saved time; turns 2 and 3 come from a conversation that predates the saving of times.
        loaded.expect_turn_times(vec![Some(kept)]);
        loaded.begin_replay();
        loaded.replay(SessionUpdate::SessionUpdated { at: last });
        for text in ["one", "two", "three"] {
            loaded.replay(user(text));
            loaded.replay(said("a"));
        }
        loaded.finish_replay();
        assert_eq!(loaded.turn_time(1), Some(kept), "a saved time wins");
        assert_eq!(
            loaded.turn_time(2),
            Some(last),
            "undated turns after the last dated one"
        );
        assert_eq!(loaded.turn_time(3), Some(last));
        // The assumed times are saved like any other, so they stop moving.
        assert_eq!(
            loaded.turn_times(),
            vec![Some(kept), Some(last), Some(last)]
        );
        // Undated turns before a dated one are put before it, whatever the agent says about the session: a conversation
        // continued today does not have its older turns moved to today.
        let (early, today) = (at("2026-11-30T09:00:00Z"), at("2026-12-01T11:00:00Z"));
        let mut mixed = Transcript::default();
        mixed.expect_turn_times(vec![None, None, Some(early), None, Some(today)]);
        mixed.begin_replay();
        mixed.replay(SessionUpdate::SessionUpdated { at: today });
        for text in ["a", "b", "c", "d", "e", "f"] {
            mixed.replay(user(text));
            mixed.replay(said("x"));
        }
        mixed.finish_replay();
        assert_eq!(
            mixed.turn_times(),
            vec![
                Some(early),
                Some(early),
                Some(early),
                Some(today),
                Some(today),
                Some(today)
            ],
            "the first two take the first dated turn's time, the fourth the next dated one's, the sixth the session's"
        );
        // A live agent's update does not become a row or date a turn that has a time.
        let mut live = Transcript::default();
        live.begin_turn("hi");
        let before = live.turn_times();
        live.append(SessionUpdate::SessionUpdated { at: last });
        assert_eq!(live.rows().len(), 1);
        assert_eq!(live.turn_times(), before);
    }

    #[test]
    fn a_tool_call_is_one_row_that_is_updated_in_place() {
        let mut transcript = Transcript::default();
        transcript.begin_turn("prompt");
        transcript.append(tool("t1", Some("Read chats"), Some(ToolStatus::Pending)));
        transcript.append(SessionUpdate::AgentMessageChunk {
            message_id: None,
            text: "thinking aloud".into(),
        });
        transcript.append(tool("t2", Some("Search"), Some(ToolStatus::InProgress)));
        // A status-only update keeps the title; a title-only update keeps the status.
        transcript.append(tool("t1", None, Some(ToolStatus::Completed)));
        transcript.append(tool("t2", Some("Search for builds"), None));
        let tools = transcript
            .rows()
            .iter()
            .filter(|row| row.kind == RowKind::Tool)
            .map(|row| (row.text.as_str(), row.status))
            .collect::<Vec<_>>();
        assert_eq!(
            tools,
            [
                ("Read chats", Some(ToolStatus::Completed)),
                ("Search for builds", Some(ToolStatus::InProgress)),
            ]
        );
        assert_eq!(transcript.rows().len(), 4, "prompt, two tools, one message");
    }

    fn user(text: &str) -> SessionUpdate {
        SessionUpdate::UserMessageChunk {
            message_id: None,
            text: text.into(),
        }
    }

    fn said(text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk {
            message_id: Some("m".into()),
            text: text.into(),
        }
    }

    #[test]
    fn a_replayed_history_rebuilds_the_turns_in_order_without_the_briefing() {
        let briefing =
            crate::agent::briefing::briefing(&crate::agent::SessionKind::Main, "", false);
        let mut transcript = Transcript::default();
        transcript.begin_replay();
        for update in [
            user(&format!("{briefing}first question")),
            tool("t1", Some("Read chats"), Some(ToolStatus::Completed)),
            said("first answer"),
            user("second question"),
            said("second answer"),
        ] {
            transcript.replay(update);
        }
        transcript.finish_replay();
        let rows = transcript
            .rows()
            .iter()
            .map(|row| (row.kind, row.turn, row.text.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                (RowKind::User, 1, "first question"),
                (RowKind::Tool, 1, "Read chats"),
                (RowKind::Assistant, 1, "first answer"),
                (RowKind::User, 2, "second question"),
                (RowKind::Assistant, 2, "second answer"),
            ]
        );
        // The turn is closed: a late update after the replay adds nothing, and a live prompt starts a fresh turn.
        transcript.append(said("stray"));
        assert_eq!(transcript.rows().len(), 5);
        assert_eq!(transcript.begin_turn("live"), 3);
    }

    #[test]
    fn the_briefing_is_gone_as_soon_as_the_user_message_is_complete_not_when_the_load_ends() {
        let briefing =
            crate::agent::briefing::briefing(&crate::agent::SessionKind::Main, "", false);
        let mut transcript = Transcript::default();
        transcript.begin_replay();
        transcript.replay(user(&format!("{briefing}the question")));
        transcript.replay(tool("t1", Some("Read chats"), Some(ToolStatus::Completed)));
        // No `finish_replay` yet: the agent has not answered the load, and the rows are already on screen.
        assert_eq!(transcript.rows()[0].text, "the question");
        transcript.replay(said("answer"));
        assert!(
            transcript
                .rows()
                .iter()
                .all(|row| !row.text.contains("vtteams-briefing"))
        );
    }

    #[test]
    fn a_user_message_that_arrives_in_pieces_is_one_row() {
        let briefing =
            crate::agent::briefing::briefing(&crate::agent::SessionKind::Main, "", false);
        let mut transcript = Transcript::default();
        transcript.begin_replay();
        // The briefing itself can be split across chunks; it is only taken out once the message is whole.
        let whole = format!("{briefing}the question");
        let (head, tail) = whole.split_at(20);
        transcript.replay(user(head));
        transcript.replay(user(tail));
        transcript.replay(said("answer"));
        transcript.finish_replay();
        assert_eq!(transcript.rows()[0].text, "the question");
        assert_eq!(transcript.rows().len(), 2);
    }

    #[test]
    fn replayed_user_chunks_cannot_exceed_the_transcript_text_budget() {
        let large = "x".repeat(MAX_TEXT_BYTES + 64);
        let mut transcript = Transcript::default();
        transcript.begin_replay();
        transcript.replay(user(&large));
        transcript.replay(user(&large));
        transcript.finish_replay();
        assert!(transcript.total_bytes <= MAX_TEXT_BYTES);
        assert!(
            transcript
                .rows()
                .iter()
                .map(|row| row.text.len())
                .sum::<usize>()
                <= MAX_TEXT_BYTES
        );
        assert_eq!(transcript.rows().len(), 1);
        assert_eq!(transcript.rows()[0].text.len(), MAX_TEXT_BYTES);
    }

    #[test]
    fn replay_and_live_turn_timestamps_are_bounded() {
        let at = Utc::now();
        let mut replayed = Transcript::default();
        replayed.begin_replay();
        replayed.replay(SessionUpdate::SessionUpdated { at });
        for _ in 0..MAX_TURN_TIMES + 16 {
            replayed.replay(user("prompt"));
            replayed.replay(said("answer"));
        }
        replayed.finish_replay();
        assert!(replayed.turn_times.len() <= MAX_TURN_TIMES);
        assert!(replayed.turn_times().len() <= MAX_TURN_TIMES);
        assert!(replayed.rows().len() <= MAX_ROWS);
        assert!(replayed.total_bytes <= MAX_TEXT_BYTES);

        let mut live = Transcript::default();
        for _ in 0..MAX_TURN_TIMES + 16 {
            live.begin_turn("prompt");
            live.append(said("answer"));
            live.finish_turn(PromptStop::EndTurn);
        }
        assert!(live.turn_times.len() <= MAX_TURN_TIMES);
        assert!(live.reply_times.len() <= MAX_TURN_TIMES);
        assert!(live.turn_times().len() <= MAX_TURN_TIMES);
    }

    #[test]
    fn nothing_is_replayed_into_a_transcript_that_is_not_loading() {
        let mut transcript = Transcript::default();
        transcript.replay(user("hello"));
        transcript.replay(said("hi"));
        assert!(transcript.rows().is_empty());
    }

    #[test]
    fn a_tool_title_is_one_cleaned_short_line() {
        let mut transcript = Transcript::default();
        transcript.begin_turn("prompt");
        transcript.append(tool(
            "t",
            Some("line one\nline two\u{1b}[31m \u{202e}"),
            None,
        ));
        let text = &transcript.rows()[1].text;
        assert!(!text.contains('\n') && !text.contains('\u{1b}'), "{text:?}");
        transcript.append(tool("long", Some(&"x".repeat(1000)), None));
        assert_eq!(transcript.rows()[2].text.chars().count(), 160);
        transcript.append(tool("blank", Some("   "), None));
        assert_eq!(transcript.rows()[3].text, "tool call");
    }

    #[test]
    fn oversized_stream_identifiers_are_not_retained_as_map_keys() {
        let mut transcript = Transcript::default();
        transcript.begin_turn("prompt");
        let id = "i".repeat(MAX_STREAM_ID_BYTES + 1);
        for text in ["first", "second"] {
            transcript.append(SessionUpdate::AgentMessageChunk {
                message_id: Some(id.clone()),
                text: text.into(),
            });
        }
        transcript.append(tool(&id, Some("first tool"), None));
        transcript.append(tool(&id, Some("second tool"), None));

        assert!(transcript.identified_streams.is_empty());
        assert!(transcript.rows().len() <= MAX_ROWS);
        assert!(transcript.total_bytes <= MAX_TEXT_BYTES);
    }

    #[test]
    fn a_tool_update_after_the_turn_ended_adds_nothing() {
        let mut transcript = Transcript::default();
        transcript.begin_turn("prompt");
        transcript.append(tool("t", Some("Read"), Some(ToolStatus::InProgress)));
        transcript.finish_turn(PromptStop::EndTurn);
        transcript.append(tool("t", None, Some(ToolStatus::Completed)));
        transcript.append(tool("other", Some("Late"), None));
        assert_eq!(transcript.rows().len(), 2);
        assert_eq!(transcript.rows()[1].status, Some(ToolStatus::InProgress));
    }

    #[test]
    fn an_idless_stream_reopens_after_an_identified_message_of_the_same_kind() {
        let mut transcript = Transcript::default();
        transcript.begin_turn("prompt");
        for (message_id, text) in [
            (None, "first"),
            (Some("id"), "identified"),
            (None, "second"),
            (None, " continuation"),
        ] {
            transcript.append(SessionUpdate::AgentMessageChunk {
                message_id: message_id.map(str::to_owned),
                text: text.into(),
            });
        }
        assert_eq!(
            transcript
                .rows()
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            ["prompt", "first", "identified", "second continuation"]
        );
    }

    #[test]
    fn transcript_text_is_cleaned_before_storage() {
        let mut transcript = Transcript::default();
        transcript.begin_turn("hello\u{1b}[31m\tworld\u{202e}\u{2028}next");
        assert_eq!(transcript.rows()[0].text, "hello[31m    world\nnext");
    }

    #[test]
    fn row_and_text_limits_are_enforced() {
        let mut transcript = Transcript::default();
        transcript.begin_turn("prompt");
        for _ in 0..MAX_ROWS + 4 {
            transcript.append(SessionUpdate::AgentMessageChunk {
                message_id: None,
                text: "x".into(),
            });
            transcript.finish_turn(PromptStop::EndTurn);
            transcript.begin_turn("p");
        }
        assert!(transcript.rows().len() <= MAX_ROWS);

        let mut transcript = Transcript::default();
        transcript.begin_turn("p");
        transcript.append(SessionUpdate::AgentMessageChunk {
            message_id: None,
            text: "x".repeat(MAX_TEXT_BYTES + 64),
        });
        assert!(
            transcript
                .rows()
                .iter()
                .map(|row| row.text.len())
                .sum::<usize>()
                <= MAX_TEXT_BYTES
        );
    }
}
