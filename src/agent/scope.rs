//! Which conversations an assistant's read tools may reach.
//!
//! An assistant bound to a chat or channel reads that conversation and nothing else unless the person has said
//! otherwise in the chat's assistant settings. Without this, anything in the chat the agent reads could steer it to
//! read, and through its provider disclose, any other conversation the account can see. The check is made by vtteams
//! before a tool runs, so it does not depend on the agent following its briefing.
//!
//! Only reads are scoped here. A write is a draft the person reviews with its recipient named, whatever chat it is for.
//! An assistant that is not bound to a conversation (the main session, a workspace) has no conversation to be scoped to
//! and reaches everything, as it always has.

use super::SessionKind;
use serde_json::Value;

/// What the agent is told when a tool names a conversation other than its own.
pub const OTHER_CONVERSATION: &str = "this assistant is bound to one conversation and can reach only that one; \
     the person can allow all chats with \"Reach all chats\" in this chat's assistant settings";

/// What the agent is told when it asks for a list of conversations.
pub const LISTING: &str = "this assistant is bound to one conversation and cannot list others; \
     the person can allow all chats with \"Reach all chats\" in this chat's assistant settings";

/// The conversations a session's read tools may name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach<'a> {
    /// Every conversation the account can read.
    Everything,
    /// This conversation only.
    Only(&'a str),
}

impl<'a> Reach<'a> {
    /// The reach of a session of `kind`, given whether the person allowed all chats for it.
    pub fn of(kind: &'a SessionKind, all_chats: bool) -> Self {
        match kind {
            SessionKind::Chat(id) | SessionKind::Channel(id) if !all_chats => Self::Only(id),
            _ => Self::Everything,
        }
    }

    /// Whether this is the narrow reach, which the briefing tells the agent about.
    pub fn is_narrow(self) -> bool {
        matches!(self, Self::Only(_))
    }

    /// Why a call of `tool` with `arguments` is refused, or `None` when it may go ahead.
    ///
    /// Anything that is not a write and is not named here is refused, so a read tool added later has to be given its
    /// place in this list before a bound assistant can use it.
    pub fn refusal(self, tool: &str, arguments: &Value) -> Option<&'static str> {
        let Self::Only(own) = self else {
            return None;
        };
        if super::tools::is_write_tool(tool) {
            return None;
        }
        match tool {
            // The person's own name and id, which the agent is given anyway when it writes as them.
            "teams_me" => None,
            // The directory is not a conversation: it is the same list the person sees when they search for someone, and
            // it is what lets an assistant that may reach only this chat address the people in it.
            "teams_find_people" => None,
            "teams_read_messages" | "teams_search" | "teams_wait_for_messages" => {
                match arguments.get("conversation_id") {
                    Some(Value::String(id)) if id == own => None,
                    // A missing or malformed id is the tool's own error to give; it reads nothing.
                    None => None,
                    Some(_) => Some(OTHER_CONVERSATION),
                }
            }
            // The list tools, which show every other conversation's title and newest message, and any tool not named.
            _ => Some(LISTING),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const OWN: &str = "19:own@thread.v2";

    fn chat() -> SessionKind {
        SessionKind::Chat(OWN.into())
    }

    fn call(tool: &str, conversation: &str) -> Option<&'static str> {
        Reach::Only(OWN).refusal(tool, &json!({ "conversation_id": conversation }))
    }

    #[test]
    fn a_bound_assistant_reads_searches_and_watches_only_its_own_conversation() {
        for tool in [
            "teams_read_messages",
            "teams_search",
            "teams_wait_for_messages",
        ] {
            assert_eq!(call(tool, OWN), None, "{tool}");
            assert_eq!(
                call(tool, "19:other@thread.v2"),
                Some(OTHER_CONVERSATION),
                "{tool}"
            );
            // Not a prefix, a different case or a padded copy of its own.
            for near in [
                "19:own@thread.v2x",
                "19:OWN@thread.v2",
                " 19:own@thread.v2",
                "",
            ] {
                assert_eq!(
                    call(tool, near),
                    Some(OTHER_CONVERSATION),
                    "{tool} {near:?}"
                );
            }
            let number = Reach::Only(OWN).refusal(tool, &json!({ "conversation_id": 7 }));
            assert_eq!(number, Some(OTHER_CONVERSATION), "{tool}");
        }
    }

    #[test]
    fn a_bound_assistant_cannot_list_conversations_and_unknown_tools_are_refused() {
        let reach = Reach::Only(OWN);
        for tool in ["teams_list_chats", "teams_list_teams", "teams_new_tool"] {
            assert_eq!(reach.refusal(tool, &json!({})), Some(LISTING), "{tool}");
        }
        assert_eq!(reach.refusal("teams_me", &json!({})), None);
        // The directory is not a conversation, so a bound assistant can still look up the people it writes to.
        assert_eq!(
            reach.refusal("teams_find_people", &json!({ "query": "mo" })),
            None
        );
    }

    #[test]
    fn a_missing_conversation_is_left_to_the_tool_to_refuse() {
        let reach = Reach::Only(OWN);
        assert_eq!(reach.refusal("teams_read_messages", &json!({})), None);
    }

    #[test]
    fn writes_are_not_scoped_here() {
        let reach = Reach::Only(OWN);
        for tool in [
            "teams_send",
            "teams_reply",
            "teams_edit",
            "teams_react",
            "teams_post",
        ] {
            assert!(super::super::tools::is_write_tool(tool), "{tool}");
            assert_eq!(
                reach.refusal(tool, &json!({ "conversation_id": "19:other@thread.v2" })),
                None,
                "{tool}"
            );
        }
    }

    #[test]
    fn the_person_can_allow_all_chats_and_an_unbound_session_has_nothing_to_be_scoped_to() {
        for reach in [
            Reach::of(&chat(), true),
            Reach::of(&SessionKind::Channel(OWN.into()), true),
            Reach::of(&SessionKind::Main, false),
            Reach::of(&SessionKind::Workspace, false),
        ] {
            assert_eq!(reach, Reach::Everything);
            assert!(!reach.is_narrow());
            for tool in ["teams_list_chats", "teams_read_messages"] {
                assert_eq!(
                    reach.refusal(tool, &json!({ "conversation_id": "19:other@thread.v2" })),
                    None
                );
            }
        }
        assert!(Reach::of(&chat(), false).is_narrow());
        assert_eq!(
            Reach::of(&SessionKind::Channel(OWN.into()), false),
            Reach::Only(OWN)
        );
    }
}
