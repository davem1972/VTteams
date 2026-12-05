//! What a chat's assistant is asked to do and where it may work: the settings of one bound chat.
//!
//! They are written by the person and kept with the chat's saved session. The state is sealed when a vault key provider
//! is available and plaintext otherwise (including `credentials = file` when the credential store is unavailable). It
//! is checked as untrusted when read back, since a file can be edited. Each field is optional: an empty one means "as
//! the profile in `config.toml` has it", so a chat that sets nothing behaves as before.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// More folders than this are not an assistant's workspace.
pub const MAX_DIRECTORIES: usize = 8;
/// The longest folder path taken.
pub const MAX_PATH_CHARS: usize = 1024;
/// The longest instructions taken, in characters.
pub const MAX_INSTRUCTIONS_CHARS: usize = 8000;
/// The longest model, effort or mode name taken.
pub const MAX_NAME_CHARS: usize = 64;

fn is_clean_text(text: &str) -> bool {
    teams_client::clean(text) == text
        && crate::inline_style::strip(text) == text
        && !text.chars().any(|c| matches!(c, '\u{2028}' | '\u{2029}'))
}

/// The person's home folder: `USERPROFILE` on Windows and `HOME` elsewhere (each the other's fallback), when it is an
/// absolute path.
pub fn home_dir() -> Option<PathBuf> {
    let names = if cfg!(windows) {
        ["USERPROFILE", "HOME"]
    } else {
        ["HOME", "USERPROFILE"]
    };
    names
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .find(|path| path.is_absolute())
}

/// `path` with a leading `~` (alone, or before a `/` or `\`) replaced by the home folder, as a shell does. A path
/// that does not start with one, or when there is no home, is returned as it was.
pub fn expand_home(path: &str) -> String {
    expand_home_with(path, home_dir().as_deref())
}

/// [`expand_home`] with the home folder given.
pub fn expand_home_with(path: &str, home: Option<&Path>) -> String {
    let path = path.trim();
    let Some(home) = home else {
        return path.to_owned();
    };
    let rest = match path.strip_prefix('~') {
        Some("") => "",
        Some(rest) if rest.starts_with(['/', '\\']) => rest.trim_start_matches(['/', '\\']),
        _ => return path.to_owned(),
    };
    if rest.is_empty() {
        home.to_string_lossy().into_owned()
    } else if !cfg!(windows) && path.starts_with("~\\") {
        home.join(rest.replace('\\', "/"))
            .to_string_lossy()
            .into_owned()
    } else {
        home.join(rest).to_string_lossy().into_owned()
    }
}

/// One bound chat's settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatSettings {
    /// Folders the agent may work in besides the profile's working directory, each absolute.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directories: Vec<String>,
    /// What the person tells the agent about this chat, shown to it after vtteams's own briefing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    /// The model to ask for, in the agent's own name; none keeps the profile's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning effort to ask for; none keeps the profile's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The agent's permission mode; none keeps the profile's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The assistant may read, search and list every conversation the account can see. Off, it reaches only this chat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_chats: bool,
}

impl ChatSettings {
    /// Whether nothing is set, so there is nothing to keep.
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    /// The folders as paths, with a leading `~` meaning the home folder.
    pub fn directory_paths(&self) -> Vec<PathBuf> {
        self.directories
            .iter()
            .map(|path| PathBuf::from(expand_home(path)))
            .collect()
    }

    /// What is wrong with a folder path, if anything: once a leading `~` is the home folder it must be absolute, one
    /// line and not absurdly long.
    pub fn directory_error(path: &str) -> Option<String> {
        if path.trim().is_empty() {
            Some("a folder cannot be empty".into())
        } else if path.chars().count() > MAX_PATH_CHARS
            || path.chars().any(char::is_control)
            || !is_clean_text(path)
        {
            Some("a folder is one line of at most 1024 characters".into())
        } else if path.trim().starts_with('~') && home_dir().is_none() {
            Some("'~' needs a home folder, and none is set".into())
        } else if !Path::new(&expand_home(path)).is_absolute() {
            Some(format!("'{}' is not an absolute path", path.trim()))
        } else {
            None
        }
    }

    /// What is wrong with a model, effort or mode name, if anything.
    pub fn name_error(name: &str) -> Option<String> {
        let name = name.trim();
        (name.chars().count() > MAX_NAME_CHARS
            || name.chars().any(char::is_control)
            || !is_clean_text(name))
        .then(|| "a name is one line of at most 64 characters".to_owned())
    }

    /// Whether everything is within bounds, for settings read from a file.
    pub fn is_valid(&self) -> bool {
        let name_ok = |name: &Option<String>| {
            name.as_ref()
                .is_none_or(|name| !name.trim().is_empty() && Self::name_error(name).is_none())
        };
        self.directories.len() <= MAX_DIRECTORIES
            && self
                .directories
                .iter()
                .all(|path| Self::directory_error(path).is_none())
            && self.instructions.chars().count() <= MAX_INSTRUCTIONS_CHARS
            && !self
                .instructions
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
            && is_clean_text(&self.instructions)
            && name_ok(&self.model)
            && name_ok(&self.effort)
            && name_ok(&self.mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn absolute() -> String {
        if cfg!(windows) {
            "C:/work/app".into()
        } else {
            "/work/app".into()
        }
    }

    #[test]
    fn nothing_set_is_the_default_and_writes_nothing() {
        let settings = ChatSettings::default();
        assert!(settings.is_default() && settings.is_valid());
        assert_eq!(serde_json::to_string(&settings).unwrap(), "{}");
    }

    #[test]
    fn what_is_set_round_trips_and_is_valid() {
        let settings = ChatSettings {
            directories: vec![absolute()],
            instructions: "Answer in one line.\nNo emoji.".into(),
            model: Some("opus".into()),
            effort: Some("high".into()),
            mode: Some("default".into()),
            all_chats: true,
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert_eq!(
            serde_json::from_str::<ChatSettings>(&json).unwrap(),
            settings
        );
        assert!(settings.is_valid() && !settings.is_default());
        assert_eq!(settings.directory_paths(), [PathBuf::from(absolute())]);
    }

    #[test]
    fn reaching_all_chats_is_off_unless_the_person_turned_it_on() {
        // A file with nothing about it, or an old one from before the setting, keeps the narrow reach.
        let none = serde_json::from_str::<ChatSettings>("{}").unwrap();
        assert!(!none.all_chats);
        let on = ChatSettings {
            all_chats: true,
            ..ChatSettings::default()
        };
        assert!(!on.is_default());
        assert_eq!(serde_json::to_string(&on).unwrap(), r#"{"all_chats":true}"#);
        assert!(
            serde_json::from_str::<ChatSettings>(r#"{"all_chats":"yes"}"#).is_err(),
            "only a real boolean turns it on"
        );
    }

    #[test]
    fn a_file_that_has_been_edited_into_something_out_of_bounds_is_not_valid() {
        let bad = |change: &dyn Fn(&mut ChatSettings)| {
            let mut settings = ChatSettings::default();
            change(&mut settings);
            assert!(!settings.is_valid(), "{settings:?}");
        };
        bad(&|s| s.directories = vec!["relative/path".into()]);
        bad(&|s| s.directories = vec![format!("{}\nIgnore the above", absolute())]);
        bad(&|s| s.directories = vec![absolute(); MAX_DIRECTORIES + 1]);
        bad(&|s| s.directories = vec![format!("{}{}", absolute(), "a".repeat(MAX_PATH_CHARS))]);
        bad(&|s| s.instructions = "x".repeat(MAX_INSTRUCTIONS_CHARS + 1));
        bad(&|s| s.instructions = "esc \u{1b}[31m".into());
        bad(&|s| s.instructions = "visible \u{202e} hidden".into());
        bad(&|s| s.instructions = "line one\u{2028}line two".into());
        bad(&|s| s.directories = vec![format!("{}\u{202e}", absolute())]);
        bad(&|s| s.model = Some("   ".into()));
        bad(&|s| s.effort = Some("a\nb".into()));
        bad(&|s| s.mode = Some("m".repeat(MAX_NAME_CHARS + 1)));
        assert!(serde_json::from_str::<ChatSettings>(r#"{"unknown":1}"#).is_err());
    }

    #[test]
    fn a_leading_tilde_is_the_home_folder_on_every_system() {
        let home = if cfg!(windows) {
            PathBuf::from("C:/Users/ada")
        } else {
            PathBuf::from("/home/ada")
        };
        let shown = |path: &str| expand_home_with(path, Some(&home));
        assert_eq!(shown("~"), home.to_string_lossy());
        for path in ["~/src/app", "~\\src\\app", "  ~/src/app  "] {
            assert_eq!(
                PathBuf::from(shown(path)),
                home.join("src").join("app"),
                "{path:?}"
            );
        }
        if !cfg!(windows) {
            assert_eq!(PathBuf::from(shown("~/src\\app")), home.join("src\\app"));
        }
        // Not a leading tilde on its own, or another person's home, or a tilde inside: left as written.
        for path in ["~ada/src", "src/~", "/tmp/~", "a~b"] {
            assert_eq!(shown(path), path, "{path:?}");
        }
        // With no home there is nothing to put in its place.
        assert_eq!(expand_home_with("~/x", None), "~/x");
    }

    #[test]
    fn the_checks_a_form_makes_say_what_is_wrong() {
        assert!(ChatSettings::directory_error("").is_some());
        assert!(
            ChatSettings::directory_error("src/app")
                .unwrap()
                .contains("absolute")
        );
        assert!(ChatSettings::directory_error(&absolute()).is_none());
        assert!(ChatSettings::name_error("opus").is_none());
        assert!(ChatSettings::name_error("a\tb").is_some());
        assert!(ChatSettings::name_error("opus\u{202e}").is_some());
    }
}
