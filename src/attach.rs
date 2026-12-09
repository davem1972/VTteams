//! Recognising a paste that is really "these files": the pure half of attaching files and pictures to a prompt.
//!
//! A terminal program is never told what is on the clipboard when the person pastes; the terminal turns it into
//! characters first. So "paste a file" is pattern matching: Explorer's "Copy as path" gives `"C:\a b\shot.png"` with the
//! quotes, dragging files onto a terminal types their paths (quoted when they hold spaces), a shell gives
//! `/home/me/a\ b.png`, a browser gives `file:///C:/a%20b.png`. [`paths_in_paste`] says whether a pasted text is such a
//! list of existing files, and [`image_kind`] says from a file's first bytes whether one is a picture.
//!
//! Nothing here touches the machine: the file system is asked through a closure, and the home directory comes in as a
//! parameter, so the same rules run in a test with a made-up disk. The module uses only `std` and is meant to be copied
//! as it is by another program that needs the same recogniser (`$system.AI.Shell()` in ai-core does); keep it that way.
//!
//! # The rules
//!
//! 1. The text is trimmed. Empty text, text over [`MAX_PASTE_BYTES`], or text with a control character other than a
//!    line break or a tab is not a list of files.
//! 2. A line break separates candidates, one path or one group of paths per line (Explorer's "Copy as path" on several
//!    files gives one quoted path per line).
//! 3. A line that starts with a quote is a run of quoted paths separated by white space (`"C:\a.png" "C:\b c.png"`, which
//!    is what a drag onto Windows Terminal types). `"` or `'` may quote. An unclosed quote, or anything but white space
//!    between two quoted paths, makes the whole paste not a list of files.
//! 4. Any other line is one path, spelt as it is (a Windows path may hold spaces). If that is not an existing file and
//!    the line has spaces, it is read as several paths separated by spaces: shell style (`\ ` is a space in a path) when it
//!    starts with `/`, `~` or `file://`, else plain white space.
//! 5. A path may be written as a `file://` address (`file:///C:/x%20y.png`, `file:///home/me/x.png`, `file://localhost/...`;
//!    `%XX` is decoded; any other host is refused) and a leading `~/` is the home directory.
//! 6. A path must be absolute: a Windows drive (`C:\` or `C:/`), a UNC path (`\\server\share\x`), or one starting with `/`.
//!    A bare `README.md` is never read as a file, whatever the current directory holds, and neither is `//host/x`, which
//!    is the rest of a web address and which Windows would take for a network path.
//! 7. The answer is `Some` only when **every** candidate is an existing file (the closure says what exists) and there
//!    are at most [`MAX_FILES`] of them. Otherwise it is `None` and the caller should insert the text as typed, so
//!    nothing a person pasted is ever swallowed.

use std::path::{Path, PathBuf};

/// The longest paste looked at.
pub const MAX_PASTE_BYTES: usize = 32 * 1024;
/// The most files one paste can attach.
pub const MAX_FILES: usize = 16;

/// The existing files a pasted `text` names, in order, or `None` when it is not (see the module's rules). `is_file` says
/// whether a path is an existing file; `home` is what `~/` stands for.
pub fn paths_in_paste(
    text: &str,
    home: Option<&Path>,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<Vec<PathBuf>> {
    let text = text.trim();
    if text.is_empty()
        || text.len() > MAX_PASTE_BYTES
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return None;
    }
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let found = if line.starts_with(['"', '\'']) {
            quoted_paths(line)?
                .into_iter()
                .map(|raw| resolve(&raw, home))
                .collect::<Option<Vec<_>>>()?
        } else {
            unquoted_paths(line, home, is_file)?
        };
        for path in found {
            if !is_file(&path) {
                return None;
            }
            out.push(path);
            if out.len() > MAX_FILES {
                return None;
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A line of one or more quoted paths, as the raw text of each.
fn quoted_paths(line: &str) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() {
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let inner = &rest[1..];
        let end = inner.find(quote)?;
        paths.push(inner[..end].to_string());
        rest = inner[end + 1..].trim_start();
    }
    Some(paths)
}

/// A line with no quotes: one path, or (when that is not a file and it has spaces) several.
fn unquoted_paths(
    line: &str,
    home: Option<&Path>,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<Vec<PathBuf>> {
    if let Some(whole) = resolve(line, home)
        && (is_file(&whole) || !line.contains(' '))
    {
        return Some(vec![whole]);
    }
    let shell = line.starts_with(['/', '~']) || line.starts_with("file://");
    let pieces = if shell {
        shell_words(line)
    } else {
        line.split_whitespace().map(str::to_string).collect()
    };
    pieces
        .iter()
        .map(|raw| resolve(raw, home))
        .collect::<Option<Vec<_>>>()
}

/// `line` split at spaces, where a backslash makes the next character part of the word.
fn shell_words(line: &str) -> Vec<String> {
    let (mut words, mut word, mut escaped) = (Vec::new(), String::new(), false);
    for c in line.chars() {
        match (escaped, c) {
            (true, c) => {
                word.push(c);
                escaped = false;
            }
            (false, '\\') => escaped = true,
            (false, c) if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            (false, c) => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// The absolute path a spelling stands for (a `file://` address, a `~/` path or a path as it is), or `None` for anything
/// that is not absolute.
fn resolve(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    let raw = raw.trim();
    // A shell hands over `a\ b`; Windows never uses `\ ` in a path, so it is only unescaped for paths that start with `/`.
    let text = if let Some(rest) = raw.strip_prefix("file://") {
        file_url_path(rest)?
    } else if let Some(rest) = raw.strip_prefix("~/") {
        return Some(home?.join(unescape_shell(rest)));
    } else if raw.starts_with('/') {
        unescape_shell(raw)
    } else {
        raw.to_string()
    };
    absolute(&text).then(|| PathBuf::from(text))
}

fn unescape_shell(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(next) => out.push(next),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// What follows `file://` as a path: no host or `localhost`, `/C:/x` made `C:/x`, `%XX` decoded.
fn file_url_path(rest: &str) -> Option<String> {
    let rest = rest
        .strip_prefix("localhost")
        .filter(|r| r.starts_with('/'))
        .unwrap_or(rest);
    let rest = rest.strip_prefix('/')?;
    let decoded = percent_decode(rest)?;
    let is_drive =
        decoded.as_bytes().get(1) == Some(&b':') && decoded.as_bytes()[0].is_ascii_alphabetic();
    Some(if is_drive {
        decoded
    } else {
        format!("/{decoded}")
    })
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The path a name typed by hand stands for (`:attach report.pdf`): quotes around it are dropped, `~` and `~/...` (or
/// `~\...`) are the home directory, an absolute path is itself (spelt as [`paths_in_paste`] reads one, `file://`
/// included), and anything else is relative to the home directory, never to wherever the program was started. `None`
/// for empty text, a control character, or a relative name with no home directory. Whether it exists is the caller's
/// question.
pub fn typed_path(text: &str, home: Option<&Path>) -> Option<PathBuf> {
    let text = unquote(text.trim());
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    if text == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = text.strip_prefix("~\\") {
        return Some(home?.join(rest));
    }
    resolve(text, home).or_else(|| Some(home?.join(text)))
}

/// `text` without the quotes around it; an opening quote with no closing one (a name still being typed) goes too.
fn unquote(text: &str) -> &str {
    match text.chars().next() {
        Some(q @ ('"' | '\'')) => {
            let inner = &text[1..];
            inner.strip_suffix(q).unwrap_or(inner)
        }
        _ => text,
    }
}

/// What Tab makes of a name being typed (see [`complete_path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// The text with as much added as every match shares.
    pub text: String,
    /// The matches, when there is more than one, folders ending in a separator; at most [`MAX_CHOICES`].
    pub choices: Vec<String>,
}

/// A folder's entries for [`complete_path`]: each name, and whether it is a folder; `None` if it cannot be read.
pub type Listing = Option<Vec<(String, bool)>>;

/// The most matches [`complete_path`] lists.
pub const MAX_CHOICES: usize = 40;

/// Complete the last part of `typed`, a name as [`typed_path`] reads it: the folder it is in is listed by `list` (each
/// entry's name and whether it is a folder; `None` if it cannot be read). The part is matched without regard to case,
/// and names starting with `.` only when the part does. One match is completed whole, a folder with a separator after
/// it; several are completed as far as they agree and listed; none leaves the text as it was.
pub fn complete_path(
    typed: &str,
    home: Option<&Path>,
    list: &dyn Fn(&Path) -> Listing,
) -> Completion {
    let unchanged = || Completion {
        text: typed.to_string(),
        choices: Vec::new(),
    };
    let quote = typed.chars().next().filter(|c| matches!(c, '"' | '\''));
    let body = match quote {
        Some(q) => {
            let inner = &typed[1..];
            inner.strip_suffix(q).unwrap_or(inner)
        }
        None => typed,
    };
    if body == "~" {
        return Completion {
            text: format!("{typed}/"),
            choices: Vec::new(),
        };
    }
    let cut = body.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let (folder, part) = body.split_at(cut);
    let dir = if folder.is_empty() {
        home.map(Path::to_path_buf)
    } else {
        typed_path(folder, home)
    };
    let Some(mut entries) = dir.as_deref().and_then(list) else {
        return unchanged();
    };
    let wanted = part.to_lowercase();
    entries.retain(|(name, _)| {
        name.to_lowercase().starts_with(&wanted)
            && (part.starts_with('.') || !name.starts_with('.'))
    });
    entries.sort_by_key(|(name, _)| name.to_lowercase());
    let separator = folder.chars().last().unwrap_or(std::path::MAIN_SEPARATOR);
    let shown = |(name, is_dir): &(String, bool)| {
        if *is_dir {
            format!("{name}{separator}")
        } else {
            name.clone()
        }
    };
    let completed = match entries.as_slice() {
        [] => return unchanged(),
        [one] => shown(one),
        [first, rest @ ..] => {
            let shared = first
                .0
                .chars()
                .enumerate()
                .take_while(|(i, c)| {
                    rest.iter().all(|(name, _)| {
                        name.chars()
                            .nth(*i)
                            .is_some_and(|d| d.to_lowercase().eq(c.to_lowercase()))
                    })
                })
                .map(|(_, c)| c)
                .collect::<String>();
            // What was typed keeps its spelling; only what the matches add after it is theirs.
            let typed = part.chars().count();
            format!("{part}{}", shared.chars().skip(typed).collect::<String>())
        }
    };
    let choices = if entries.len() > 1 {
        entries.iter().take(MAX_CHOICES).map(shown).collect()
    } else {
        Vec::new()
    };
    Completion {
        text: format!(
            "{}{folder}{completed}",
            quote.map(String::from).unwrap_or_default()
        ),
        choices,
    }
}

/// Whether `text` is an absolute path: `C:\`, `C:/`, `\\server\share` or `/`.
fn absolute(text: &str) -> bool {
    let b = text.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let unc = text.starts_with("\\\\") && text.len() > 2 && !text.starts_with("\\\\?\\");
    // `//host/x` is the rest of a web address (`http:` typed, then the paste), not a path; and Windows would read it as
    // `\\host\x` and go looking for a computer by that name.
    drive || unc || (text.starts_with('/') && !text.starts_with("//"))
}

/// The `file://` address of an absolute path, as an ACP `resource_link` wants it: `C:\a b\x.png` is
/// `file:///C:/a%20b/x.png`, `\\server\share\x` is `file://server/share/x`, `/a b` is `file:///a%20b`. Every byte but
/// the unreserved characters and the separators is percent-encoded (so a `#` or `%` in a name cannot change what the
/// address means). `None` for a path that is not absolute in one of those ways.
pub fn file_uri(path: &str) -> Option<String> {
    fn encode(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for byte in text.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                    out.push(char::from(byte));
                }
                b'\\' => out.push('/'),
                other => out.push_str(&format!("%{other:02X}")),
            }
        }
        out
    }
    let b = path.as_bytes();
    if let Some(rest) = path.strip_prefix("\\\\")
        && !rest.starts_with("?\\")
        && !rest.starts_with(".\\")
    {
        let (host, share) = rest.split_once('\\')?;
        if host.is_empty() || share.is_empty() {
            return None;
        }
        return Some(format!("file://{}/{}", encode(host), encode(share)));
    }
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/') {
        return Some(format!(
            "file:///{}:{}",
            char::from(b[0]),
            encode(&path[2..])
        ));
    }
    if path.starts_with('/') {
        return Some(format!("file://{}", encode(path)));
    }
    None
}

/// A picture type an agent or a service takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageKind {
    /// The media type.
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }
}

/// The picture type a file is, from its first bytes (at least 12 are needed to tell WebP), or `None`. A file name never
/// decides this: a `.png` that holds something else is a file, not a picture.
pub fn image_kind(head: &[u8]) -> Option<ImageKind> {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(ImageKind::Png)
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageKind::Jpeg)
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some(ImageKind::Gif)
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some(ImageKind::Webp)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disk of these files only.
    fn disk<'a>(files: &'a [&'a str]) -> impl Fn(&Path) -> bool + 'a {
        move |path| files.iter().any(|f| Path::new(f) == path)
    }

    fn found(text: &str, files: &[&str]) -> Option<Vec<String>> {
        paths_in_paste(text, Some(Path::new("/home/me")), &disk(files))
            .map(|v| v.iter().map(|p| p.to_string_lossy().into_owned()).collect())
    }

    const SHOT: &str = r"C:\Users\me\Pictures\Screenshots\Screenshot 2026-12-02 080619.png";

    #[test]
    fn a_typed_name_is_relative_to_home_never_to_the_current_folder() {
        let home = Some(Path::new("/home/me"));
        let typed = |t: &str| typed_path(t, home).map(|p| p.to_string_lossy().replace('\\', "/"));
        assert_eq!(typed("report.pdf").as_deref(), Some("/home/me/report.pdf"));
        assert_eq!(
            typed("Documents/a b.txt").as_deref(),
            Some("/home/me/Documents/a b.txt")
        );
        assert_eq!(typed("~/x.txt").as_deref(), Some("/home/me/x.txt"));
        assert_eq!(typed(r"~\x.txt").as_deref(), Some("/home/me/x.txt"));
        assert_eq!(typed("~").as_deref(), Some("/home/me"));
        assert_eq!(typed("\"/srv/a b.txt\"").as_deref(), Some("/srv/a b.txt"));
        assert_eq!(
            typed(SHOT).map(|p| p.replace('/', "\\")).as_deref(),
            Some(SHOT)
        );
        assert_eq!(typed(""), None);
        assert_eq!(typed("a\u{1b}b"), None);
        assert_eq!(
            typed_path("report.pdf", None),
            None,
            "no home, no relative name"
        );
    }

    fn listing(dir: &Path) -> Option<Vec<(String, bool)>> {
        let at = |p: &str| dir == Path::new(p);
        if at("/home/me") {
            Some(vec![
                ("Documents".into(), true),
                ("Downloads".into(), true),
                ("notes.txt".into(), false),
                (".profile".into(), false),
            ])
        } else if at("/home/me/Documents") {
            Some(vec![
                ("Report 2026.pdf".into(), false),
                ("report-old.pdf".into(), false),
                ("Slides".into(), true),
            ])
        } else {
            None
        }
    }

    fn complete(typed: &str) -> Completion {
        complete_path(typed, Some(Path::new("/home/me")), &listing)
    }

    #[test]
    fn tab_completes_one_match_whole_and_several_as_far_as_they_agree() {
        assert_eq!(complete("no").text, "notes.txt");
        assert_eq!(
            complete("Doc").text,
            format!("Documents{}", std::path::MAIN_SEPARATOR)
        );
        assert_eq!(
            complete("Documents/S").text,
            "Documents/Slides/",
            "the separator typed"
        );
        let several = complete("Do");
        assert_eq!(several.text, "Do");
        assert_eq!(
            several.choices,
            [
                format!("Documents{}", std::path::MAIN_SEPARATOR),
                format!("Downloads{}", std::path::MAIN_SEPARATOR)
            ]
        );
        let reports = complete("Documents/rep");
        assert_eq!(
            reports.text, "Documents/report",
            "case aside, they agree that far"
        );
        assert_eq!(reports.choices, ["Report 2026.pdf", "report-old.pdf"]);
        assert_eq!(
            complete("\"Documents/Sl").text,
            "\"Documents/Slides/",
            "a quote is kept"
        );
        assert_eq!(complete("~").text, "~/");
        assert_eq!(complete("~/no").text, "~/notes.txt");
    }

    #[test]
    fn tab_leaves_alone_what_matches_nothing_and_hides_dot_files_unless_asked() {
        assert_eq!(
            complete("zzz"),
            Completion {
                text: "zzz".into(),
                choices: vec![]
            }
        );
        assert_eq!(
            complete("Nowhere/x").text,
            "Nowhere/x",
            "a folder that cannot be listed"
        );
        assert!(!complete("").choices.iter().any(|c| c.starts_with('.')));
        assert_eq!(complete(".p").text, ".profile");
        assert_eq!(complete_path("x", None, &listing).text, "x", "no home");
    }

    #[test]
    fn explorers_copy_as_path_has_quotes_and_one_line_each() {
        assert_eq!(
            found(&format!("\"{SHOT}\""), &[SHOT]),
            Some(vec![SHOT.into()])
        );
        // With the line break Explorer ends it with, and for several files.
        assert_eq!(
            found(&format!("\"{SHOT}\"\r\n"), &[SHOT]),
            Some(vec![SHOT.into()])
        );
        let two = format!("\"{SHOT}\"\r\n\"C:\\a.png\"");
        assert_eq!(
            found(&two, &[SHOT, r"C:\a.png"]),
            Some(vec![SHOT.into(), r"C:\a.png".into()])
        );
    }

    #[test]
    fn a_drag_onto_a_terminal_types_quoted_paths_on_one_line() {
        let drag = format!("\"{SHOT}\" \"C:\\b.png\" C:\\c.png");
        // The bare third path has no quotes: a line that starts with a quote is quoted paths only.
        assert_eq!(found(&drag, &[SHOT, r"C:\b.png", r"C:\c.png"]), None);
        let drag = format!("\"{SHOT}\" '/tmp/x y.png'");
        assert_eq!(
            found(&drag, &[SHOT, "/tmp/x y.png"]),
            Some(vec![SHOT.into(), "/tmp/x y.png".into()])
        );
    }

    #[test]
    fn a_bare_windows_path_may_hold_spaces_and_several_bare_paths_are_split_at_spaces() {
        assert_eq!(found(SHOT, &[SHOT]), Some(vec![SHOT.into()]));
        assert_eq!(
            found(r"C:\a.png C:\b.png", &[r"C:\a.png", r"C:\b.png"]),
            Some(vec![r"C:\a.png".into(), r"C:\b.png".into()])
        );
        // One path with a space in it beats two missing ones.
        assert_eq!(
            found(r"C:\a b.png", &[r"C:\a b.png"]),
            Some(vec![r"C:\a b.png".into()])
        );
        assert_eq!(found(r"C:\a b.png", &[r"C:\a.png"]), None);
    }

    #[test]
    fn a_shell_escapes_spaces_and_a_browser_writes_file_addresses() {
        assert_eq!(
            found(r"/home/me/a\ b.png", &["/home/me/a b.png"]),
            Some(vec!["/home/me/a b.png".into()])
        );
        assert_eq!(
            found(r"/tmp/a\ b.png /tmp/c.png", &["/tmp/a b.png", "/tmp/c.png"]),
            Some(vec!["/tmp/a b.png".into(), "/tmp/c.png".into()])
        );
        assert_eq!(
            found("file:///C:/Users/me/a%20b.png", &["C:/Users/me/a b.png"]),
            Some(vec!["C:/Users/me/a b.png".into()])
        );
        assert_eq!(
            found("file:///home/me/x.png", &["/home/me/x.png"]),
            Some(vec!["/home/me/x.png".into()])
        );
        assert_eq!(
            found("file://localhost/home/me/x.png", &["/home/me/x.png"]),
            Some(vec!["/home/me/x.png".into()])
        );
        assert_eq!(
            found("file://elsewhere/share/x.png", &["/share/x.png"]),
            None,
            "another host is not this disk"
        );
        assert_eq!(found("file:///home/me/%zz.png", &[]), None, "a bad escape");
    }

    #[test]
    fn a_home_directory_path_needs_a_home() {
        // `join` writes the separator of the platform, so the answer is compared as a path.
        let home = Some(Path::new("/home/me"));
        assert_eq!(
            paths_in_paste("~/x.png", home, &disk(&["/home/me/x.png"])),
            Some(vec![Path::new("/home/me").join("x.png")])
        );
        assert_eq!(paths_in_paste("~/x.png", None, &|_| true), None);
    }

    #[test]
    fn anything_that_is_not_every_one_an_existing_absolute_file_is_left_as_text() {
        let files = [SHOT, r"C:\a.png", "README.md"];
        for text in [
            "",
            "   \n ",
            "hello",
            "some words C:\\a.png here",
            "README.md",
            "./README.md",
            "..\\a.png",
            r"C:\missing.png",
            // One missing file spoils the lot, so nothing is half-attached.
            "\"C:\\a.png\"\n\"C:\\missing.png\"",
            // Quotes that do not close or are followed by anything but another quoted path.
            "\"C:\\a.png",
            "\"C:\\a.png\" and more",
            "\"C:\\a.png\"\"C:\\a.png\"x",
            // A control character, a drive that is not a drive, and a long-path prefix.
            "C:\\a.png\u{1b}[31m",
            "1:\\a.png",
            r"\\?\C:\a.png",
        ] {
            assert_eq!(found(text, &files), None, "{text:?}");
        }
    }

    #[test]
    fn the_rest_of_a_web_address_is_never_asked_of_the_disk() {
        // Windows reads `//host/share` as a network path and waits for a computer of that name; the tail of a pasted
        // link must not get that far.
        let never = |path: &Path| -> bool { panic!("the disk was asked about {path:?}") };
        for text in [
            "//teams.microsoft.com/l/message/19:abc/123?context=x",
            "//example.com/a.png",
            "file:////server/share/a.png",
        ] {
            assert_eq!(paths_in_paste(text, None, &never), None, "{text:?}");
        }
        // A UNC path in its own spelling still is one, and one slash still is a path.
        assert!(paths_in_paste(r"\\server\share\a.png", None, &|_| true).is_some());
        assert!(paths_in_paste("/home/me/a.png", None, &|_| true).is_some());
    }

    #[test]
    fn a_directory_is_not_a_file_and_the_count_and_size_are_capped() {
        // `is_file` is the caller's: a directory is answered `false` and so is not attached.
        assert_eq!(paths_in_paste("C:\\dir", None, &|_| false), None);
        let many: String = (0..=MAX_FILES)
            .map(|i| format!("\"C:\\f{i}.png\"\n"))
            .collect();
        assert_eq!(paths_in_paste(&many, None, &|_| true), None);
        let ok: String = (0..MAX_FILES)
            .map(|i| format!("\"C:\\f{i}.png\"\n"))
            .collect();
        assert_eq!(
            paths_in_paste(&ok, None, &|_| true).map(|v| v.len()),
            Some(MAX_FILES)
        );
        assert_eq!(
            paths_in_paste(&"C:\\a".repeat(MAX_PASTE_BYTES), None, &|_| true),
            None
        );
    }

    #[test]
    fn a_file_address_encodes_everything_that_could_change_what_it_means() {
        assert_eq!(
            file_uri(SHOT).as_deref(),
            Some("file:///C:/Users/me/Pictures/Screenshots/Screenshot%202026-12-02%20080619.png")
        );
        assert_eq!(
            file_uri("C:/a/b.png").as_deref(),
            Some("file:///C:/a/b.png")
        );
        assert_eq!(
            file_uri(r"\\server\share\a b.txt").as_deref(),
            Some("file://server/share/a%20b.txt")
        );
        assert_eq!(
            file_uri("/home/me/a#b%c?.txt").as_deref(),
            Some("file:///home/me/a%23b%25c%3F.txt")
        );
        assert_eq!(
            file_uri("/tmp/é.png").as_deref(),
            Some("file:///tmp/%C3%A9.png")
        );
        for not_absolute in [
            "a.png",
            "./a.png",
            r"..\a.png",
            r"\\?\C:\a.png",
            r"\\server",
            "",
        ] {
            assert_eq!(file_uri(not_absolute), None, "{not_absolute:?}");
        }
    }

    #[test]
    fn a_picture_is_known_by_its_first_bytes_and_never_by_its_name() {
        assert_eq!(
            image_kind(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0]),
            Some(ImageKind::Png)
        );
        assert_eq!(image_kind(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(ImageKind::Jpeg));
        assert_eq!(image_kind(b"GIF89a\x01\x00"), Some(ImageKind::Gif));
        assert_eq!(image_kind(b"GIF87a"), Some(ImageKind::Gif));
        assert_eq!(image_kind(b"RIFF\x24\0\0\0WEBPVP8 "), Some(ImageKind::Webp));
        assert_eq!(image_kind(b"RIFF\x24\0\0\0WAVEfmt "), None);
        assert_eq!(image_kind(b"RIFF"), None);
        assert_eq!(image_kind(b"%PDF-1.7"), None);
        assert_eq!(image_kind(b""), None);
        assert_eq!(ImageKind::Webp.mime(), "image/webp");
    }
}
