//! The assistant's transport boundary. ACP and process details stay behind [`AgentLink`].
//!
//! Event ordering is part of the contract: `Start` produces `Initialized` or `Failed` before any session opens;
//! `NewSession` produces `SessionOpened`; an accepted prompt may produce zero or more `Update` events and
//! `NeedsReply` requests, but its `PromptFinished` is terminal and comes last. A permission reply can arrive while the
//! prompt is open. Cancellation settles outstanding permission requests as cancelled and then produces a cancelled
//! `PromptFinished`. `Exited` is emitted after earlier queued events have been drained.

pub mod acp;
pub mod briefing;
pub mod confirm;
pub mod link;
pub mod mcp;
pub mod mode;
pub mod permit;
pub mod reads;
pub mod scope;
pub mod tools;
pub mod transcript;

mod guard;

#[cfg(test)]
pub mod scripted;

pub use acp::{AcpLink, AgentGuardSignal};
pub use link::*;

/// The kind of ACP session represented by a user-visible tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionKind {
    /// The unbound primary assistant tab.
    Main,
    /// A tab associated with a chat id.
    Chat(String),
    /// A tab associated with a channel id.
    Channel(String),
    /// An unbound workspace tab with an independent transcript.
    Workspace,
}

/// The main conversation pane shown beside the chat list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FocusTab {
    /// The selected Teams chat or channel.
    #[default]
    Teams,
    /// A local ACP session tab.
    Session(SessionId),
}
