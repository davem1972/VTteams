//! The assistant transcript as the lines drawn for it.
//!
//! Agent text is Markdown, so it goes through the same renderer as a Teams message (`render::render_body`: lists, code
//! cards, links, emphasis). The lines are laid out in `ui::prepare` and only read when drawing, and each row is kept
//! between frames, so a streaming reply lays out the one row that grew and nothing else.
//!
//! Everything here is text an agent chose, so it is cleaned on the way in (`Transcript`), loses the private-use marker
//! range that `inline_style` uses, and never loads a picture: no URL counts as fetchable, so an image is only listed.

use crate::agent::link::ToolStatus;
use crate::agent::transcript::{Row, RowKind};
use crate::inline_style;
use crate::render::{self, Ctx};
use crate::theme::{ACCENT, DIM, ERR, OK, SUBTLE, TEXT};
use crate::transcript::{BlockItem, OverlayBlock};
use chrono::{DateTime, Local, Utc};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Columns taken by a row's label (` Agent   `), and by the indent of the lines under it.
const LABEL_WIDTH: usize = 9;

fn row_lines(
    row: &Row,
    width: usize,
    ctx: &Ctx<'_>,
    spinner: usize,
    user_label: &str,
    time: Option<DateTime<Utc>>,
) -> Vec<Line<'static>> {
    if row.kind == RowKind::Tool {
        return vec![tool_line(row, width, spinner)];
    }
    let (label, label_style) = match row.kind {
        RowKind::User => (user_label, Style::new().fg(ACCENT).bold()),
        RowKind::Assistant => ("Agent", Style::new().fg(TEXT).bold()),
        RowKind::Thought => ("Thought", Style::new().fg(DIM).italic()),
        RowKind::Tool => unreachable!("handled above"),
    };
    let body_width = width.saturating_sub(LABEL_WIDTH).max(16);
    let markdown = inline_style::strip(&row.text);
    let mut body = render::render_body(&markdown, body_width, ctx).lines;
    if body.is_empty() {
        body.push(Line::default());
    }
    // The time goes in the margin under the label, as a message's goes on the right of its first line; a row of one
    // line has no margin under it, so there it goes at the right if it fits.
    let time = time
        .filter(|_| row.kind != RowKind::Thought)
        .map(|time| time.with_timezone(&Local).format("%H:%M").to_string());
    let single = body.len() == 1;
    body.into_iter()
        .enumerate()
        .map(|(index, mut line)| {
            if row.kind == RowKind::Thought {
                for span in &mut line.spans {
                    span.style = span.style.fg(DIM).italic();
                }
            }
            let prefix = match (index, &time) {
                (0, _) => Span::styled(format!(" {label:<7} "), label_style),
                (1, Some(time)) => Span::styled(format!(" {time:<7} "), Style::new().fg(DIM)),
                _ => Span::raw(" ".repeat(LABEL_WIDTH)),
            };
            line.spans.insert(0, prefix);
            if single && let Some(time) = &time {
                let used: usize = line
                    .spans
                    .iter()
                    .map(|span| unicode_width::UnicodeWidthStr::width(span.content.as_ref()))
                    .sum();
                let room = width.saturating_sub(used);
                if room > time.len() {
                    line.spans.push(Span::raw(" ".repeat(room - time.len())));
                    line.spans
                        .push(Span::styled(time.clone(), Style::new().fg(DIM)));
                }
            }
            line
        })
        .collect()
}

/// Columns the overlay's bar and its space take in front of every line.
const OVERLAY_BAR: usize = 2;

/// The turns of an assistant transcript as blocks to show among a chat's messages (see [`OverlayBlock`]): one block
/// for each turn, set apart by a dotted bar down its left side and by its prompt being labelled "Prompt", so that it
/// is plain at a glance that it is not part of the conversation. A turn goes where `time_of` says it began; one with no
/// known time goes at `unknown`, the end. Rows are cleaned and laid out as in the assistant transcript.
pub fn overlay_blocks(
    rows: &[Row],
    time_of: &dyn Fn(u64, RowKind) -> Option<DateTime<Utc>>,
    unknown: DateTime<Utc>,
    width: usize,
    spinner: usize,
    ctx: &Ctx<'_>,
) -> Vec<OverlayBlock> {
    let inner = width.saturating_sub(OVERLAY_BAR).max(1);
    let mut blocks: Vec<OverlayBlock> = Vec::new();
    let mut turn = None;
    for row in rows {
        if turn != Some(row.turn) {
            turn = Some(row.turn);
            blocks.push(OverlayBlock {
                at: time_of(row.turn, RowKind::User).unwrap_or(unknown),
                lines: Vec::new(),
                items: Vec::new(),
            });
        }
        let Some(block) = blocks.last_mut() else {
            continue;
        };
        let time = time_of(row.turn, row.kind);
        let first = block.lines.len();
        for mut line in row_lines(row, inner, ctx, spinner, "Prompt", time) {
            line.spans
                .insert(0, Span::styled("┆ ", Style::new().fg(ACCENT)));
            block.lines.push(line);
        }
        // What the person said and what the agent answered can be selected and copied; its tool calls and thoughts cannot.
        if matches!(row.kind, RowKind::User | RowKind::Assistant) && block.lines.len() > first {
            block.items.push(BlockItem {
                first,
                last: block.lines.len() - 1,
                text: inline_style::strip(&row.text),
                prompt: row.kind == RowKind::User,
            });
        }
    }
    // Turns are in order already, but a time that is out of order (a clock that went back) must not break the merge.
    blocks.sort_by_key(|block| block.at);
    blocks
}

/// Draw the blocks of an assistant that is asleep in the quiet colour, bar and text alike: still readable, plainly not
/// running.
pub fn grey(blocks: &mut [OverlayBlock]) {
    for block in blocks {
        for line in &mut block.lines {
            for span in &mut line.spans {
                span.style = span.style.fg(DIM);
            }
        }
    }
}

/// What [`overlay_blocks`] is made from, short of laying it out: it changes when a turn's rows, their progress or the
/// times do. It is never zero, so zero can mean "no overlay".
pub fn overlay_key(
    rows: &[Row],
    time_of: &dyn Fn(u64, RowKind) -> Option<DateTime<Utc>>,
    spinner: usize,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    for row in rows {
        let status = match row.status {
            None => 0u8,
            Some(ToolStatus::Pending) => 1,
            Some(ToolStatus::InProgress) => 2,
            Some(ToolStatus::Completed) => 3,
            Some(ToolStatus::Failed) => 4,
        };
        (
            row.turn,
            row.kind,
            status,
            &row.text,
            time_of(row.turn, row.kind),
        )
            .hash(&mut hasher);
        let running = matches!(
            row.status,
            None | Some(ToolStatus::Pending | ToolStatus::InProgress)
        );
        if row.kind == RowKind::Tool && running {
            spinner.hash(&mut hasher);
        }
    }
    hasher.finish() | 1
}

/// One quiet line for a tool call: a spinner while it runs, a tick or a cross when it has finished.
fn tool_line(row: &Row, width: usize, spinner: usize) -> Line<'static> {
    let (mark, mark_style) = match row.status {
        Some(ToolStatus::Completed) => ("✓", Style::new().fg(OK)),
        Some(ToolStatus::Failed) => ("✗", Style::new().fg(ERR)),
        Some(ToolStatus::Pending | ToolStatus::InProgress) | None => (
            crate::theme::SPINNER[spinner % crate::theme::SPINNER.len()],
            Style::new().fg(SUBTLE),
        ),
    };
    let room = width.saturating_sub(LABEL_WIDTH + 2);
    let title = row.text.chars().take(room).collect::<String>();
    Line::from(vec![
        Span::raw(" ".repeat(LABEL_WIDTH - 2)),
        Span::styled(mark, mark_style),
        Span::styled(format!(" {title}"), Style::new().fg(DIM)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imgart::ImgMode;
    use crate::render::ImageStore;

    fn plain(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    fn row(kind: RowKind, text: &str) -> Row {
        Row {
            turn: 1,
            kind,
            text: text.into(),
            status: None,
        }
    }

    fn with_ctx<T>(run: impl FnOnce(&Ctx<'_>) -> T) -> T {
        let images = ImageStore::default();
        let ctx = Ctx {
            images: &images,
            mode: ImgMode::Off,
            spinner: "⠋",
            fetchable: &|_| false,
            keymap: crate::editor::Keymap::Standard,
        };
        run(&ctx)
    }

    /// Every line of every block the rows make, as drawn.
    fn lines_of(rows: &[Row], width: usize, ctx: &Ctx<'_>) -> Vec<Line<'static>> {
        overlay_blocks(rows, &|_, _| None, Utc::now(), width, 0, ctx)
            .into_iter()
            .flat_map(|block| block.lines)
            .collect()
    }

    #[test]
    fn markdown_is_rendered_not_shown_as_markup() {
        let text = plain(&with_ctx(|ctx| {
            lines_of(
                &[row(
                    RowKind::Assistant,
                    "The last build was **111.0**.\n\n- first\n- second",
                )],
                80,
                ctx,
            )
        }))
        .join("\n");
        assert!(!text.contains("**"), "{text}");
        assert!(text.contains("111.0"), "{text}");
        assert!(text.contains("Agent"), "{text}");
        assert!(text.contains("first") && text.contains("second"), "{text}");
    }

    #[test]
    fn a_code_block_is_drawn_as_a_card() {
        let lines = with_ctx(|ctx| {
            lines_of(
                &[row(RowKind::Assistant, "```rust\nfn main() {}\n```")],
                60,
                ctx,
            )
        });
        let text = plain(&lines).join("\n");
        assert!(text.contains("fn main"), "{text}");
        assert!(!text.contains("```"), "{text}");
    }

    #[test]
    fn an_image_is_listed_and_never_fetched() {
        let text = plain(&with_ctx(|ctx| {
            lines_of(
                &[row(
                    RowKind::Assistant,
                    "![tracker](https://tracker.invalid/p.png)",
                )],
                80,
                ctx,
            )
        }))
        .join("\n");
        assert!(text.contains("not loaded"), "{text}");
    }

    #[test]
    fn text_with_the_private_use_markers_cannot_forge_styling() {
        let hostile = format!("{}forged{}", '\u{e000}', '\u{f8ff}');
        let lines = with_ctx(|ctx| lines_of(&[row(RowKind::Assistant, &hostile)], 80, ctx));
        let text = plain(&lines).join("\n");
        assert!(text.contains("forged"), "{text}");
        assert!(
            !text.chars().any(|c| ('\u{e000}'..='\u{f8ff}').contains(&c)),
            "{text:?}"
        );
    }

    #[test]
    fn a_running_tool_is_one_line_with_a_spinner_and_a_finished_one_a_tick() {
        with_ctx(|ctx| {
            let mut tool = row(RowKind::Tool, "Read chats");
            tool.status = Some(ToolStatus::InProgress);
            let running = plain(&lines_of(std::slice::from_ref(&tool), 80, ctx)).join("\n");
            assert!(
                running.contains("Read chats") && !running.contains('✓'),
                "{running}"
            );
            tool.status = Some(ToolStatus::Completed);
            let done = plain(&lines_of(std::slice::from_ref(&tool), 80, ctx)).join("\n");
            assert!(done.contains("✓ Read chats"), "{done}");
        });
    }

    #[test]
    fn every_row_takes_at_least_one_line_and_none_is_wider_than_the_screen() {
        with_ctx(|ctx| {
            let long = "word ".repeat(200);
            let lines = lines_of(
                &[
                    row(RowKind::User, &long),
                    row(RowKind::Thought, ""),
                    row(RowKind::Assistant, &long),
                ],
                50,
                ctx,
            );
            for line in &lines {
                let width: usize = line
                    .spans
                    .iter()
                    .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                    .sum();
                assert!(width <= 50, "{width}: {line:?}");
            }
            assert!(lines.len() >= 3);
        });
    }

    #[test]
    fn each_turn_is_a_block_at_its_time_set_apart_by_a_bar_and_a_prompt_label() {
        let at = |minutes: i64| Some(Utc::now() - chrono::Duration::minutes(minutes));
        let (first, second) = (at(30), at(10));
        let rows = [
            Row {
                turn: 1,
                ..row(RowKind::User, "first question")
            },
            Row {
                turn: 1,
                ..row(RowKind::Assistant, "first answer")
            },
            Row {
                turn: 2,
                ..row(RowKind::User, "second question")
            },
        ];
        let time_of = |turn: u64, _: RowKind| match turn {
            1 => first,
            2 => second,
            _ => None,
        };
        let blocks = with_ctx(|ctx| overlay_blocks(&rows, &time_of, Utc::now(), 60, 0, ctx));
        assert_eq!(blocks.len(), 2);
        assert_eq!(Some(blocks[0].at), first);
        assert_eq!(Some(blocks[1].at), second);
        let shown = plain(&blocks[0].lines).join("\n");
        assert!(
            shown.contains("Prompt") && shown.contains("first answer"),
            "{shown}"
        );
        assert!(
            !shown.contains("You"),
            "the prompt is not mistaken for a message of yours: {shown}"
        );
        assert!(
            blocks[0]
                .lines
                .iter()
                .all(|line| line.spans[0].content == "┆ "),
            "{shown}"
        );
        // A turn with no known time goes at the given fallback, and the blocks stay in time order whatever the rows.
        let unknown = Utc::now();
        let blocks = with_ctx(|ctx| {
            overlay_blocks(
                &rows,
                &|turn, _| if turn == 1 { None } else { second },
                unknown,
                60,
                0,
                ctx,
            )
        });
        assert_eq!(blocks[0].at, second.unwrap());
        assert_eq!(blocks[1].at, unknown);
    }

    #[test]
    fn a_cell_shows_its_time_under_its_label_or_at_the_right_when_it_has_one_line() {
        let when = DateTime::parse_from_rfc3339("2026-11-30T14:18:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let shown = when.with_timezone(&Local).format("%H:%M").to_string();
        let show = |rows: &[Row]| {
            with_ctx(|ctx| {
                plain(
                    &overlay_blocks(rows, &|_, _| Some(when), Utc::now(), 60, 0, ctx)
                        .into_iter()
                        .flat_map(|block| block.lines)
                        .collect::<Vec<_>>(),
                )
            })
        };
        // Several lines: the time is in the margin on the second one, below "Prompt".
        let many = show(&[row(RowKind::User, "first line\n\nsecond paragraph")]);
        assert!(
            many[0].contains("Prompt") && !many[0].contains(&shown),
            "{many:?}"
        );
        assert!(many[1].contains(&shown), "{many:?}");
        assert!(
            many[1].starts_with(&format!("┆  {shown}")),
            "in the margin: {many:?}"
        );
        // One line: nothing below it, so the time is at the right edge.
        let one = show(&[row(RowKind::Assistant, "short")]);
        assert_eq!(one.len(), 1, "{one:?}");
        assert!(one[0].trim_end().ends_with(&shown), "{one:?}");
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(one[0].as_str()),
            60,
            "{one:?}"
        );
        // A line with no room left for it goes without, rather than being cut.
        let full = show(&[row(RowKind::Assistant, &"x".repeat(49))]);
        assert!(!full[0].contains(&shown), "{full:?}");
        // No time known, none shown; a tool call and a thought never have one.
        let none = with_ctx(|ctx| lines_of(&[row(RowKind::Assistant, "short")], 60, ctx));
        assert!(!plain(&none)[0].contains(':'), "{none:?}");
        let tool = show(&[row(RowKind::Tool, "Read")]);
        assert!(!tool[0].contains(&shown), "{tool:?}");
        let thought = show(&[row(RowKind::Thought, "hmm")]);
        assert!(!thought[0].contains(&shown), "{thought:?}");
    }
    #[test]
    fn the_overlay_key_follows_the_rows_progress_and_times_and_is_never_zero() {
        let none = |_: u64, _: RowKind| None;
        let mut rows = vec![row(RowKind::User, "q"), row(RowKind::Assistant, "one")];
        let base = overlay_key(&rows, &none, 0);
        assert_ne!(base, 0);
        assert_eq!(
            base,
            overlay_key(&rows, &none, 3),
            "no tool, so no spinner in it"
        );
        rows[1].text.push_str(" two");
        let grown = overlay_key(&rows, &none, 0);
        assert_ne!(base, grown, "a reply that grows");
        let mut same_length = rows.clone();
        same_length[1].text = "xyz".into();
        assert_ne!(
            overlay_key(&same_length, &none, 0),
            overlay_key(
                &[row(RowKind::User, "q"), row(RowKind::Assistant, "one")],
                &none,
                0
            ),
            "a reply of the same length and a different text"
        );
        assert_eq!(
            same_length[1].text.len(),
            row(RowKind::Assistant, "one").text.len()
        );
        assert_ne!(
            grown,
            overlay_key(&rows, &|_, _| Some(Utc::now()), 0),
            "a time that arrives"
        );
        let mut tool = row(RowKind::Tool, "Read");
        tool.status = Some(ToolStatus::InProgress);
        let running = [tool.clone()];
        assert_ne!(
            overlay_key(&running, &none, 0),
            overlay_key(&running, &none, 1),
            "a running call spins"
        );
        tool.status = Some(ToolStatus::Completed);
        let finished = [tool];
        assert_eq!(
            overlay_key(&finished, &none, 0),
            overlay_key(&finished, &none, 1),
            "a finished one stands still, so the chat is not laid out again for it"
        );
    }
}
