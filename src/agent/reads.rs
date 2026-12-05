//! What one assistant session has read, as far as vtteams can tell.
//!
//! vtteams sees two kinds of reading. The Teams tools it serves are its own jobs, so every conversation they name is
//! recorded. The agent's own tools (its files, its shell, the web) run inside the agent; vtteams hears only that a call
//! of some kind was made, because the agent reports it, and never what it read. The record is therefore a floor on what
//! the session has taken in, not a list of it, and what is shown from it says so.
//!
//! It is kept per session and never written to disk. A session that came back from the agent's saved history has an
//! empty record for what it read before, which the caller says separately.

use super::ToolKind;
use std::collections::{BTreeSet, HashSet};

/// More conversations than this are not listed one by one.
pub const MAX_CONVERSATIONS: usize = 64;
/// How many of the agent's own call ids are remembered, so that one call updated many times counts once.
const MAX_CALLS_SEEN: usize = 1024;

/// How many calls of its own an agent has reported that bring something in from outside the Teams tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnCalls {
    /// Calls that read files or data.
    pub read: u32,
    /// Calls that fetched something from elsewhere.
    pub fetch: u32,
    /// Calls that ran a command.
    pub execute: u32,
}

impl OwnCalls {
    /// Whether the agent has reported any.
    pub fn any(self) -> bool {
        self.read + self.fetch + self.execute > 0
    }

    /// "2 reads, 1 fetch", for the kinds there are; empty when there are none.
    pub fn summary(self) -> String {
        let part = |count: u32, one: &str, many: &str| {
            (count > 0).then(|| format!("{count} {}", if count == 1 { one } else { many }))
        };
        [
            part(self.read, "read", "reads"),
            part(self.fetch, "fetch", "fetches"),
            part(self.execute, "command", "commands"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ")
    }
}

/// The record of one session.
#[derive(Clone, Debug, Default)]
pub struct SessionReads {
    conversations: Vec<String>,
    too_many: bool,
    listed: bool,
    own: OwnCalls,
    seen: HashSet<String>,
}

impl SessionReads {
    /// A conversation the session read, searched or watched through a Teams tool, in the order first read.
    pub fn read_conversation(&mut self, id: &str) {
        if self.conversations.iter().any(|known| known == id) {
            return;
        }
        if self.conversations.len() >= MAX_CONVERSATIONS {
            self.too_many = true;
        } else {
            self.conversations.push(id.to_owned());
        }
    }

    /// The session asked for the list of chats or teams, which shows other conversations' titles and newest messages.
    pub fn listed_conversations(&mut self) {
        self.listed = true;
    }

    /// A call the agent announced for one of its own tools. Only reading, fetching and running something count: the
    /// others do not bring text in from outside, or are the agent working on its own files.
    pub fn own_call(&mut self, id: &str, kind: ToolKind) {
        let count = match kind {
            ToolKind::Read => &mut self.own.read,
            ToolKind::Fetch => &mut self.own.fetch,
            ToolKind::Execute => &mut self.own.execute,
            _ => return,
        };
        if self.seen.contains(id) {
            return;
        }
        if self.seen.len() < MAX_CALLS_SEEN {
            self.seen.insert(id.to_owned());
        }
        *count = count.saturating_add(1);
    }

    /// The conversations read, in the order first read.
    pub fn conversations(&self) -> &[String] {
        &self.conversations
    }

    /// More conversations were read than are listed.
    pub fn too_many(&self) -> bool {
        self.too_many
    }

    /// Whether the session listed chats or teams.
    pub fn listed(&self) -> bool {
        self.listed
    }

    /// What the agent reported of its own tools.
    pub fn own(&self) -> OwnCalls {
        self.own
    }
}

/// Who can see a conversation, by id, as far as vtteams knows. The signed-in person is left out of every set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    /// These people, and nobody else.
    People(BTreeSet<String>),
    /// vtteams cannot say: a channel (its readers are a team's members), a chat whose roster did not arrive, or a
    /// conversation it no longer lists.
    Unknown,
}

/// A conversation the session read: what to call it and who can see it.
#[derive(Clone, Debug)]
pub struct Place {
    /// A short, clean name for the dialog.
    pub label: String,
    /// Who can see it.
    pub who: Who,
}

/// The longest conversation name shown in a row.
const LABEL_CHARS: usize = 60;
/// Conversations named one by one before the rest are counted.
const NAMED: usize = 3;

/// `label` cut to a length a row can carry.
pub fn short_label(label: &str) -> String {
    let mut chars = label.chars();
    let head: String = chars.by_ref().take(LABEL_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn people(count: usize) -> String {
    if count == 1 {
        "1 person".to_owned()
    } else {
        format!("{count} people")
    }
}

/// What a person should know before letting a message go to `destination` from this session, as rows for the dialog.
/// Empty when the session has read nothing beyond the destination and has used none of its own tools.
///
/// `place` describes a conversation by id. A message is compared with each conversation read: the people who will
/// see it and cannot see that conversation are counted, and a comparison vtteams cannot make is said so.
pub fn notes(
    reads: &SessionReads,
    destination_id: &str,
    destination: &Who,
    place: impl Fn(&str) -> Place,
) -> Vec<String> {
    let mut rows = Vec::new();
    let mut hidden: Vec<(String, usize)> = Vec::new();
    let mut unchecked = 0usize;
    for id in reads.conversations() {
        if id == destination_id {
            continue;
        }
        let place = place(id);
        match (&place.who, destination) {
            (_, Who::People(recipients)) if recipients.is_empty() => {}
            (Who::People(readers), Who::People(recipients)) => {
                let count = recipients.difference(readers).count();
                if count > 0 {
                    hidden.push((place.label, count));
                }
            }
            _ => unchecked += 1,
        }
    }
    for (label, count) in hidden.iter().take(NAMED) {
        rows.push(format!(
            "This session has read \"{label}\", which {} who will see this message cannot see.",
            people(*count)
        ));
    }
    if hidden.len() > NAMED {
        rows.push(format!(
            "And {} more conversations it has read that some of the people who will see this message cannot see.",
            hidden.len() - NAMED
        ));
    }
    let extra = reads.too_many();
    if unchecked > 0 || extra {
        let count = if extra {
            format!("more than {MAX_CONVERSATIONS} other conversations")
        } else if unchecked == 1 {
            "1 other conversation".to_owned()
        } else {
            format!("{unchecked} other conversations")
        };
        rows.push(format!(
            "This session has also read {count} that vtteams could not compare with the people who will see this message."
        ));
    }
    if reads.listed() {
        rows.push(
            "This session listed your chats or teams, which shows other conversations' titles and latest messages."
                .to_owned(),
        );
    }
    if reads.own().any() {
        rows.push(format!(
            "The assistant also used its own tools in this session ({}). vtteams cannot see what they read.",
            reads.own().summary()
        ));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(ids: &[&str]) -> Who {
        Who::People(ids.iter().map(|id| (*id).to_owned()).collect())
    }

    fn places(known: &[(&str, &str, Who)]) -> impl Fn(&str) -> Place + use<> {
        let known: Vec<(String, Place)> = known
            .iter()
            .map(|(id, label, who)| {
                (
                    (*id).to_owned(),
                    Place {
                        label: (*label).to_owned(),
                        who: who.clone(),
                    },
                )
            })
            .collect();
        move |id| {
            known
                .iter()
                .find(|(known, _)| known == id)
                .map(|(_, place)| place.clone())
                .unwrap_or(Place {
                    label: "gone".into(),
                    who: Who::Unknown,
                })
        }
    }

    fn read(ids: &[&str]) -> SessionReads {
        let mut reads = SessionReads::default();
        for id in ids {
            reads.read_conversation(id);
        }
        reads
    }

    #[test]
    fn a_session_that_read_only_the_destination_has_nothing_to_say() {
        let reads = read(&["a", "a"]);
        assert!(notes(&reads, "a", &who(&["bob"]), places(&[])).is_empty());
        assert!(notes(&SessionReads::default(), "a", &Who::Unknown, places(&[])).is_empty());
    }

    #[test]
    fn people_who_cannot_see_what_was_read_are_counted() {
        let reads = read(&["secret", "open"]);
        let place = places(&[
            ("secret", "Salaries", who(&["amy"])),
            ("open", "Lunch", who(&["bob", "cat"])),
        ]);
        let rows = notes(&reads, "dest", &who(&["bob", "cat", "dan"]), place);
        assert_eq!(
            rows,
            [
                "This session has read \"Salaries\", which 3 people who will see this message cannot see.",
                "This session has read \"Lunch\", which 1 person who will see this message cannot see.",
            ]
        );
    }

    #[test]
    fn a_conversation_everyone_can_see_is_not_mentioned() {
        let reads = read(&["open"]);
        let place = places(&[("open", "Lunch", who(&["bob", "cat", "dan"]))]);
        assert!(notes(&reads, "dest", &who(&["bob", "cat"]), place).is_empty());
    }

    #[test]
    fn a_message_to_nobody_else_hides_nothing() {
        let reads = read(&["secret", "channel"]);
        let place = places(&[("secret", "Salaries", who(&["amy"]))]);
        assert!(notes(&reads, "me-only", &who(&[]), place).is_empty());
    }

    #[test]
    fn a_comparison_that_cannot_be_made_is_said_so() {
        let reads = read(&["chan", "gone"]);
        let place = places(&[("chan", "Team > General", Who::Unknown)]);
        let rows = notes(&reads, "dest", &who(&["bob"]), place);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains("2 other conversations that vtteams could not compare"));
        assert!(
            !rows[0].contains("Team > General"),
            "unchecked ones are counted, not named"
        );
        // An unknown destination cannot be compared with a known source either.
        let rows = notes(
            &read(&["secret"]),
            "chan",
            &Who::Unknown,
            places(&[("secret", "Salaries", who(&["amy"]))]),
        );
        assert!(rows[0].contains("1 other conversation that vtteams could not compare"));
    }

    #[test]
    fn named_conversations_are_capped_and_the_rest_counted() {
        let ids: Vec<String> = (0..6).map(|n| format!("c{n}")).collect();
        let reads = read(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        let known: Vec<(String, String, Who)> = ids
            .iter()
            .map(|id| (id.clone(), format!("Chat {id}"), who(&["amy"])))
            .collect();
        let known: Vec<(&str, &str, Who)> = known
            .iter()
            .map(|(a, b, c)| (a.as_str(), b.as_str(), c.clone()))
            .collect();
        let rows = notes(&reads, "dest", &who(&["bob"]), places(&known));
        assert_eq!(rows.len(), NAMED + 1);
        assert!(rows[NAMED].starts_with("And 3 more conversations"));
    }

    #[test]
    fn more_conversations_than_are_listed_are_unchecked() {
        let ids: Vec<String> = (0..=MAX_CONVERSATIONS).map(|n| format!("c{n}")).collect();
        let reads = read(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(reads.too_many());
        let rows = notes(&reads, "dest", &who(&["bob"]), |id| Place {
            label: id.to_owned(),
            who: who(&["bob"]),
        });
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains("more than 64 other conversations"));
    }

    #[test]
    fn listing_chats_and_the_agents_own_tools_are_reported() {
        let mut reads = SessionReads::default();
        reads.listed_conversations();
        reads.own_call("1", ToolKind::Read);
        reads.own_call("2", ToolKind::Execute);
        let rows = notes(&reads, "dest", &who(&["bob"]), places(&[]));
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains("listed your chats or teams"));
        assert!(rows[1].contains("(1 read, 1 command)"));
        assert!(rows[1].contains("cannot see what they read"));
    }

    #[test]
    fn long_labels_are_cut() {
        assert_eq!(short_label("short"), "short");
        let long = "x".repeat(LABEL_CHARS + 5);
        let cut = short_label(&long);
        assert_eq!(cut.chars().count(), LABEL_CHARS + 1);
        assert!(cut.ends_with('…'));
        assert_eq!(
            short_label(&"y".repeat(LABEL_CHARS)).chars().count(),
            LABEL_CHARS
        );
    }

    #[test]
    fn a_conversation_is_recorded_once_in_the_order_it_was_first_read() {
        let mut reads = SessionReads::default();
        for id in ["b", "a", "b", "c", "a"] {
            reads.read_conversation(id);
        }
        assert_eq!(reads.conversations(), ["b", "a", "c"]);
        assert!(!reads.too_many() && !reads.listed());
    }

    #[test]
    fn the_list_of_conversations_is_bounded_and_says_when_it_is_not_all_of_them() {
        let mut reads = SessionReads::default();
        for n in 0..MAX_CONVERSATIONS {
            reads.read_conversation(&format!("c{n}"));
        }
        assert!(!reads.too_many());
        reads.read_conversation("c0");
        assert!(!reads.too_many(), "one already listed is not more");
        reads.read_conversation("one-more");
        assert!(reads.too_many());
        assert_eq!(reads.conversations().len(), MAX_CONVERSATIONS);
        assert!(!reads.conversations().iter().any(|id| id == "one-more"));
    }

    #[test]
    fn only_calls_that_bring_something_in_are_counted_and_each_call_once() {
        let mut reads = SessionReads::default();
        reads.own_call("1", ToolKind::Read);
        reads.own_call("1", ToolKind::Read);
        reads.own_call("2", ToolKind::Fetch);
        reads.own_call("3", ToolKind::Execute);
        reads.own_call("4", ToolKind::Read);
        for (n, kind) in [
            ToolKind::Edit,
            ToolKind::Delete,
            ToolKind::Move,
            ToolKind::Search,
            ToolKind::Think,
            ToolKind::SwitchMode,
            ToolKind::Other,
        ]
        .into_iter()
        .enumerate()
        {
            reads.own_call(&format!("x{n}"), kind);
        }
        assert_eq!(
            reads.own(),
            OwnCalls {
                read: 2,
                fetch: 1,
                execute: 1
            }
        );
        assert!(reads.own().any());
        assert_eq!(reads.own().summary(), "2 reads, 1 fetch, 1 command");
        assert_eq!(OwnCalls::default().summary(), "");
        assert!(!OwnCalls::default().any());
    }

    #[test]
    fn remembering_call_ids_is_bounded_without_losing_the_count() {
        let mut reads = SessionReads::default();
        for n in 0..MAX_CALLS_SEEN + 10 {
            reads.own_call(&format!("call-{n}"), ToolKind::Read);
        }
        assert_eq!(reads.own().read as usize, MAX_CALLS_SEEN + 10);
        assert!(reads.seen.len() <= MAX_CALLS_SEEN);
    }

    #[test]
    fn listing_conversations_is_recorded() {
        let mut reads = SessionReads::default();
        reads.listed_conversations();
        assert!(reads.listed());
    }
}
