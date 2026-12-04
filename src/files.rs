//! Names for files that are saved or sent: what a sender called a file is their choice, so before it becomes a path on
//! this machine it is made safe (no folders, no control characters, nothing Windows reserves), and a name already taken
//! gets ` (1)`, ` (2)` ... rather than being written over. Pure: whether a path exists comes in as a closure.

use crate::attach::ImageKind;
use std::path::{Path, PathBuf};

/// The longest name kept, in characters (well inside every file system's limit, extension included).
const MAX_NAME_CHARS: usize = 120;

/// Names Windows keeps for devices, with or without an extension (`CON`, `nul.txt`, `COM1`).
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// `name` as a file name that is safe to create on Windows, macOS and Linux: only its last path part, with control
/// characters, `<>:"/\|?*` and private-use characters taken out, no leading dots or spaces (a hidden or odd file) and no
/// trailing dots or spaces (which Windows drops), a reserved device name prefixed with `_`, at most
/// [`MAX_NAME_CHARS`] characters with the extension kept. `fallback` when nothing is left.
pub fn safe_file_name(name: &str, fallback: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let kept: String = last
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .filter(|c| !crate::inline_style::is_marker(*c))
        .collect();
    let trimmed = kept
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' ']);
    let mut out = if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    };
    let stem = out.split('.').next().unwrap_or("").trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        out.insert(0, '_');
    }
    if out.chars().count() > MAX_NAME_CHARS {
        let (base, ext) = split_extension(&out);
        let ext_chars = ext.chars().count();
        let room = MAX_NAME_CHARS.saturating_sub(ext_chars).max(1);
        out = base.chars().take(room).collect::<String>() + ext;
    }
    out
}

/// `name` split before its extension (`"a.tar.gz"` → `("a.tar", ".gz")`); no extension is `(name, "")`. A name that is
/// only an extension (`.txt`) has none.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// `name` with the extension its bytes call for when it has none (a picture saved from a message is often named
/// without one): `.png`, `.jpg`, `.gif` or `.webp`, judged by the bytes and never by what the service said.
pub fn with_extension_for(name: &str, bytes: &[u8]) -> String {
    if !split_extension(name).1.is_empty() {
        return name.to_owned();
    }
    match crate::attach::image_kind(bytes) {
        Some(ImageKind::Png) => format!("{name}.png"),
        Some(ImageKind::Jpeg) => format!("{name}.jpg"),
        Some(ImageKind::Gif) => format!("{name}.gif"),
        Some(ImageKind::Webp) => format!("{name}.webp"),
        None => name.to_owned(),
    }
}

/// A path for `name` in `dir` that `exists` says is free: `name` itself, else `name (1)`, `name (2)` ... before the
/// extension, at most a thousand tries (then `None`). The caller still creates it new, so a file that appears in
/// between is not written over.
pub fn free_path(dir: &Path, name: &str, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let first = dir.join(name);
    if !exists(&first) {
        return Some(first);
    }
    let (base, ext) = split_extension(name);
    (1..=1000)
        .map(|n| dir.join(format!("{base} ({n}){ext}")))
        .find(|path| !exists(path))
}

/// Write `bytes` as a new file named after `name` in `dir`, never over an existing one. Returns the path written.
///
/// # Errors
/// A message saying why it could not be written.
pub fn save_new(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    // A name can be taken between looking and creating: try the next one then.
    for _ in 0..5 {
        let path = free_path(dir, name, &|p| p.exists())
            .ok_or_else(|| format!("too many files called {name} in {}", dir.display()))?;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(bytes)
                    .and_then(|()| file.flush())
                    .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("cannot create {}: {e}", path.display())),
        }
    }
    Err(format!(
        "cannot find a free name for {name} in {}",
        dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_senders_name_becomes_one_safe_file_name() {
        for (given, safe) in [
            ("report.pdf", "report.pdf"),
            ("../../etc/passwd", "passwd"),
            ("C:\\Windows\\win.ini", "win.ini"),
            ("a<b>c:d\"e|f?g*h.txt", "abcdefgh.txt"),
            ("bell\u{7}\u{1b}[31m.txt", "bell[31m.txt"),
            ("...hidden", "hidden"),
            ("trailing. . ", "trailing"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("com1.tar.gz", "_com1.tar.gz"),
            ("console.txt", "console.txt"),
            ("Schön shot.png", "Schön shot.png"),
        ] {
            assert_eq!(safe_file_name(given, "file"), safe, "{given:?}");
        }
        for empty in ["", "..", "/", "  ", "\u{1b}"] {
            assert_eq!(safe_file_name(empty, "picture"), "picture", "{empty:?}");
        }
        let long = format!("{}.pdf", "x".repeat(400));
        let cut = safe_file_name(&long, "file");
        assert_eq!(cut.chars().count(), MAX_NAME_CHARS);
        assert!(cut.ends_with(".pdf"), "the extension is kept");
    }

    #[test]
    fn a_name_without_an_extension_gets_the_one_its_bytes_call_for() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(with_extension_for("shot", &png), "shot.png");
        assert_eq!(
            with_extension_for("shot.jpg", &png),
            "shot.jpg",
            "a name of its own is kept"
        );
        assert_eq!(with_extension_for("notes", b"hello"), "notes");
        assert_eq!(
            with_extension_for("photo", &[0xFF, 0xD8, 0xFF, 0xE0]),
            "photo.jpg"
        );
    }

    #[test]
    fn a_taken_name_is_numbered_before_its_extension_and_nothing_is_written_over() {
        let dir = Path::new("/d");
        let taken = |names: &'static [&'static str]| {
            move |p: &Path| names.iter().any(|n| p == Path::new("/d").join(n))
        };
        assert_eq!(
            free_path(dir, "a.png", &taken(&[])),
            Some(dir.join("a.png"))
        );
        assert_eq!(
            free_path(dir, "a.png", &taken(&["a.png", "a (1).png"])),
            Some(dir.join("a (2).png"))
        );
        assert_eq!(
            free_path(dir, "notes", &taken(&["notes"])),
            Some(dir.join("notes (1)"))
        );
        assert_eq!(free_path(dir, "a.png", &|_| true), None);

        let real = crate::testdir::TestDir::new("downloads");
        let first = save_new(&real, "a.png", b"one").unwrap();
        let second = save_new(&real, "a.png", b"two").unwrap();
        assert_ne!(first, second);
        assert_eq!(
            std::fs::read(&first).unwrap(),
            b"one",
            "the first is untouched"
        );
        assert_eq!(second.file_name().unwrap(), "a (1).png");
    }
}
