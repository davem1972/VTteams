//! Minimal, modal geometry and state for an ACP permission request.

use super::{PermissionOptionKind, PermissionRequest, RequestHandle, SessionId};
use ratatui::layout::Rect;
use std::time::Instant;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The one reverse request the permission dialog is currently showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPermission {
    /// Local session that issued the request.
    pub session: SessionId,
    /// Opaque handle returned unchanged with the user's answer.
    pub request: RequestHandle,
    /// The exact choices advertised by the peer.
    pub permission: PermissionRequest,
    /// Currently highlighted option, or none until the user selects one.
    pub selected: Option<usize>,
}

/// Display the advertised option name alongside its protocol decision kind.
pub fn permission_option_label(option: &super::PermissionOption) -> String {
    let kind = match option.kind {
        PermissionOptionKind::AllowOnce => "allow once",
        PermissionOptionKind::AllowAlways => "allow always",
        PermissionOptionKind::RejectOnce => "reject once",
        PermissionOptionKind::RejectAlways => "reject always",
        PermissionOptionKind::Unknown => "unknown kind",
    };
    format!("{} [{kind}]", teams_client::clean(&option.name))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PreviewCoverage {
    key: Option<Box<PreviewCoverageKey>>,
    /// Number of rows in the contiguous prefix starting at row zero that were displayed.
    reviewed_until: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PreviewCoverageKey {
    plan: WritePlan,
    payload: String,
    preview: String,
    preview_targets: Vec<String>,
    payload_targets_verified: bool,
    recipient: String,
    action: String,
    details: Vec<String>,
    audience: Option<String>,
}

/// A prepared Teams write shown in its own confirmation dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WritePermit {
    /// Write-gate identifier.
    pub id: u64,
    /// Immutable display fields copied from the prepared operation.
    pub recipient: String,
    /// Human-readable action.
    pub action: String,
    /// Exact outgoing HTML payload.
    pub payload: String,
    /// The same message as Markdown, which is what is shown for review: the HTML above converted back, so it reads as
    /// it will arrive.
    pub preview: String,
    /// Destinations extracted from the exact outgoing HTML.
    pub preview_targets: Vec<String>,
    /// Whether all outgoing destinations could be verified.
    pub payload_targets_verified: bool,
    /// Prepared subject, thread, mentions or reaction.
    pub details: Vec<String>,
    /// Channel audience sentence, when applicable.
    pub audience: Option<String>,
    /// The confirmation gap starts again after ignored input.
    pub since: Instant,
    /// Scroll offset in the exact-payload viewport.
    pub scroll: u16,
    /// A terminal resize happened after this dialog was drawn, so its hit targets and preview size are stale.
    pub layout_stale: bool,
    /// Approval is never the default selection.
    pub allow_selected: bool,
    /// Whether the person can change the text (`e`): the write carries a message the agent wrote.
    pub editable: bool,
    /// Whether this dialog uses session confirmation.
    pub session_confirmation: bool,
    /// The remembered session approvals are full, so only this write can be approved.
    pub session_approval_unavailable: bool,
    preview_coverage: PreviewCoverage,
}

const SESSION_NOTICE: &str = "Session mode: Allow arms this conversation; later link-free writes skip confirmation. Links always ask again.";
const SESSION_FULL_NOTICE: &str =
    "Session approval capacity is full: Allow covers this write only; later writes will ask again.";

impl WritePermit {
    /// Create a modal model from an immutable prepared operation, defaulting to Reject.
    pub fn new(
        id: u64,
        write: &crate::agent::tools::PreparedWrite,
        session_confirmation: bool,
    ) -> Self {
        let mut details = write.details.clone();
        if session_confirmation {
            details.push(SESSION_NOTICE.into());
        }
        let targets = crate::convert::outgoing_html_targets(&write.payload);
        let payload_targets_verified = targets.is_some();
        Self {
            id,
            recipient: write.recipient.clone(),
            action: write.action.clone(),
            payload: write.payload.clone(),
            preview: teams_client::clean(
                crate::convert::html_to_markdown(&write.payload, "").trim_end(),
            ),
            preview_targets: targets.unwrap_or_default(),
            payload_targets_verified,
            details,
            audience: write.audience.clone(),
            since: Instant::now(),
            scroll: 0,
            layout_stale: true,
            allow_selected: false,
            editable: write.editable_body().is_some(),
            session_confirmation,
            session_approval_unavailable: false,
            preview_coverage: PreviewCoverage::default(),
        }
    }

    /// Update the mandatory session notice and require a fresh frame before approval.
    pub fn set_session_approval_unavailable(&mut self, unavailable: bool) {
        if self.session_confirmation && self.session_approval_unavailable != unavailable {
            self.session_approval_unavailable = unavailable;
            if let Some(notice) = self.details.last_mut() {
                *notice = if unavailable {
                    SESSION_FULL_NOTICE
                } else {
                    SESSION_NOTICE
                }
                .into();
            }
            self.layout_stale = true;
        }
    }

    /// Create a dialog with the current session-approval capacity.
    pub fn with_session_approval_unavailable(mut self, unavailable: bool) -> Self {
        self.set_session_approval_unavailable(unavailable);
        self
    }

    /// Add a row the person must see before allowing, such as why this write cannot be approved for the session.
    pub fn with_notice(mut self, notice: impl Into<String>) -> Self {
        self.details.push(notice.into());
        self.layout_stale = true;
        self
    }

    /// Select Allow or Reject.
    pub fn select_allow(&mut self, allow: bool) {
        self.allow_selected = allow;
    }

    fn preview_coverage_key(&self, plan: &WritePlan) -> PreviewCoverageKey {
        PreviewCoverageKey {
            plan: plan.clone(),
            payload: self.payload.clone(),
            preview: self.preview.clone(),
            preview_targets: self.preview_targets.clone(),
            payload_targets_verified: self.payload_targets_verified,
            recipient: self.recipient.clone(),
            action: self.action.clone(),
            details: self.details.clone(),
            audience: self.audience.clone(),
        }
    }

    /// Record rows from a frame that was successfully displayed. A gap never advances the prefix.
    pub(crate) fn record_preview_frame(
        &mut self,
        plan: &WritePlan,
        lines: usize,
        preview_fits: bool,
    ) {
        let key = self.preview_coverage_key(plan);
        if self.preview_coverage.key.as_deref() != Some(&key) {
            self.preview_coverage = PreviewCoverage {
                key: Some(Box::new(key)),
                reviewed_until: 0,
            };
        }
        if !preview_fits || plan.payload.height == 0 || lines == 0 {
            return;
        }
        // Match the exact offset used by Paragraph::scroll in the dialog.
        let start = usize::from(self.scroll).min(plan.payload_scroll_limit(lines));
        let visible = usize::from(plan.payload.height).min(lines.saturating_sub(start));
        if start <= self.preview_coverage.reviewed_until && visible > 0 {
            self.preview_coverage.reviewed_until = self
                .preview_coverage
                .reviewed_until
                .max(start.saturating_add(visible));
        }
    }

    /// Whether the successful frames covered every row of this exact preview and layout.
    pub(crate) fn preview_coverage_complete(&self, plan: &WritePlan, lines: usize) -> bool {
        self.preview_coverage_rows(plan, lines) >= lines
    }

    /// Number of contiguous preview rows reviewed for this exact preview and layout.
    pub(crate) fn preview_coverage_rows(&self, plan: &WritePlan, lines: usize) -> usize {
        if self.preview_coverage.key.as_deref() == Some(&self.preview_coverage_key(plan)) {
            self.preview_coverage.reviewed_until.min(lines)
        } else {
            0
        }
    }

    /// Forget all review proof, for a failed or unavailable layout.
    pub(crate) fn invalidate_preview_coverage(&mut self) {
        self.preview_coverage = PreviewCoverage::default();
    }
}

/// The confirmation layout for a prepared Teams write.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WritePlan {
    /// Outer dialog bounds.
    pub outer: Rect,
    /// Main recipient row.
    pub recipient: Rect,
    /// Action row.
    pub action: Rect,
    /// Prepared metadata rows.
    pub details: Vec<Rect>,
    /// Channel audience row.
    pub audience: Rect,
    /// Payload label.
    pub payload_label: Rect,
    /// Exact payload viewport.
    pub payload: Rect,
    /// Allow button.
    pub allow: Rect,
    /// Reject button.
    pub reject: Rect,
    /// Footer hint row.
    pub footer: Rect,
}

/// `text` in lines of at most `width` columns: broken at spaces where it can be, inside a word where it must (an id has
/// no spaces), and never cut short, so the dialog shows all of what it is asked to show.
pub fn wrap_label(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in text.split(' ') {
        if !line.is_empty() && used + 1 + UnicodeWidthStr::width(word) > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        if !line.is_empty() {
            line.push(' ');
            used += 1;
        }
        for c in word.chars() {
            let columns = UnicodeWidthChar::width(c).unwrap_or(0);
            if used + columns > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(c);
            used += columns;
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// The blank columns and rows kept between the dialog's border and what it shows, when it is big enough to spare them: a
/// small terminal gets none, since it needs every cell for the recipient and the message.
fn padding(outer: Rect) -> (u16, u16) {
    (u16::from(outer.width >= 40), u16::from(outer.height >= 20))
}

/// Whether every label the dialog must show (recipient, action, each detail, the audience) has all of its lines on the
/// screen in `plan`.
pub fn labels_fit(plan: &WritePlan, write: &WritePermit) -> bool {
    let width = usize::from(
        plan.outer
            .width
            .saturating_sub(2 + 2 * padding(plan.outer).0),
    );
    let shows = |rect: Rect, text: &str| usize::from(rect.height) == wrap_label(text, width).len();
    shows(plan.recipient, &format!("To: {}", write.recipient))
        && shows(plan.action, &format!("Action: {}", write.action))
        && plan.details.len() == write.details.len()
        && write
            .details
            .iter()
            .zip(&plan.details)
            .all(|(detail, rect)| shows(*rect, detail))
        && write
            .audience
            .as_deref()
            .is_none_or(|audience| shows(plan.audience, audience))
}

/// Plan a bounded centered confirmation dialog. A label is given as many rows as it takes; the message is scrollable when
/// it does not fit.
pub fn write_plan(area: Rect, write: &WritePermit) -> WritePlan {
    if area.width == 0 || area.height == 0 {
        return WritePlan::default();
    }
    let width = area.width.min(100);
    let height = area.height.min(32);
    let outer = Rect {
        x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
        y: area
            .y
            .saturating_add(area.height.saturating_sub(height) / 2),
        width,
        height,
    };
    let (pad_x, pad_y) = padding(outer);
    let inner_x = outer.x.saturating_add(1 + pad_x).min(outer.right());
    let inner_width = outer.width.saturating_sub(2 + 2 * pad_x);
    // Under the border (and its padding) come the footer and the buttons above it, with a blank row above the buttons.
    let bottom = outer.bottom().saturating_sub(1 + pad_y);
    let buttons_visible = outer.height >= 6 && inner_width >= 3;
    let footer_y = outer.bottom().saturating_sub(2 + pad_y);
    let button_y = if buttons_visible {
        footer_y.saturating_sub(1)
    } else {
        bottom
    };
    let content_end = if buttons_visible {
        button_y.saturating_sub(pad_y)
    } else {
        bottom
    };
    let rows_of = |text: &str| {
        u16::try_from(wrap_label(text, usize::from(inner_width)).len()).unwrap_or(u16::MAX)
    };
    // `rows` rows at the cursor if they end by `limit`; nothing otherwise.
    let place = |cursor: &mut u16, rows: u16, limit: u16| {
        let end = cursor.saturating_add(rows);
        if inner_width == 0 || rows == 0 || end > limit {
            return Rect::default();
        }
        let rect = Rect {
            x: inner_x,
            y: *cursor,
            width: inner_width,
            height: rows,
        };
        *cursor = end;
        rect
    };
    let mut cursor = outer.y.saturating_add(1 + pad_y).min(content_end);
    let recipient = place(
        &mut cursor,
        rows_of(&format!("To: {}", write.recipient)),
        content_end,
    );
    let action = place(
        &mut cursor,
        rows_of(&format!("Action: {}", write.action)),
        content_end,
    );
    // What follows leaves room for the message's label and at least one row of it.
    let detail_limit = content_end.saturating_sub(2);
    let mut details = Vec::new();
    for detail in &write.details {
        let rect = place(&mut cursor, rows_of(detail), detail_limit);
        if rect == Rect::default() {
            break;
        }
        details.push(rect);
    }
    let audience = match &write.audience {
        Some(audience) if details.len() == write.details.len() => {
            place(&mut cursor, rows_of(audience), detail_limit)
        }
        _ => Rect::default(),
    };
    // A blank row sets the message off from what is said about it, when there is room for that and the message.
    if content_end.saturating_sub(cursor) >= 4 + pad_y {
        cursor = cursor.saturating_add(pad_y);
    }
    let payload_label = if content_end.saturating_sub(cursor) >= 2 {
        place(&mut cursor, 1, content_end)
    } else {
        Rect::default()
    };
    let payload = if inner_width > 0 && cursor < content_end {
        Rect {
            x: inner_x,
            y: cursor,
            width: inner_width,
            height: content_end.saturating_sub(cursor),
        }
    } else {
        Rect::default()
    };
    let button_width = inner_width.saturating_sub(1) / 2;
    let allow = if buttons_visible {
        Rect {
            x: inner_x,
            y: button_y,
            width: button_width,
            height: 1,
        }
    } else {
        Rect::default()
    };
    let reject = if buttons_visible {
        Rect {
            x: inner_x.saturating_add(button_width).saturating_add(1),
            y: button_y,
            width: inner_width.saturating_sub(button_width).saturating_sub(1),
            height: 1,
        }
    } else {
        Rect::default()
    };
    let footer = if outer.height >= 3
        && inner_width > 0
        && footer_y > outer.y
        && footer_y < outer.bottom() - 1
    {
        Rect {
            x: inner_x,
            y: footer_y,
            width: inner_width,
            height: 1,
        }
    } else {
        Rect::default()
    };
    WritePlan {
        outer,
        recipient,
        action,
        details,
        audience,
        payload_label,
        payload,
        allow,
        reject,
        footer,
    }
}
impl WritePlan {
    /// The last scroll offset that puts the end of all rendered payload lines in the viewport.
    pub fn payload_scroll_limit(&self, lines: usize) -> usize {
        lines.saturating_sub(usize::from(self.payload.height))
    }

    /// Where the message's text goes: the viewport with a column of margin inside it on each side, so the text does not
    /// touch the edge of its panel.
    pub fn payload_text(&self) -> Rect {
        let margin = u16::from(self.payload.width >= 8);
        Rect {
            x: self.payload.x.saturating_add(margin),
            width: self.payload.width.saturating_sub(2 * margin),
            ..self.payload
        }
    }
}

impl PendingPermission {
    /// Create a pending request, preferring an explicit rejection when one is advertised.
    pub fn new(session: SessionId, request: RequestHandle, permission: PermissionRequest) -> Self {
        let selected = permission.options.iter().position(|option| {
            matches!(
                option.kind,
                PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways
            )
        });
        Self {
            session,
            request,
            permission,
            selected,
        }
    }

    /// Whether the selected option can be answered with the displayed review proof.
    pub fn can_answer_selected(&self, layout_reviewable: bool) -> bool {
        let Some(option) = self
            .selected
            .and_then(|index| self.permission.options.get(index))
        else {
            return false;
        };
        match option.kind {
            PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways => true,
            PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways => {
                self.permission.reviewable && layout_reviewable
            }
            PermissionOptionKind::Unknown => false,
        }
    }
}

/// Rectangles for the dialog and its visible buttons; drawing and mouse input share this plan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Outer dialog bounds.
    pub outer: Rect,
    /// Wrapped permission title.
    pub title: Rect,
    /// One wrapped detail field per field supplied by the agent.
    pub details: Vec<Rect>,
    /// One hit target per displayed option.
    pub options: Vec<Rect>,
    /// Cancel row hit target.
    pub cancel: Rect,
    /// Whether the complete request, every field, and every option are visible.
    pub reviewable: bool,
}

/// Plan a compact centered permission dialog, clipping to even very short terminals.
pub fn plan(area: Rect, permission: &PermissionRequest) -> Plan {
    if area.width == 0 || area.height == 0 {
        return Plan::default();
    }
    let title_text = teams_client::clean(&permission.title);
    let detail_text = permission
        .details
        .iter()
        .map(|detail| teams_client::clean(detail))
        .collect::<Vec<_>>();
    let option_labels = permission
        .options
        .iter()
        .map(permission_option_label)
        .collect::<Vec<_>>();
    let widest = detail_text
        .iter()
        .chain(std::iter::once(&title_text))
        .chain(option_labels.iter())
        .map(|text| UnicodeWidthStr::width(text.as_str()))
        .max()
        .unwrap_or(0);
    // One blank column each side and one blank row above and below the content, when the screen has room for them.
    let unpadded = u16::try_from(widest.saturating_add(4))
        .unwrap_or(u16::MAX)
        .clamp(24, 72)
        .min(area.width);
    let pad_x = u16::from(unpadded + 2 <= area.width);
    let width = unpadded + 2 * pad_x;
    let inner_width = usize::from(width.saturating_sub(2 + 2 * pad_x));
    let title_rows = wrap_label(&title_text, inner_width).len();
    let detail_rows = detail_text.iter().fold(0usize, |rows, detail| {
        rows.saturating_add(wrap_label(detail, inner_width).len())
    });
    let wanted_height = title_rows
        .saturating_add(detail_rows)
        .saturating_add(permission.options.len())
        .saturating_add(4);
    let unpadded_height = u16::try_from(wanted_height)
        .unwrap_or(u16::MAX)
        .max(4)
        .min(area.height);
    let pad_y = u16::from(unpadded_height + 2 <= area.height);
    let height = unpadded_height + 2 * pad_y;
    let outer = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let inner_x = outer.x.saturating_add(1 + pad_x);
    let inner_width = outer.width.saturating_sub(2 + 2 * pad_x);
    let title_lines = wrap_label(&title_text, usize::from(inner_width));
    let title = Rect {
        x: inner_x,
        y: outer.y.saturating_add(1 + pad_y),
        width: inner_width,
        height: u16::try_from(title_lines.len())
            .unwrap_or(u16::MAX)
            .min(outer.height.saturating_sub(2 + 2 * pad_y)),
    };
    let cancel = Rect {
        x: inner_x,
        y: outer.bottom().saturating_sub(2 + pad_y),
        width: inner_width,
        height: u16::from(outer.height >= 4 + 2 * pad_y),
    };
    let content_end = if cancel.height > 0 {
        cancel.y
    } else {
        outer.bottom().saturating_sub(1 + pad_y)
    };
    let mut cursor = title.y.saturating_add(title.height);
    let mut reviewable =
        permission.reviewable && title.height as usize == title_lines.len() && cancel.height > 0;
    let mut detail_rects = Vec::with_capacity(detail_text.len());
    for detail in &detail_text {
        let rows = wrap_label(detail, usize::from(inner_width)).len();
        let visible = rows.min(content_end.saturating_sub(cursor) as usize);
        if visible > 0 {
            detail_rects.push(Rect {
                x: inner_x,
                y: cursor,
                width: inner_width,
                height: u16::try_from(visible).unwrap_or(u16::MAX),
            });
            cursor = cursor.saturating_add(u16::try_from(visible).unwrap_or(u16::MAX));
        }
        reviewable &= visible == rows;
    }
    let mut options = Vec::with_capacity(permission.options.len());
    for label in &option_labels {
        if cursor >= content_end {
            reviewable = false;
            break;
        }
        options.push(Rect {
            x: inner_x,
            y: cursor,
            width: inner_width,
            height: 1,
        });
        cursor = cursor.saturating_add(1);
        reviewable &=
            UnicodeWidthStr::width(label.as_str()).saturating_add(2) <= usize::from(inner_width);
    }
    reviewable &= options.len() == permission.options.len();
    Plan {
        outer,
        title,
        details: detail_rects,
        options,
        cancel,
        reviewable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::PermissionOption;

    fn permission() -> PermissionRequest {
        PermissionRequest {
            title: "Run action?".into(),
            details: Vec::new(),
            reviewable: true,
            options: vec![
                PermissionOption {
                    id: "opaque-allow".into(),
                    name: "Allow once".into(),
                    kind: PermissionOptionKind::AllowOnce,
                },
                PermissionOption {
                    id: "opaque-reject".into(),
                    name: "Reject".into(),
                    kind: PermissionOptionKind::RejectOnce,
                },
            ],
        }
    }

    #[test]
    fn a_label_wraps_at_spaces_and_inside_a_long_word_and_loses_nothing() {
        let id = "19:b179e430-451e-4f12-a9a6-fc10c92cb327_fe8b816b-107f-4b9d-a36f-d84338803b7e@unq.gbl.spaces";
        let text = format!("Conversation id: {id}");
        for width in [1, 5, 20, 40, 96, 200] {
            let lines = wrap_label(&text, width);
            assert!(
                lines
                    .iter()
                    .all(|line| UnicodeWidthStr::width(line.as_str()) <= width),
                "{width}: {lines:?}"
            );
            assert_eq!(
                lines.concat().replace(' ', ""),
                text.replace(' ', ""),
                "{width}"
            );
        }
        assert_eq!(wrap_label(&text, 200), std::slice::from_ref(&text));
        assert_eq!(wrap_label("two words", 5), ["two", "words"]);
        assert_eq!(wrap_label("", 10), [""]);
        // Wide characters count their columns.
        assert_eq!(wrap_label("日本語日本語", 6), ["日本語", "日本語"]);
    }

    fn permit() -> WritePermit {
        WritePermit {
            id: 1,
            recipient: "Ada Lovelace".into(),
            action: "Send chat message".into(),
            payload: "<p>hi</p>".into(),
            preview: "hi".into(),
            preview_targets: Vec::new(),
            payload_targets_verified: true,
            details: vec!["Conversation id: chat-1".into()],
            audience: None,
            since: Instant::now(),
            scroll: 0,
            layout_stale: true,
            allow_selected: false,
            editable: true,
            session_confirmation: false,
            session_approval_unavailable: false,
            preview_coverage: PreviewCoverage::default(),
        }
    }

    #[test]
    fn the_permission_dialog_keeps_a_blank_margin_inside_its_border_when_there_is_room_for_one() {
        let request = permission();
        let roomy = plan(Rect::new(0, 0, 100, 30), &request);
        let outer = roomy.outer;
        assert_eq!(
            roomy.title.x,
            outer.x + 2,
            "a column between border and text"
        );
        assert_eq!(roomy.title.y, outer.y + 2, "a row between border and text");
        assert_eq!(roomy.title.right() + 2, outer.right());
        assert_eq!(
            roomy.cancel.y + 2,
            outer.bottom() - 1,
            "a blank row above the bottom border"
        );
        assert!(roomy.reviewable);
        // Nothing to spare: the margin goes, and everything is still on screen.
        let tight = plan(Rect::new(0, 0, 26, 8), &request);
        assert_eq!(tight.title.x, tight.outer.x + 1);
        assert_eq!(tight.title.y, tight.outer.y + 1);
        assert!(tight.cancel.height > 0);
    }

    #[test]
    fn the_write_dialog_keeps_a_margin_inside_its_border_when_there_is_room_for_one() {
        let plan = write_plan(Rect::new(0, 0, 120, 40), &permit());
        let outer = plan.outer;
        // Two columns in from the border on each side, one blank row under the title and one above the bottom border.
        assert_eq!(plan.recipient.x, outer.x + 2);
        assert_eq!(plan.recipient.y, outer.y + 2);
        assert_eq!(plan.recipient.right() + 2, outer.right());
        assert_eq!(
            plan.footer.y + 2,
            outer.bottom() - 1,
            "a blank row under the footer"
        );
        assert_eq!(plan.allow.x, outer.x + 2);
        assert_eq!(plan.footer.y, plan.allow.y + 1);
        assert!(
            plan.payload.bottom() < plan.allow.y,
            "a blank row between the message and the buttons"
        );
        let text = plan.payload_text();
        assert_eq!(text.x, plan.payload.x + 1);
        assert_eq!(text.width + 2, plan.payload.width);
        // A small terminal has none: every cell is needed.
        let small = write_plan(Rect::new(0, 0, 36, 12), &permit());
        assert_eq!(small.recipient.x, small.outer.x + 1);
        assert_eq!(small.recipient.y, small.outer.y + 1);
    }

    #[test]
    fn preview_coverage_requires_a_contiguous_prefix_and_resets_for_a_new_layout() {
        let mut write = permit();
        let plan = write_plan(Rect::new(0, 0, 60, 14), &write);
        let lines = 20;
        assert!(plan.payload.height > 0);

        write.record_preview_frame(&plan, lines, true);
        assert!(
            !write.preview_coverage_complete(&plan, lines),
            "the first viewport is not the whole preview"
        );

        write.scroll = plan.payload_scroll_limit(lines) as u16;
        write.record_preview_frame(&plan, lines, true);
        assert!(
            !write.preview_coverage_complete(&plan, lines),
            "seeing the tail cannot skip an unseen middle"
        );

        write.scroll = 0;
        write.record_preview_frame(&plan, lines, true);
        while write.preview_coverage.reviewed_until < lines {
            write.scroll = write
                .preview_coverage
                .reviewed_until
                .min(plan.payload_scroll_limit(lines)) as u16;
            write.record_preview_frame(&plan, lines, true);
        }
        assert!(write.preview_coverage_complete(&plan, lines));

        let resized = write_plan(Rect::new(0, 0, 60, 20), &write);
        write.scroll = resized.payload_scroll_limit(lines) as u16;
        write.record_preview_frame(&resized, lines, true);
        assert!(
            !write.preview_coverage_complete(&resized, lines),
            "a layout change clears the old coverage before counting the new frame"
        );
    }

    #[test]
    fn preview_coverage_does_not_count_clipped_rows() {
        let mut write = permit();
        let plan = write_plan(Rect::new(0, 0, 60, 14), &write);
        write.record_preview_frame(&plan, 20, false);
        assert!(
            !write.preview_coverage_complete(&plan, 20),
            "a successful draw with an overwide preview row is still not review proof"
        );
    }

    #[test]
    fn rejection_is_the_initial_selection_and_option_ids_remain_opaque() {
        let permission = permission();
        let pending = PendingPermission::new(
            SessionId::new(9),
            RequestHandle::new(2, 17),
            permission.clone(),
        );
        assert_eq!(pending.selected, Some(1));
        assert_eq!(permission.options[0].id, "opaque-allow");
        assert_eq!(permission.options[1].id, "opaque-reject");
    }

    #[test]
    fn permission_plan_stays_inside_short_and_wide_screens() {
        for (width, height) in [(130, 46), (40, 10), (20, 3), (0, 10)] {
            let area = Rect::new(0, 0, width, height);
            let plan = plan(area, &permission());
            assert!(plan.outer.right() <= area.right());
            assert!(plan.outer.bottom() <= area.bottom());
            assert!(plan.options.iter().all(|rect| {
                rect.right() <= plan.outer.right() && rect.bottom() <= plan.outer.bottom()
            }));
        }
    }

    #[test]
    fn permission_options_never_overlap_cancel_and_tiny_screens_show_no_option() {
        let mut permission = permission();
        permission.options.push(PermissionOption {
            id: "opaque-hidden".into(),
            name: "Allow always".into(),
            kind: PermissionOptionKind::AllowAlways,
        });

        let short = plan(Rect::new(0, 0, 40, 6), &permission);
        assert_eq!(short.options.len(), 2);
        assert!(short.options.iter().all(|option| {
            option.bottom() <= short.cancel.y || short.cancel.bottom() <= option.y
        }));
        assert_eq!(short.options[1].y + 1, short.cancel.y);

        for height in 0..=4 {
            let tiny = plan(Rect::new(0, 0, 40, height), &permission);
            assert!(tiny.options.is_empty(), "height {height}: {tiny:?}");
        }
    }
}
