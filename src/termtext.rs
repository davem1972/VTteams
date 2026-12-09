//! Markdown -> styled terminal lines.
//!
//! `termimad` lays Markdown out for a given width (wrapping, lists, tables, code blocks, quotes) and emits
//! ANSI; `ansi_to_lines` turns that into ratatui lines so it can live inside our own scrolling view.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use termimad::crossterm::style::Color as TColor;
use termimad::{Alignment, FmtText, MadSkin};

fn tc(r: u8, g: u8, b: u8) -> TColor {
    TColor::Rgb { r, g, b }
}

/// A skin that matches the dashboard palette (Catppuccin-flavoured, for dark backgrounds).
fn skin() -> MadSkin {
    let mut skin = MadSkin::default_dark();
    let text = tc(205, 214, 244);
    skin.paragraph.set_fg(text);
    skin.bold.set_fg(tc(255, 255, 255));
    skin.italic.set_fg(tc(203, 166, 247));
    skin.strikeout.set_fg(tc(108, 112, 134));
    skin.inline_code.set_fgbg(tc(249, 226, 175), tc(49, 50, 68));
    skin.code_block.set_fgbg(tc(166, 227, 161), tc(30, 30, 46));
    skin.quote_mark.set_fg(tc(148, 226, 213));
    skin.bullet.set_fg(tc(250, 179, 135));
    skin.horizontal_rule.set_fg(tc(88, 91, 112));
    skin.table.set_fg(tc(147, 153, 178));
    let heading = [
        tc(137, 180, 250),
        tc(245, 194, 231),
        tc(148, 226, 213),
        tc(249, 226, 175),
    ];
    for (i, h) in skin.headers.iter_mut().enumerate() {
        h.set_fg(heading[i.min(heading.len() - 1)]);
        h.align = Alignment::Left;
    }
    skin
}

/// termimad's emphasis rules are looser than CommonMark's, which shows up as three glitches: a stray `*` (`2*4 and 3 * 5`,
/// `*.rs and *.toml`) opens an italic run that swallows the text up to the next `*`, `_italic_` / `__bold__` are not
/// recognised at all, and a backslash-escaped `_` (`%AI\_Service`, written by htmd or `plain_to_markdown` to stop a
/// literal underscore in someone's text from being misread, though termimad was never going to) is not unescaped the
/// way `\*` is, so the backslash itself would reach the screen. pulldown-cmark follows CommonMark, so let it say which
/// delimiters really are emphasis: those are rewritten to `*` / `**`, every other `*` is escaped, `\_` (and the `\$`, `\&`,
/// `\[`, `\]` htmd writes) is unescaped,
/// and code, list bullets and rules are left alone.
fn normalize_emphasis(md: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    if !md.contains(['*', '_', '\\']) {
        return md.to_string();
    }
    let mut delims = std::collections::HashSet::new();
    let mut verbatim: Vec<std::ops::Range<usize>> = Vec::new();
    for (event, range) in Parser::new_ext(md, Options::ENABLE_TABLES).into_offset_iter() {
        match event {
            // The element's range spans from its opening delimiter to the end of its closing one.
            Event::Start(Tag::Emphasis) => delims.extend([range.start, range.end - 1]),
            Event::Start(Tag::Strong) => {
                delims.extend([range.start, range.start + 1, range.end - 2, range.end - 1])
            }
            Event::Code(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::Rule
            | Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock) => verbatim.push(range),
            // A `*` bullet is the first character of its item.
            Event::Start(Tag::Item) => verbatim.push(range.start..range.start + 1),
            _ => {}
        }
    }
    // One flag per byte, so each character is checked in one step however many ranges there are.
    let mut inside = vec![false; md.len()];
    for range in &verbatim {
        inside[range.start.min(md.len())..range.end.min(md.len())].fill(true);
    }
    let mut out = String::with_capacity(md.len() + 8);
    let mut chars = md.char_indices();
    while let Some((i, c)) = chars.next() {
        if inside[i] {
            out.push(c);
        } else if c == '\\' {
            // Already escaped: keep the pair as written, with one exception. htmd (reading a Teams
            // message) and `plain_to_markdown` both escape every literal `_`, on the assumption that
            // whatever renders the Markdown will strip the backslash back off, the way termimad does
            // for `\*`. termimad never gives `_` any meaning (see the module doc) and, unlike `*`, does
            // not treat `\_` as an escape sequence either: it shows the backslash. So `%AI\_Service`
            // would otherwise reach the screen with a literal backslash in it; drop it here instead,
            // since termimad was never going to read the underscore as emphasis regardless.
            //
            // In CommonMark a backslash before any ASCII punctuation is an escape, and termimad shows the backslash for
            // all but `*`, `` ` ``, `~`, `|` and `\` itself: a message about "$2.30" would show as "\$2.30" and an
            // agent's "\<MAXSTACK>" with its backslash. So it goes, except where the character would then start
            // something at the head of a line (`#`, `>`, `-`, `+`, a number's `.` or `)`).
            match chars.next() {
                Some((_, next))
                    if next.is_ascii_punctuation()
                        && !matches!(next, '*' | '`' | '~' | '|' | '\\')
                        && !starts_something(out.rsplit('\n').next().unwrap_or(""), next) =>
                {
                    out.push(next);
                }
                Some((_, next)) => {
                    out.push(c);
                    out.push(next);
                }
                None => out.push(c),
            }
        } else if delims.contains(&i) {
            out.push('*');
        } else if c == '*' {
            out.push_str("\\*");
        } else {
            out.push(c);
        }
    }
    out
}

/// A table's delimiter row (`| - | - |`) needs three dashes in each cell: termimad reads a one-dash cell as a list bullet
/// and draws "•" where the rule should be. htmd writes the row as wide as the widest cell, so a table of one-character
/// cells (a spreadsheet's `1 | 2`) comes out that way. pulldown-cmark says where each table is; only its second line is
/// touched, so text that merely looks like a delimiter row, and code, are left alone.
fn widen_table_delimiters(md: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    if !md.contains('|') {
        return md.to_string();
    }
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for (event, range) in Parser::new_ext(md, Options::ENABLE_TABLES).into_offset_iter() {
        if !matches!(event, Event::Start(Tag::Table(_))) {
            continue;
        }
        let mut lines = md[range.clone()].split_inclusive('\n');
        let (Some(first), Some(second)) = (lines.next(), lines.next()) else {
            continue;
        };
        let delimiter = second.trim_end_matches(['\r', '\n']);
        let widened = delimiter
            .split('|')
            .map(|cell| {
                let rule = cell.trim();
                let dashes = rule.chars().filter(|&c| c == '-').count();
                if dashes == 0 || dashes >= 3 || !rule.chars().all(|c| matches!(c, '-' | ':')) {
                    return cell.to_owned();
                }
                let (left, right) = (rule.starts_with(':'), rule.ends_with(':'));
                let rule = format!(
                    "{}{}{}",
                    if left { ":" } else { "" },
                    "-".repeat(3 - usize::from(left) - usize::from(right)),
                    if right { ":" } else { "" }
                );
                cell.replace(cell.trim(), &rule)
            })
            .collect::<Vec<_>>()
            .join("|");
        if widened != delimiter {
            let start = range.start + first.len();
            edits.push((start..start + delimiter.len(), widened));
        }
    }
    let mut out = md.to_string();
    for (range, text) in edits.into_iter().rev() {
        out.replace_range(range, &text);
    }
    out
}

/// Stands for the space of padding inside a table cell until the lines are drawn: termimad trims every space (and every
/// other white space) from a cell, so a real one would not survive, but this counts as a character of the column's
/// width. Plane 15 private use, like the other markers, so it is not a character anyone types.
const CELL_PAD: char = '\u{F0005}';

/// The cells of the table row `line` with [`CELL_PAD`] on each side of the ones that hold something, so a column has
/// room between its text and the rules, as the Markdown source has. A pipe after a backslash is part of its cell.
fn pad_row(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 8);
    let (mut cell_start, mut escaped) = (0, false);
    let flush = |out: &mut String, cell: &str| {
        if cell.trim().is_empty() {
            out.push_str(cell);
        } else {
            let lead = cell.len() - cell.trim_start().len();
            let end = cell.trim_end().len();
            out.push_str(&cell[..lead]);
            out.push(CELL_PAD);
            out.push_str(&cell[lead..end]);
            out.push(CELL_PAD);
            out.push_str(&cell[end..]);
        }
    };
    for (at, c) in line.char_indices() {
        if c == '|' && !escaped {
            flush(&mut out, &line[cell_start..at]);
            out.push('|');
            cell_start = at + 1;
        }
        escaped = c == '\\' && !escaped;
    }
    flush(&mut out, &line[cell_start..]);
    out
}

/// `md` with [`CELL_PAD`] around the text of every table cell. A table inside a quote is left alone, since its rows
/// start with the quote's mark and not a cell; the delimiter row is not a row of cells.
fn pad_table_cells(md: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    if !md.contains('|') {
        return md.to_string();
    }
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for (event, range) in Parser::new_ext(md, Options::ENABLE_TABLES).into_offset_iter() {
        if !matches!(event, Event::Start(Tag::Table(_))) {
            continue;
        }
        let table = &md[range.clone()];
        if table.lines().any(|l| l.trim_start().starts_with('>')) {
            continue;
        }
        let padded: String = table
            .split_inclusive('\n')
            .enumerate()
            .map(|(i, line)| {
                let text = line.trim_end_matches(['\r', '\n']);
                if i == 1 {
                    line.to_owned()
                } else {
                    format!("{}{}", pad_row(text), &line[text.len()..])
                }
            })
            .collect();
        edits.push((range, padded));
    }
    let mut out = md.to_string();
    for (range, text) in edits.into_iter().rev() {
        out.replace_range(range, &text);
    }
    out
}

/// Whether `next`, written after `line_so_far` (the text of its line up to it), would start a heading, a quote, a list
/// item or a numbered one if it lost its backslash.
fn starts_something(line_so_far: &str, next: char) -> bool {
    match next {
        '#' | '>' | '-' | '+' => line_so_far.chars().all(|c| c == ' '),
        '.' | ')' => {
            let digits = line_so_far.trim_start();
            !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
        }
        _ => false,
    }
}

/// Lay out `md` for `width` columns and return styled lines.
pub fn render_markdown(md: &str, width: usize) -> Vec<Line<'static>> {
    // crossterm drops colour codes when stdout is not a terminal (tests, `--dump`, pipes). We parse the codes
    // ourselves rather than print them, so always emit them.
    termimad::crossterm::style::force_color_output(true);
    let skin = skin();
    let md = normalize_emphasis(&pad_table_cells(&widen_table_delimiters(md)));
    let text = FmtText::from(&skin, &md, Some(width.max(10)));
    let mut lines = ansi_to_lines(&text.to_string());
    for span in lines.iter_mut().flat_map(|line| line.spans.iter_mut()) {
        if span.content.contains(CELL_PAD) {
            span.content = span.content.replace(CELL_PAD, " ").into();
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// ANSI SGR parsing
// ---------------------------------------------------------------------------

fn basic_color(n: u32, bright: bool) -> Color {
    match (n, bright) {
        (0, false) => Color::Black,
        (1, false) => Color::Red,
        (2, false) => Color::Green,
        (3, false) => Color::Yellow,
        (4, false) => Color::Blue,
        (5, false) => Color::Magenta,
        (6, false) => Color::Cyan,
        (7, false) => Color::Gray,
        (0, true) => Color::DarkGray,
        (1, true) => Color::LightRed,
        (2, true) => Color::LightGreen,
        (3, true) => Color::LightYellow,
        (4, true) => Color::LightBlue,
        (5, true) => Color::LightMagenta,
        (6, true) => Color::LightCyan,
        _ => Color::White,
    }
}

/// Reads the colour that follows a 38/48 code: `5;n` (256-colour) or `2;r;g;b` (truecolour).
fn extended_color(params: &[u32], i: &mut usize) -> Option<Color> {
    match params.get(*i + 1)? {
        5 => {
            let n = *params.get(*i + 2)?;
            *i += 2;
            Some(Color::Indexed(n as u8))
        }
        2 => {
            let (r, g, b) = (
                *params.get(*i + 2)?,
                *params.get(*i + 3)?,
                *params.get(*i + 4)?,
            );
            *i += 4;
            Some(Color::Rgb(r as u8, g as u8, b as u8))
        }
        _ => None,
    }
}

fn apply_sgr(style: &mut Style, params: &[u32]) {
    let mut i = 0;
    while i < params.len() {
        match params[i] {
            0 => *style = Style::default(),
            1 => *style = style.add_modifier(Modifier::BOLD),
            2 => *style = style.add_modifier(Modifier::DIM),
            3 => *style = style.add_modifier(Modifier::ITALIC),
            4 => *style = style.add_modifier(Modifier::UNDERLINED),
            7 => *style = style.add_modifier(Modifier::REVERSED),
            9 => *style = style.add_modifier(Modifier::CROSSED_OUT),
            22 => *style = style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => *style = style.remove_modifier(Modifier::ITALIC),
            24 => *style = style.remove_modifier(Modifier::UNDERLINED),
            27 => *style = style.remove_modifier(Modifier::REVERSED),
            29 => *style = style.remove_modifier(Modifier::CROSSED_OUT),
            n @ 30..=37 => style.fg = Some(basic_color(n - 30, false)),
            n @ 90..=97 => style.fg = Some(basic_color(n - 90, true)),
            n @ 40..=47 => style.bg = Some(basic_color(n - 40, false)),
            n @ 100..=107 => style.bg = Some(basic_color(n - 100, true)),
            39 => style.fg = None,
            49 => style.bg = None,
            38 => {
                if let Some(c) = extended_color(params, &mut i) {
                    style.fg = Some(c);
                }
            }
            48 => {
                if let Some(c) = extended_color(params, &mut i) {
                    style.bg = Some(c);
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// Convert a string containing ANSI SGR escapes into ratatui lines. Non-colour escapes are dropped.
pub fn ansi_to_lines(s: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut style = Style::default();
    for raw in s.split('\n') {
        let raw = raw.trim_end_matches('\r');
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut buf = String::new();
        let mut chars = raw.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\x1b' {
                buf.push(c);
                continue;
            }
            if chars.peek() != Some(&'[') {
                continue;
            }
            chars.next();
            let mut body = String::new();
            let mut fin = None;
            for ch in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&ch) {
                    fin = Some(ch);
                    break;
                }
                body.push(ch);
            }
            if fin == Some('m') {
                if !buf.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut buf), style));
                }
                let params: Vec<u32> = if body.is_empty() {
                    vec![0]
                } else {
                    body.split([';', ':'])
                        .map(|p| p.parse().unwrap_or(0))
                        .collect()
                };
                apply_sgr(&mut style, &params);
            }
        }
        if !buf.is_empty() {
            spans.push(Span::styled(buf, style));
        }
        lines.push(Line::from(spans));
    }
    // A trailing newline in the input produces one empty final line; drop it.
    if lines.last().is_some_and(|l| l.spans.is_empty()) {
        lines.pop();
    }
    lines
}

#[cfg(test)]
mod tests {
    #[test]
    fn emphasis_of_a_hostile_message_is_normalised_in_linear_time() {
        // Thousands of code spans, each of which the normaliser must step over, between underscores.
        let hostile = "_a `x` ".repeat(20_000 / 7);
        let started = std::time::Instant::now();
        let out = normalize_emphasis(&hostile);
        assert!(out.contains("`x`"));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }
    use super::*;

    fn text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn parses_basic_and_truecolor_sgr() {
        let lines = ansi_to_lines("\x1b[1;38;2;10;20;30mhi\x1b[0m plain\n\x1b[48;5;200mx\x1b[0m");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].spans[0].content, "hi");
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Rgb(10, 20, 30)));
        assert!(
            lines[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(lines[0].spans[1].content, " plain");
        assert_eq!(lines[0].spans[1].style, Style::default());
        assert_eq!(lines[1].spans[0].style.bg, Some(Color::Indexed(200)));
    }

    #[test]
    fn style_carries_across_lines_and_unknown_escapes_are_dropped() {
        let lines = ansi_to_lines("\x1b[3mone\ntwo\x1b[2K\x1b[0m");
        assert!(
            lines[1].spans[0]
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert_eq!(text(&lines[1]), "two");
    }

    #[test]
    fn renders_markdown_structure_within_the_width() {
        let md = "# Title\n\nSome **bold** text that is long enough to need wrapping when the width is narrow.\n\n* one\n* two\n\n> quoted\n\n```\ncode here\n```";
        let lines = render_markdown(md, 30);
        let joined: Vec<String> = lines.iter().map(text).collect();
        let all = joined.join("\n");
        assert!(
            all.contains("Title")
                && all.contains("bold")
                && all.contains("code here")
                && all.contains("quoted"),
            "{all}"
        );
        assert!(
            all.contains('•') || all.contains('*'),
            "bullets rendered: {all}"
        );
        for l in &joined {
            assert!(
                l.chars().count() <= 30,
                "line too wide ({}): {l:?}",
                l.chars().count()
            );
        }
        // Escape codes must not leak through as text.
        assert!(!all.contains('\x1b'));
    }

    /// (text, italic, bold) for every span, so tests can check what is emphasised.
    fn runs(md: &str) -> Vec<(String, bool, bool)> {
        render_markdown(md, 80)
            .iter()
            .flat_map(|l| l.spans.iter())
            .map(|s| {
                (
                    s.content.to_string(),
                    s.style.add_modifier.contains(Modifier::ITALIC),
                    s.style.add_modifier.contains(Modifier::BOLD),
                )
            })
            .collect()
    }

    fn italic_text(md: &str) -> String {
        runs(md)
            .into_iter()
            .filter(|(_, i, _)| *i)
            .map(|(t, _, _)| t)
            .collect()
    }

    fn plain(md: &str) -> String {
        runs(md).into_iter().map(|(t, _, _)| t).collect()
    }

    #[test]
    fn real_emphasis_still_works() {
        assert_eq!(italic_text("an *italic* word"), "italic");
        assert_eq!(italic_text("***both*** end"), "both");
        assert!(
            runs("***both***")
                .iter()
                .any(|(t, i, b)| t == "both" && *i && *b)
        );
        assert_eq!(italic_text("snake_case_name stays plain"), "");
    }

    #[test]
    fn stray_asterisks_do_not_start_runaway_italics() {
        for md in [
            "a * b * c and 2*4 and 3 * 5",
            "globs like *.rs and *.toml here",
            "*never closed and a lone * here",
        ] {
            assert_eq!(italic_text(md), "", "{md:?}");
        }
        // And the asterisks are still shown.
        assert_eq!(
            plain("a * b * c and 2*4 and 3 * 5"),
            "a * b * c and 2*4 and 3 * 5"
        );
        assert_eq!(
            plain("globs like *.rs and *.toml here"),
            "globs like *.rs and *.toml here"
        );
    }

    #[test]
    fn underscore_emphasis_is_recognised() {
        assert_eq!(italic_text("_under_ and __strong__"), "under");
        assert!(
            runs("__strong__")
                .iter()
                .any(|(t, _, b)| t == "strong" && *b)
        );
        assert_eq!(plain("_under_ and __strong__"), "under and strong");
    }

    #[test]
    fn parenthesised_underscore_notes_are_italic() {
        // The shape LLM output commonly uses for asides: `_(note)_`.
        assert_eq!(italic_text("_(searching the web)_"), "(searching the web)");
        assert_eq!(
            italic_text("Done. _(3 results, 1.2s)_ Next line."),
            "(3 results, 1.2s)"
        );
        assert_eq!(plain("Done. _(3 results)_"), "Done. (3 results)");
    }

    #[test]
    fn code_bullets_rules_and_author_escapes_are_left_alone() {
        assert_eq!(plain("`2*3*4` and `_x_`"), "2*3*4 and _x_");
        assert!(
            plain("```\nlet a = 2*3*4;\nlet b = _x_;\n```").contains("2*3*4")
                && plain("```\nlet b = _x_;\n```").contains("_x_")
        );
        let bullets = render_markdown("* one\n* two *em*\n\n---\n\n***", 40);
        let text: Vec<String> = bullets.iter().map(text).collect();
        assert!(
            text.iter().filter(|l| l.contains('•')).count() == 2,
            "{text:?}"
        );
        assert_eq!(italic_text("* one\n* two *em*"), "em");
        assert_eq!(
            plain("escaped \\*lit\\* and a\\*b"),
            "escaped *lit* and a*b"
        );
    }

    #[test]
    fn a_backslash_escaped_underscore_shows_no_backslash() {
        // htmd and `plain_to_markdown` escape every literal `_`; termimad does not unescape `\_` the
        // way it does `\*`, so without this the backslash itself would reach the screen.
        assert_eq!(
            plain(r"%AI\_Service and %AI\_Keys"),
            "%AI_Service and %AI_Keys"
        );
        // A code span or block is someone's literal text and is left exactly as written.
        assert_eq!(plain(r"`a\_b`"), r"a\_b");
        assert!(plain("```\nlet a = x\\_y;\n```").contains(r"x\_y"));
    }

    #[test]
    fn a_table_of_one_character_cells_gets_a_rule_not_bullets() {
        let shown = |md: &str| {
            render_markdown(md, 40)
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|s| s.content.to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        for md in [
            "| a | b |\n| - | - |\n| 1 | 2 |",
            "| a | b |\n|:-:|-:|\n| 1 | 2 |",
            "| a | b |\n| -- | - |\n| 1 | 2 |",
        ] {
            let table = shown(md);
            assert!(!table.contains('•'), "{md:?}: {table}");
            assert!(table.contains('─'), "{md:?}: {table}");
        }
        // Wider cells, text that only looks like a rule, and code are left as they are.
        assert_eq!(
            widen_table_delimiters("| aaa | bbb |\n| --- | :-: |\n| 1 | 2 |"),
            "| aaa | bbb |\n| --- | :-: |\n| 1 | 2 |"
        );
        assert_eq!(
            widen_table_delimiters("just text\n- | -"),
            "just text\n- | -"
        );
        assert_eq!(
            widen_table_delimiters("```\n| a |\n| - |\n```"),
            "```\n| a |\n| - |\n```"
        );
        // Alignment colons stay, and the row stays a rule.
        assert_eq!(
            widen_table_delimiters("| a | b |\n|:-|-:|\n| 1 | 2 |"),
            "| a | b |\n|:--|--:|\n| 1 | 2 |"
        );
    }

    fn drawn(md: &str, width: usize) -> Vec<String> {
        render_markdown(md, width)
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.to_string()).collect())
            .collect()
    }

    #[test]
    fn a_column_is_drawn_aligned_the_way_the_rule_row_says_with_room_around_its_text() {
        let rows = drawn(
            "| Name | Amount | Mid |\n|:--|--:|:-:|\n| a | 1,234,567 | xxxxxxxxx |\n| bbbb | 89 | y |",
            60,
        );
        assert!(
            rows[2].contains("│ a    │ 1,234,567 │ xxxxxxxxx │"),
            "{rows:?}"
        );
        assert!(
            rows[3].contains("│ bbbb │        89 │     y     │"),
            "{rows:?}"
        );
        assert!(!rows.iter().any(|r| r.contains(CELL_PAD)), "{rows:?}");
    }

    #[test]
    fn a_cell_with_a_pipe_in_it_or_nothing_or_a_quote_around_the_table_is_padded_only_where_it_can_be()
     {
        // An escaped pipe stays inside its cell, and an empty cell stays empty.
        let rows = drawn("| a \\| b | c |\n|---|---|\n| | d |", 60);
        assert!(rows[0].contains("│ a | b │ c │"), "{rows:?}");
        assert!(rows[2].contains("│       │ d │"), "{rows:?}");
        // A table in a quote is drawn as it was.
        let quoted = pad_table_cells("> | a | b |\n> |---|---|\n> | 1 | 2 |");
        assert!(!quoted.contains(CELL_PAD), "{quoted}");
        // Text that is not a table is not touched, and neither is a table's delimiter row.
        assert_eq!(pad_table_cells("a | b"), "a | b");
        let table = pad_table_cells("| a |\n|:-:|\n| b |");
        assert_eq!(table.replace(CELL_PAD, "_"), "| _a_ |\n|:-:|\n| _b_ |");
    }

    /// A directory tree is box-drawing characters in a fence, and a message may use one in a sentence. Neither is a table
    /// that has been drawn already: the fence closes, what follows it shows, and emphasis next to the line still works.
    #[test]
    fn box_drawing_characters_in_a_fence_or_in_prose_change_nothing_around_them() {
        let md = "before\n\n```\nproject/\n├── src\n│   └── main.rs\n└── Cargo.toml\n```\n\nafter **bold**\n\nUse ─ for lines and **bold**";
        let lines = render_markdown(md, 60)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|s| s.content.to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        let text = lines.join("\n");
        for wanted in [
            "before",
            "project/",
            "├── src",
            "└── Cargo.toml",
            "after bold",
            "Use ─ for lines and bold",
        ] {
            assert!(text.contains(wanted), "{wanted:?} in:\n{text}");
        }
        assert!(!text.contains("```") && !text.contains("**"), "{text}");
    }
    #[test]
    fn a_backslash_before_any_punctuation_is_an_escape_and_shows_no_backslash() {
        // What an agent writes to keep `<MAXSTACK>` from being read as a tag.
        assert_eq!(
            plain(r"error handler registration in case of \<MAXSTACK>"),
            "error handler registration in case of <MAXSTACK>"
        );
        for c in "!\"%'(),/:;<=?@^{}".chars() {
            assert_eq!(plain(&format!(r"a \{c} b")), format!("a {c} b"), "{c}");
        }
        // At the head of a line the character would start something, so it keeps its backslash there.
        assert_eq!(plain(r"\# not a heading"), r"\# not a heading");
        assert_eq!(plain(r"\- not a list"), r"\- not a list");
        assert_eq!(plain(r"\> not a quote"), r"\> not a quote");
        assert_eq!(plain(r"1\. not a list"), r"1\. not a list");
        // Mid-line they are plain characters.
        assert_eq!(plain(r"issue \#42, a \- b, 3\.5"), "issue #42, a - b, 3.5");
        // The ones termimad handles itself are left to it, and code is left as written.
        assert_eq!(plain(r"\*not bold\* and a\|b"), "*not bold* and a|b");
        assert_eq!(plain(r"`\<x>`"), r"\<x>");
    }

    #[test]
    fn the_other_characters_htmd_escapes_show_no_backslash_either() {
        // A message about money, an ampersand and brackets, as htmd writes it.
        assert_eq!(
            plain(r"about \$2.30 for R\&D \[draft\]"),
            "about $2.30 for R&D [draft]"
        );
        // An escaped backslash stays one, and code is left as written.
        assert_eq!(plain(r"a \\ b"), r"a \ b");
        assert_eq!(plain(r"`\$x`"), r"\$x");
        // Through the whole path from a Teams message.
        let md = crate::convert::html_to_markdown("<p>that's about $2.30</p>", "me");
        assert_eq!(plain(&md), "that's about $2.30");
    }
    #[test]
    fn headings_are_styled_not_plain() {
        let lines = render_markdown("# Hello", 40);
        let span = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.contains("Hello"))
            .expect("heading text");
        assert!(span.style.fg.is_some(), "heading should be coloured");
    }
}
