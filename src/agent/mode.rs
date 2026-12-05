//! What an agent's permission mode means for how much of its own work vtteams hears about before it happens.
//!
//! The agent's own tools (its files, its shell, the web) are not served by vtteams. In the modes where the agent asks
//! before it acts, vtteams is asked as well and shows the request; in the others the agent acts and vtteams is told
//! afterwards, if at all. Even a mode that asks does not ask about everything: an agent reads files without asking. So
//! this says which modes ask about what, and nothing here says that a call was or was not made.
//!
//! The ids are the ones the Claude adapter lists. Another agent's ids are not known, and an id nobody has looked at
//! is `Unknown`, which is shown as unchecked rather than guessed at.

/// How far an agent's mode lets its own tools act without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Oversight {
    /// It asks before changing files or running commands.
    Asks,
    /// It changes files without asking, and asks before running commands.
    EditsUnasked,
    /// It runs commands and changes files without asking.
    Unasked,
    /// vtteams does not know this mode.
    Unknown,
}

impl Oversight {
    /// Whether some of the agent's own work can happen without vtteams being asked first.
    pub fn skips_asking(self) -> bool {
        self != Self::Asks
    }
}

/// The mode's id from what the settings show for it: the id, or `id · name`.
pub fn id_of(shown: &str) -> &str {
    shown.split(" · ").next().unwrap_or(shown).trim()
}

/// What the mode `id` lets the agent do without asking.
pub fn oversight(id: &str) -> Oversight {
    match id_of(id) {
        "default" | "plan" | "read-only" => Oversight::Asks,
        "acceptEdits" => Oversight::EditsUnasked,
        "auto" | "bypassPermissions" | "full-access" => Oversight::Unasked,
        _ => Oversight::Unknown,
    }
}

/// The words for the chat's title: the mode, and what it leaves unasked when it leaves something.
pub fn pill(id: &str) -> String {
    let id = id_of(id);
    match oversight(id) {
        Oversight::Asks => format!("mode {id}"),
        Oversight::EditsUnasked => format!("mode {id} · edits unasked"),
        Oversight::Unasked => format!("mode {id} · runs unasked"),
        Oversight::Unknown => format!("mode {id} · unchecked"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_claude_adapters_modes_are_told_apart_by_what_they_leave_unasked() {
        assert_eq!(oversight("default"), Oversight::Asks);
        assert_eq!(oversight("plan"), Oversight::Asks);
        assert_eq!(oversight("acceptEdits"), Oversight::EditsUnasked);
        assert_eq!(oversight("auto"), Oversight::Unasked);
        assert_eq!(oversight("bypassPermissions"), Oversight::Unasked);
    }

    #[test]
    fn a_mode_nobody_looked_at_is_not_taken_for_one_that_asks() {
        for id in ["", "yolo", "Default", "dontAsk", "default2"] {
            assert_eq!(oversight(id), Oversight::Unknown, "{id:?}");
        }
        assert!(Oversight::Unknown.skips_asking());
        assert!(!Oversight::Asks.skips_asking());
    }

    #[test]
    fn the_settings_form_of_a_mode_is_read_by_its_id() {
        assert_eq!(id_of("auto · Auto"), "auto");
        assert_eq!(oversight("auto · Auto"), Oversight::Unasked);
        assert_eq!(oversight("default · Manual"), Oversight::Asks);
        assert_eq!(id_of("plain"), "plain");
    }

    #[test]
    fn the_pill_says_what_is_left_unasked() {
        assert_eq!(pill("default · Manual"), "mode default");
        assert_eq!(pill("acceptEdits"), "mode acceptEdits · edits unasked");
        assert_eq!(pill("auto"), "mode auto · runs unasked");
        assert_eq!(pill("zzz"), "mode zzz · unchecked");
    }
}
