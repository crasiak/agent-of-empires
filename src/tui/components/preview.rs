//! Preview panel component

use std::time::Duration;

use ansi_to_tui::IntoText;
use ratatui::prelude::*;
use ratatui::widgets::*;

use crate::session::Instance;
use crate::tui::styles::Theme;

/// Light value type the renderers consume in place of a raw `&str`.
/// The caller is expected to hand over the cached parse from
/// `PreviewCache::ensure_parsed`; we then read it directly for the
/// actual render.
///
/// Passing a pre-parsed `Text` is the whole point of the
/// optimisation: it lets the cache update once per content change
/// rather than re-running the full `ansi-to-tui` pipeline on every
/// frame. See `PreviewCache::ensure_parsed` for the parse-and-cache
/// contract.
pub struct CachedPreview<'a> {
    /// `None` means the source `content` was empty.
    pub text: Option<&'a Text<'static>>,
    /// No frame has landed for the displayed session yet, so an empty
    /// `text` says nothing about its pane: paint nothing rather than the
    /// "No output available" hint, which would blink while a just-selected
    /// session fills.
    pub pending: bool,
}

impl<'a> CachedPreview<'a> {
    pub fn new(text: Option<&'a Text<'static>>, pending: bool) -> Self {
        Self { text, pending }
    }
}

/// Resource traces under the metadata: CPU and memory.
pub(crate) const RESOURCE_ROWS: u16 = 2;
/// Status and notification; profile and tool; launch; path; branch and sandbox.
const AGENT_METADATA_ROWS: u16 = 5;
/// Wrapped rows given to each of the arc's four lines.
const ARC_LINE_ROWS: u16 = 2;
const ARC_LABEL_WIDTH: u16 = 10;

/// Rows of the agent info header: metadata beside the badges, then the arc band
/// across the full width (its status row, plus the four lines when turned on).
///
/// The height is deliberately independent of the instance's data: launch
/// identity, worktree, sandbox and tool all reserve their rows (drawn as dim
/// placeholders when absent). Otherwise moving between sessions, or a runtime
/// field appearing, would shift the output banner and resize the previewed
/// tmux window. The only variation is whether the arc fields are shown: the
/// user's work-arc toggle, or a Steno arc loaded for the session.
pub(crate) fn agent_info_rows(instance: &Instance) -> (u16, u16) {
    let lines = 4 * ARC_LINE_ROWS * u16::from(arc_fields_shown(instance));
    (AGENT_METADATA_ROWS, 1 + lines)
}

/// Whether the arc band shows its four fields. A loaded Steno arc is read from a file and
/// sends nothing to the session, so it shows without the legacy generator's consent switch.
pub(crate) fn arc_fields_shown(instance: &Instance) -> bool {
    instance.work_arc_enabled || crate::session::work_arc::steno::arc(instance).is_some()
}

/// Metadata and arc rows before resources. `PreviewLayout` adds the shared info chrome.
pub fn agent_info_height(instance: &Instance) -> u16 {
    let (metadata, arc) = agent_info_rows(instance);
    metadata + arc
}

/// Metadata rows for Terminal and Tool views, before resources.
pub fn terminal_info_height(instance: &Instance) -> u16 {
    let base: u16 = 3; // title / path / status
    let sandbox_lines: u16 = if instance.sandbox_info.as_ref().is_some_and(|s| s.enabled) {
        1
    } else {
        0
    };
    base + sandbox_lines
}

/// The geometry of the preview body, computed once so every consumer agrees on
/// where the output goes and how many rows it spans.
///
/// Historically the info-header / banner / output split was re-derived
/// independently in the renderers (`Layout` + `Borders`), in `render_preview`
/// (for the tmux pane size and the scroll clamp), and in the live `[offset/max]`
/// footer. Each derivation drifted by a row at some point, which is the bug
/// #1521, #1570, and #1604 each chased in turn. `PreviewLayout::compute` is the
/// single definition; `output.height` is THE visible-row count. Anyone needing
/// preview geometry calls this rather than re-counting rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreviewLayout {
    /// Info header when enabled and the viewport leaves space for output.
    pub info: Option<Rect>,
    /// The inner ` Output ` / ` Terminal Output ` banner row, present exactly
    /// when `info` is (it visually separates the header from the body).
    pub banner: Option<Rect>,
    /// Where captured agent/terminal output paints. `output.height` is the
    /// authoritative visible-row count for scrolling and pane sizing.
    pub output: Rect,
}

impl PreviewLayout {
    /// Split metadata, resources and badges from output. Collapse optional info
    /// when hidden, compact, or too short to leave an output row.
    pub(crate) fn compute(area: Rect, compact: bool, show_info: bool, info_height: u16) -> Self {
        let info_height = info_height.saturating_add(RESOURCE_ROWS).max(8);
        if compact || !show_info || area.height <= info_height.saturating_add(1) {
            return Self {
                info: None,
                banner: None,
                output: area,
            };
        }
        let chrome = info_height.saturating_add(1).min(area.height);
        let info_h = info_height.min(area.height);
        let info = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: info_h,
        };
        // Keep the banner within the allocated chrome.
        let banner = if chrome > info_h {
            Some(Rect {
                x: area.x,
                y: area.y + info_h,
                width: area.width,
                height: 1,
            })
        } else {
            None
        };
        let output = Rect {
            x: area.x,
            y: area.y + chrome,
            width: area.width,
            height: area.height - chrome,
        };
        Self {
            info: Some(info),
            banner,
            output,
        }
    }
}

/// Metadata and its resource traces sit beside the usage/Ledger badge column;
/// the arc band runs under all three at full width.
pub(crate) struct InfoAreas {
    pub metadata: Rect,
    pub resources: Rect,
    pub badges: Rect,
    pub arc: Rect,
}

impl InfoAreas {
    pub(crate) fn compute(area: Rect, metadata_height: u16, arc_height: u16) -> Self {
        let arc_height = arc_height.min(area.height);
        let top = Rect::new(area.x, area.y, area.width, area.height - arc_height);
        let badge_width = (top.width / 2).min(48);
        let left_width = top.width.saturating_sub(badge_width + 2);
        let metadata_height = metadata_height.min(top.height);
        Self {
            metadata: Rect::new(top.x, top.y, left_width, metadata_height),
            resources: Rect::new(
                top.x,
                top.y + metadata_height,
                left_width,
                top.height
                    .saturating_sub(metadata_height)
                    .min(RESOURCE_ROWS),
            ),
            badges: Rect::new(top.right() - badge_width, top.y, badge_width, top.height),
            arc: Rect::new(area.x, top.bottom(), area.width, arc_height),
        }
    }
}

/// `text` word-wrapped into at most `rows` rows of `width` columns; a cut ends in "…".
pub(crate) fn wrap_rows(text: &str, width: u16, rows: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    let width = usize::from(width);
    let mut out = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() && out.len() < rows && width > 0 {
        if out.len() + 1 == rows || rest.width() <= width {
            out.push(clip_info_text(rest, width as u16));
            break;
        }
        // The longest prefix ending at a space that fits, never inside a "[w1, w3]" cite;
        // a lone long word is clipped.
        let mut cut = 0;
        for (i, _) in rest.match_indices(' ') {
            if rest[..i].width() > width {
                break;
            }
            if rest[..i].matches('[').count() == rest[..i].matches(']').count() {
                cut = i;
            }
        }
        if cut == 0 {
            out.push(clip_info_text(rest, width as u16));
            break;
        }
        out.push(rest[..cut].to_string());
        rest = rest[cut..].trim_start();
    }
    out
}

/// The session's notification: an error, a wait on the user, or a finished turn not yet seen.
pub(crate) fn notification(instance: &Instance, theme: &Theme) -> Span<'static> {
    let (text, color) = match instance.status {
        crate::session::Status::Error => ("🔔 error", theme.error),
        crate::session::Status::Waiting => ("🔔 waiting", theme.waiting),
        _ if instance.unread => ("🔔 message", theme.unread),
        _ => return Span::styled("🔔", Style::default().fg(theme.dimmed)),
    };
    Span::styled(text, Style::default().fg(color).bold())
}

/// The arc band's status text and, when the session has one, its four labelled lines.
pub(crate) fn arc_view(instance: &Instance) -> (String, Option<[(&'static str, &str); 4]>) {
    use crate::session::work_arc::{self as arc, ArcStatus};
    if let Some(steno) = arc::steno::arc(instance) {
        let failed = if arc::steno::read_failed(instance) {
            " (last read failed)"
        } else {
            ""
        };
        return (
            format!("{}{failed}, {}", steno.status().label(), steno.covered),
            Some(steno.lines.labelled()),
        );
    }
    if arc::supported(instance) {
        let record = arc::visible_record(instance);
        let status = arc::projection(instance);
        let prior = if record
            .is_some_and(|r| instance.agent_session_id.as_deref() != Some(&r.identity.pi_id))
        {
            " (carried forward)"
        } else if record.is_some() && status != ArcStatus::Current {
            " (prior stale)"
        } else {
            ""
        };
        let covered = record
            .map(|r| {
                format!(
                    ", covered {}",
                    r.at.with_timezone(&chrono::Local).format("%m-%d %H:%M %:z")
                )
            })
            .unwrap_or_default();
        return (
            format!("{}{prior}{covered}", status.label()),
            record.map(|r| {
                [
                    ("Goal", r.arc.goal.as_str()),
                    ("Recent", r.arc.now.as_str()),
                    ("Pending", r.arc.next.as_str()),
                    ("Notes", r.arc.remaining.as_str()),
                ]
            }),
        );
    }
    if arc::steno::readable(instance) {
        let status = if instance.work_arc_enabled {
            ArcStatus::Missing
        } else {
            ArcStatus::Off
        };
        return (status.label().to_string(), None);
    }
    ("n/a".to_string(), None)
}

/// The arc's title for `width` columns, between `pre` and `post`.
///
/// A Steno arc's age follows the status word: the title is `status[, age], stamp, hint`,
/// clipped once from the right with `clip_info_text`, so the hint goes first, then the
/// stamp; the head (status and age) is kept whole while it fits. With fewer than
/// [`MIN_STAMP_COLUMNS`] stamp columns left, the head stands alone with no stamp fragment;
/// if even the head does not fit, the age is dropped and the title is the pre-age one.
/// With no age (or another kind of arc) the title is what it was before the age existed.
/// Widths are display columns.
fn arc_title(
    instance: &Instance,
    now: chrono::DateTime<chrono::Utc>,
    hint: &str,
    width: u16,
    (pre, post): (&str, &str),
) -> String {
    use unicode_width::UnicodeWidthStr;
    let clip = |text: &str| clip_info_text(&format!("{pre}{text}{post}"), width);
    let Some(steno) = crate::session::work_arc::steno::arc(instance) else {
        return clip(&format!("{}{hint}", arc_view(instance).0));
    };
    let failed = if crate::session::work_arc::steno::read_failed(instance) {
        " (last read failed)"
    } else {
        ""
    };
    let base = format!("{}{failed}", steno.status().label());
    let plain = clip(&format!("{base}, {}{hint}", steno.covered));
    let Some(age) = steno.age(now) else {
        return plain;
    };
    let head = format!("{base}, {age}");
    if format!("{pre}{head}").width() > usize::from(width) {
        return plain;
    }
    let tail = if steno.covered.is_empty() {
        String::new()
    } else {
        format!(", {}", steno.covered)
    };
    let aged = clip(&format!("{head}{tail}{hint}"));
    // Stamp columns the aged title shows: all of it unless the clip reached into it.
    let stamp = steno.covered.width();
    let rest = aged
        .width()
        .saturating_sub(format!("{pre}{head}, ").width());
    let shown = if rest > stamp {
        stamp
    } else {
        // a clipped title ends in the ellipsis, which is not stamp
        rest.saturating_sub(usize::from(aged.ends_with('…')))
    };
    // The head must come through whole, whatever the stamp is (an empty one asks for no columns).
    if shown >= stamp.min(MIN_STAMP_COLUMNS) && aged.starts_with(&format!("{pre}{head}")) {
        aged
    } else {
        // The head alone; its trailing space is dropped rather than made to clip it.
        let alone = format!("{pre}{head}{post}");
        if alone.width() <= usize::from(width) {
            alone
        } else {
            format!("{pre}{head}")
        }
    }
}

/// Below this many stamp columns the title shows the head alone.
const MIN_STAMP_COLUMNS: usize = 3;

/// The arc line under `row` in a band laid out by `InfoAreas`, as an index into its four lines.
/// The band's rows under its rule: each arc line's index and its wrapped text, two per line.
fn arc_band_rows(instance: &Instance, band_width: u16) -> Vec<(usize, String)> {
    let lines = arc_view(instance).1;
    let width = band_width.saturating_sub(ARC_LABEL_WIDTH);
    (0..4)
        .flat_map(|index| {
            let value = lines.map_or("Unknown", |lines| lines[index].1);
            let mut wrapped = wrap_rows(value, width, usize::from(ARC_LINE_ROWS));
            wrapped.resize(usize::from(ARC_LINE_ROWS), String::new());
            wrapped.into_iter().map(move |text| (index, text))
        })
        .collect()
}

/// The windows named by the cite under the pointer, when it is on one in the band.
pub(crate) fn arc_cite_at(band: Rect, instance: &Instance, col: u16, row: u16) -> Option<Vec<u32>> {
    use unicode_width::UnicodeWidthStr;
    crate::session::work_arc::steno::arc(instance)?;
    arc_line_at(band, instance, col, row)?;
    let (_, text) = arc_band_rows(instance, band.width)
        .into_iter()
        .nth(usize::from(row - band.y - 1))?;
    let offset = usize::from(col.checked_sub(band.x + ARC_LABEL_WIDTH)?);
    crate::session::work_arc::steno::cite_spans(&text)
        .into_iter()
        .find(|(span, _)| {
            let start = text[..span.start].width();
            (start..start + text[span.clone()].width()).contains(&offset)
        })
        .map(|(_, windows)| windows)
}

pub(crate) fn arc_line_at(band: Rect, instance: &Instance, col: u16, row: u16) -> Option<usize> {
    if !arc_fields_shown(instance) || !band.contains(Position::from((col, row))) || row == band.y {
        return None;
    }
    let index = usize::from((row - band.y - 1) / ARC_LINE_ROWS);
    (index < 4).then_some(index)
}

fn clip_info_text(text: &str, width: u16) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if text.width() <= usize::from(width) {
        return text.into();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut columns = 0;
    for ch in text.chars() {
        let next = columns + ch.width().unwrap_or(0);
        if next >= usize::from(width) {
            break;
        }
        out.push(ch);
        columns = next;
    }
    out.push('…');
    out
}

pub struct Preview;

impl Preview {
    #[allow(clippy::too_many_arguments)]
    pub fn render_terminal_preview(
        frame: &mut Frame,
        area: Rect,
        instance: &Instance,
        terminal_presence: crate::session::PanePresence,
        cached_output: CachedPreview<'_>,
        scroll_offset: u16,
        theme: &Theme,
        compact: bool,
        show_info: bool,
        activate_key: &str,
    ) {
        use crate::session::PanePresence;
        // One source of truth for the header / banner / output split. Compact
        // viewports and the hidden-header toggle both collapse to "output owns
        // the whole area" inside `PreviewLayout::compute`.
        let layout =
            PreviewLayout::compute(area, compact, show_info, terminal_info_height(instance));

        if let Some(info_area) = layout.info {
            let info_area =
                InfoAreas::compute(info_area, terminal_info_height(instance), 0).metadata;
            let mut info_lines = vec![
                Line::from(vec![
                    Span::styled("Title:   ", Style::default().fg(theme.dimmed)),
                    Span::styled(&instance.title, Style::default().fg(theme.text).bold()),
                ]),
                Line::from(vec![
                    Span::styled("Path:    ", Style::default().fg(theme.dimmed)),
                    Span::styled(
                        shorten_path(&instance.project_path),
                        Style::default().fg(theme.text),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("Status:  ", Style::default().fg(theme.dimmed)),
                    Span::styled(
                        match terminal_presence {
                            PanePresence::Alive => "Running",
                            PanePresence::Dead => "Exited",
                            PanePresence::Absent => "Not started",
                            PanePresence::Unknown => "Unknown",
                        },
                        Style::default().fg(if terminal_presence == PanePresence::Alive {
                            theme.terminal_active
                        } else {
                            theme.dimmed
                        }),
                    ),
                ]),
            ];
            if let Some(sandbox) = &instance.sandbox_info {
                if sandbox.enabled {
                    info_lines.push(Line::from(vec![
                        Span::styled("Sandbox: ", Style::default().fg(theme.dimmed)),
                        Span::styled(&sandbox.container_name, Style::default().fg(theme.sandbox)),
                    ]));
                }
            }
            frame.render_widget(Paragraph::new(info_lines), info_area);
        }

        // `output.height` is the authoritative visible-row count; no separate
        // banner subtraction (that lives entirely in `PreviewLayout::compute`).
        let visible_height = layout.output.height as usize;
        // Preserve captured output for exited or temporarily unobservable panes.
        let parsed_output = if terminal_presence != PanePresence::Absent {
            cached_output.text
        } else {
            None
        };
        let line_count = parsed_output.map_or(0, |t| t.lines.len());

        // The inner ` Terminal Output ` banner is present exactly when the info
        // section is: with it hidden the outer block title already names the
        // view, so the body claims the freed row.
        if let Some(banner) = layout.banner {
            let mut block = Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(theme.border))
                .title(" Terminal Output ")
                .title_style(Style::default().fg(theme.dimmed));
            if let Some(indicator) =
                format_scroll_indicator(line_count, visible_height, scroll_offset)
            {
                block = block.title_top(
                    Line::from(indicator)
                        .right_aligned()
                        .style(Style::default().fg(theme.dimmed)),
                );
            }
            frame.render_widget(block, banner_block_area(layout.output, banner));
        }

        let inner = layout.output;
        if terminal_presence == PanePresence::Absent {
            let hint = Paragraph::new(if activate_key.is_empty() {
                "Terminal not started".to_string()
            } else {
                format!("Press {activate_key} to start terminal")
            })
            .style(Style::default().fg(theme.dimmed))
            .alignment(Alignment::Center);
            frame.render_widget(hint, inner);
        } else if let Some(output_text) = parsed_output {
            render_scrolled_output(
                frame,
                inner,
                output_text,
                line_count,
                visible_height,
                scroll_offset,
                Style::default().fg(theme.text),
            );
        } else if !cached_output.pending {
            let hint = Paragraph::new(match terminal_presence {
                PanePresence::Unknown => "Terminal status unavailable".to_string(),
                PanePresence::Dead if activate_key.is_empty() => "Terminal exited".to_string(),
                PanePresence::Dead => format!("Terminal exited; press {activate_key} to restart"),
                _ => "No output available".to_string(),
            })
            .style(Style::default().fg(theme.dimmed))
            .alignment(Alignment::Center);
            frame.render_widget(hint, inner);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_with_cache(
        frame: &mut Frame,
        area: Rect,
        instance: &Instance,
        cached_output: CachedPreview<'_>,
        scroll_offset: u16,
        theme: &Theme,
        idle_decay_window: Duration,
        compact: bool,
        show_info: bool,
    ) {
        // One source of truth for the split. With the header hidden or the
        // viewport compact the output claims the whole pane.
        let layout = PreviewLayout::compute(area, compact, show_info, agent_info_height(instance));
        if let Some(info_area) = layout.info {
            Self::render_info(frame, info_area, instance, theme, idle_decay_window);
        }
        Self::render_output_cached(
            frame,
            layout.output,
            layout.banner,
            instance,
            cached_output,
            scroll_offset,
            theme,
        );
    }

    pub(crate) fn render_info(
        frame: &mut Frame,
        area: Rect,
        instance: &Instance,
        theme: &Theme,
        idle_decay_window: Duration,
    ) {
        Self::render_info_at(
            frame,
            area,
            instance,
            theme,
            idle_decay_window,
            chrono::Utc::now(),
        );
    }

    /// [`render_info`](Self::render_info) at the caller's `now`, which the arc's age is read
    /// against: the age advances with every draw without the arc file being read again.
    pub(crate) fn render_info_at(
        frame: &mut Frame,
        area: Rect,
        instance: &Instance,
        theme: &Theme,
        idle_decay_window: Duration,
        now: chrono::DateTime<chrono::Utc>,
    ) {
        let (metadata_rows, arc_rows) = agent_info_rows(instance);
        let areas = InfoAreas::compute(area, metadata_rows, arc_rows);
        let dim = Style::default().fg(theme.dimmed);
        let sep = || Span::styled("  ·  ", Style::default().fg(theme.border));

        // A dormant (idle-reaped, resumable) structured worker reads "Dormant" in
        // dim amber, distinct from a deliberate Stop or a live Idle. See #2250.
        let (status, status_color) = if instance.is_shown_dormant() {
            ("Dormant".to_string(), theme.dormant())
        } else {
            (
                format!("{:?}", instance.status),
                match instance.status {
                    crate::session::Status::Running => theme.running,
                    crate::session::Status::Waiting => theme.waiting,
                    crate::session::Status::Idle => {
                        theme.idle_color_at_age(instance.idle_age(), idle_decay_window)
                    }
                    crate::session::Status::Unknown => theme.waiting,
                    crate::session::Status::Stopped => theme.dimmed,
                    crate::session::Status::Error => theme.error,
                    crate::session::Status::Starting => theme.dimmed,
                    crate::session::Status::Deleting => theme.waiting,
                    crate::session::Status::Creating => theme.accent,
                },
            )
        };
        let status_row = vec![
            Span::styled("Status: ", dim),
            Span::styled(status, Style::default().fg(status_color)),
            sep(),
            notification(instance, theme),
        ];
        let mut tool_row = Vec::new();
        if !instance.source_profile.is_empty() {
            tool_row.extend([
                Span::styled("Profile: ", dim),
                Span::styled(&instance.source_profile, Style::default().fg(theme.accent)),
                sep(),
            ]);
        }
        tool_row.extend([
            Span::styled("Tool: ", dim),
            Span::styled(&instance.tool, Style::default().fg(theme.accent)),
        ]);

        let mut path = vec![
            Span::styled("Path:    ", dim),
            Span::styled(
                shorten_path(&instance.project_path),
                Style::default().fg(theme.text),
            ),
        ];
        let mut branch = Vec::new();
        match &instance.worktree_info {
            Some(wt) => {
                path.extend([
                    sep(),
                    Span::styled("Main: ", dim),
                    Span::styled(
                        shorten_path(&wt.main_repo_path),
                        Style::default().fg(theme.text),
                    ),
                ]);
                branch.extend([
                    Span::styled("Branch:  ", dim),
                    Span::styled(&wt.branch, Style::default().fg(theme.branch)),
                ]);
                if let Some(base) = wt.base_branch.as_deref() {
                    branch.extend([
                        Span::styled(" → ", dim),
                        Span::styled(base, Style::default().fg(theme.branch)),
                    ]);
                }
            }
            None => branch.push(Span::styled("Branch:  none", dim)),
        }
        branch.push(sep());
        match instance.sandbox_info.as_ref().filter(|s| s.enabled) {
            Some(sandbox) => branch.extend([
                Span::styled("Sandbox: ", dim),
                Span::styled(&sandbox.container_name, Style::default().fg(theme.sandbox)),
            ]),
            None => branch.push(Span::styled("Sandbox: host", dim)),
        }

        let info_lines = vec![
            Line::from(status_row),
            Line::from(tool_row),
            match instance.current_launch_identity() {
                Some(identity) => Line::from(vec![
                    Span::styled("Launch:  ", dim),
                    Span::styled(identity.description(), Style::default().fg(theme.text)),
                ]),
                None => Line::styled("Launch:  unknown", dim),
            },
            Line::from(path),
            Line::from(branch),
        ];
        frame.render_widget(Paragraph::new(info_lines), areas.metadata);
        Self::render_arc_band(frame, areas.arc, instance, theme, now);
    }

    /// A rule with the arc's status and coverage, then each line wrapped into its rows.
    fn render_arc_band(
        frame: &mut Frame,
        area: Rect,
        instance: &Instance,
        theme: &Theme,
        now: chrono::DateTime<chrono::Utc>,
    ) {
        if area.height == 0 {
            return;
        }
        let dim = Style::default().fg(theme.dimmed);
        let lines = arc_view(instance).1;
        let shown = arc_fields_shown(instance);
        let hint = match (shown, lines.is_some()) {
            (true, true) => " · hover a line, click to expand, click a [wN] for its window",
            (false, true) => " · menu: expand",
            _ => "",
        };
        // A rule only heads the lines; alone above the output banner it would read as a
        // doubled border.
        let mut rows = if shown {
            let title = arc_title(
                instance,
                now,
                hint,
                area.width.saturating_sub(2),
                (" Arc: ", " "),
            );
            let used = 1 + unicode_width::UnicodeWidthStr::width(title.as_str()) as u16;
            vec![Line::from(vec![
                Span::styled("─", Style::default().fg(theme.border)),
                Span::styled(title, dim),
                Span::styled(
                    "─".repeat(usize::from(area.width.saturating_sub(used))),
                    Style::default().fg(theme.border),
                ),
            ])]
        } else {
            vec![Line::styled(
                arc_title(instance, now, hint, area.width, ("Arc: ", "")),
                dim,
            )]
        };
        if shown {
            let labels = ["Goal", "Recent", "Pending", "Notes"];
            let cite = dim.underlined();
            let mut previous = None;
            for (index, text) in arc_band_rows(instance, area.width) {
                let label = if previous != Some(index) {
                    labels[index]
                } else {
                    ""
                };
                previous = Some(index);
                let mut spans = vec![Span::styled(
                    format!("{label:<width$}", width = usize::from(ARC_LABEL_WIDTH)),
                    dim,
                )];
                let mut at = 0;
                let cites = if crate::session::work_arc::steno::arc(instance).is_some() {
                    crate::session::work_arc::steno::cite_spans(&text)
                } else {
                    Vec::new()
                };
                for (span, _) in cites {
                    spans.push(Span::styled(
                        text[at..span.start].to_string(),
                        Style::default().fg(theme.text),
                    ));
                    spans.push(Span::styled(text[span.clone()].to_string(), cite));
                    at = span.end;
                }
                spans.push(Span::styled(
                    text[at..].to_string(),
                    Style::default().fg(theme.text),
                ));
                rows.push(Line::from(spans));
            }
        }
        frame.render_widget(Paragraph::new(rows), area);
    }

    fn render_output_cached(
        frame: &mut Frame,
        output: Rect,
        banner: Option<Rect>,
        instance: &Instance,
        cached_output: CachedPreview<'_>,
        scroll_offset: u16,
        theme: &Theme,
    ) {
        // `output.height` is the visible-row count straight from
        // `PreviewLayout`. The error path below returns early, so `parsed_output`
        // is the caller's cached parse by the time the Paragraph uses it.
        let visible_height = output.height as usize;
        // The error path below returns early, so by the time we use
        // `parsed_output` for the output Paragraph the error case has
        // been handled. Until then `parsed_output` is just the cached
        // parse passed in by the caller (renamed for readability).
        let parsed_output = cached_output.text;
        let line_count = parsed_output.map_or(0, |t| t.lines.len());

        // The inner ` Output ` banner is drawn only when `PreviewLayout` gave a
        // banner row; otherwise the body claims the freed row.
        if let Some(banner) = banner {
            let mut block = Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(theme.border))
                .title(" Output ")
                .title_style(Style::default().fg(theme.dimmed));
            if let Some(indicator) =
                format_scroll_indicator(line_count, visible_height, scroll_offset)
            {
                block = block.title_top(
                    Line::from(indicator)
                        .right_aligned()
                        .style(Style::default().fg(theme.dimmed)),
                );
            }
            frame.render_widget(block, banner_block_area(output, banner));
        }
        let inner = output;

        if let Some(error) = instance.last_error.as_deref() {
            let mut error_lines: Vec<Line> = vec![
                Line::from(Span::styled(
                    "Error:",
                    Style::default().fg(theme.error).bold(),
                )),
                Line::from(""),
            ];
            for line in error.split('\n') {
                error_lines.push(Line::from(Span::styled(
                    line.to_string(),
                    Style::default().fg(theme.error),
                )));
            }
            let paragraph = Paragraph::new(error_lines).wrap(Wrap { trim: false });
            frame.render_widget(paragraph, inner);
            return;
        }

        if let Some(output_text) = parsed_output {
            render_scrolled_output(
                frame,
                inner,
                output_text,
                line_count,
                visible_height,
                scroll_offset,
                Style::default().fg(theme.text),
            );
        } else if !cached_output.pending {
            let hint = Paragraph::new("No output available")
                .style(Style::default().fg(theme.dimmed))
                .alignment(Alignment::Center);
            frame.render_widget(hint, inner);
        }
    }
}

/// The `Borders::TOP` block that draws the ` Output ` / ` Terminal Output `
/// banner. It spans the banner row plus the whole output body so its single top
/// border lands on the banner row and `block.inner()` coincides exactly with
/// `output`. Built from `PreviewLayout`'s `output` + `banner` rects so the
/// banner can never be sized independently of the body it caps.
fn banner_block_area(output: Rect, banner: Rect) -> Rect {
    Rect {
        x: output.x,
        y: banner.y,
        width: output.width,
        height: output.height.saturating_add(1),
    }
}

/// Pick the row offset passed to `Paragraph::scroll`. Zero user offset shows
/// the bottom of the cached pane (live-follow). A positive offset scrolls the
/// same number of lines back, saturating at the top of the capture.
///
/// Exposed at crate visibility so the preview drag-select code can map a
/// screen row to the absolute content line under it: the value returned here
/// is the index of the parsed-text line painted on the output pane's top row,
/// so `first_line + (screen_row - pane.y)` is the line beneath any cell.
pub(crate) fn compute_scroll(line_count: usize, visible_height: usize, user_offset: u16) -> u16 {
    if line_count <= visible_height {
        return 0;
    }
    let bottom = (line_count - visible_height) as u16;
    bottom.saturating_sub(user_offset)
}

/// The half-open range of line indices `[top, end)` that a `visible_height`
/// viewport shows at `scroll_offset` into a `line_count`-line snapshot. Pure so
/// the slice math is unit-tested without a `Frame`.
pub(crate) fn visible_line_range(
    line_count: usize,
    visible_height: usize,
    scroll_offset: u16,
) -> (usize, usize) {
    let top = (compute_scroll(line_count, visible_height, scroll_offset) as usize).min(line_count);
    let end = top.saturating_add(visible_height).min(line_count);
    (top, end)
}

/// Render only the visible window of `text` into `area`.
///
/// `Paragraph::new(text).scroll((n, 0))` clones and lays out the WHOLE parsed
/// `Text` every frame, so a deep frozen snapshot (the reading capture can run to
/// thousands of lines) made a fast wheel flick stutter: each frame paid an
/// O(total-lines) clone plus layout, and at a high event rate the renders
/// couldn't keep up. Slicing to just the `visible_height` rows at the current
/// offset first keeps every frame O(visible), so scroll cost is flat no matter
/// how much scrollback is held. Rendered at scroll 0 because the slice already
/// starts at the top visible row.
fn render_scrolled_output(
    frame: &mut Frame,
    area: Rect,
    text: &Text<'static>,
    line_count: usize,
    visible_height: usize,
    scroll_offset: u16,
    style: Style,
) {
    let (top, end) = visible_line_range(line_count, visible_height, scroll_offset);
    let visible: Vec<Line<'static>> = text.lines[top..end].to_vec();
    frame.render_widget(Paragraph::new(Text::from(visible)).style(style), area);
}

/// Render a tmux-style ` [offset/max] ` indicator when the user has scrolled
/// back. Returns `None` while live-following or when the content fits in view.
pub fn format_scroll_indicator(
    line_count: usize,
    visible_height: usize,
    user_offset: u16,
) -> Option<String> {
    if user_offset == 0 || line_count <= visible_height {
        return None;
    }
    let max_offset = (line_count - visible_height) as u16;
    let clamped = user_offset.min(max_offset);
    Some(format!(" [{}/{}] ", clamped, max_offset))
}

/// Parse a captured ANSI string into a ratatui `Text`.
///
/// Visible at the module level so `PreviewCache::ensure_parsed` can
/// call it from `src/tui/home/preview.rs` to drive the cache.
///
/// OSC 8 is stripped rather than carried: `ansi-to-tui` drops the visible text
/// around an ST-terminated OSC (#1181), and a ratatui cell has no attribute to
/// hold a hyperlink target anyway. The targets are kept beside the text in
/// `PreviewCache::links` and re-anchored by `crate::tui::links`.
pub fn parse_output_text(content: &str) -> Text<'static> {
    let cleaned = crate::tmux::utils::strip_osc_st(content);
    cleaned.into_text().unwrap_or_else(|_| Text::from(cleaned))
}

fn shorten_path(path: &str) -> String {
    let path_buf = std::path::PathBuf::from(path);

    if let Some(home) = dirs::home_dir() {
        if let (Ok(canonical_path), Ok(canonical_home)) =
            (path_buf.canonicalize(), home.canonicalize())
        {
            return crate::util::collapse_home(
                &canonical_path.to_string_lossy(),
                &canonical_home.to_string_lossy(),
            );
        }
        return crate::util::collapse_home(path, &home.to_string_lossy());
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pins `$HOME` so the read inside `shorten_path` cannot see a value another
    /// test set. `isolate_home` holds the process-global env lock for the guard's
    /// lifetime and restores `$HOME` on Drop, before the tempdir is deleted.
    #[test]
    #[serial_test::serial]
    fn shorten_path_abbreviates_home() {
        let home = tempfile::TempDir::new().expect("temp home");
        let _home = crate::session::test_support::isolate_home(home.path());
        let home_str = home.path().to_str().expect("utf-8 temp home");

        for (case, path, expect) in [
            (
                "a path under home",
                format!("{home_str}/projects/myapp"),
                "~/projects/myapp",
            ),
            ("home itself", home_str.to_string(), "~"),
            // A sibling whose name merely starts with the home path.
            (
                "a similar prefix",
                format!("{home_str}extra/not/home"),
                &*format!("{home_str}extra/not/home"),
            ),
            (
                "a trailing slash",
                format!("{home_str}/projects/"),
                "~/projects/",
            ),
        ] {
            assert_eq!(shorten_path(&path), expect, "{case}");
        }
    }

    #[test]
    fn test_shorten_path_empty() {
        let path = "";
        let shortened = shorten_path(path);
        assert_eq!(shortened, "");
    }

    // Single source of truth for the preview split, pinning the row arithmetic
    // that #1521 / #1570 / #1604 each got wrong in a different derivation.
    fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn layout_hidden_info_gives_output_the_whole_area() {
        // Header toggled off (or compact): no header, no banner, output == area.
        let area = rect(0, 0, 80, 40);
        let l = PreviewLayout::compute(area, false, false, 7);
        assert_eq!(l.info, None);
        assert_eq!(l.banner, None);
        assert_eq!(l.output, area);
        // Compact forces the same regardless of the toggle.
        assert_eq!(PreviewLayout::compute(area, true, true, 7).output, area);
    }

    #[test]
    fn layout_shown_info_carves_header_plus_banner_once() {
        let area = rect(2, 3, 80, 40);
        let l = PreviewLayout::compute(area, false, true, 7);
        assert_eq!(l.info, Some(rect(2, 3, 80, 9)));
        assert_eq!(l.banner, Some(rect(2, 12, 80, 1)));
        assert_eq!(l.output, rect(2, 13, 80, 30));
        let block_area = banner_block_area(l.output, l.banner.unwrap());
        assert_eq!(block_area, rect(2, 12, 80, 31));
        // Metadata and resources beside the badges, the arc band under all three.
        let info = InfoAreas::compute(l.info.unwrap(), 4, 3);
        assert_eq!(info.metadata, rect(2, 3, 38, 4));
        assert_eq!(info.resources, rect(2, 7, 38, 2));
        assert_eq!(info.badges, rect(42, 3, 40, 6));
        assert_eq!(info.arc, rect(2, 9, 80, 3));
    }

    #[test]
    fn layout_preserves_output_in_shallow_panes() {
        for height in [0, 3, 8, 9] {
            let area = rect(0, 0, 80, height);
            let layout = PreviewLayout::compute(area, false, true, 4);
            assert_eq!(layout.output, area);
            assert!(layout.info.is_none());
            assert!(layout.banner.is_none());
        }
    }

    // End to end: a captured screen exactly as tall as the banner-less output,
    // live-following. Scroll must be 0 so the top row stays on screen (#1604).
    #[test]
    fn full_height_capture_does_not_scroll_when_banner_hidden() {
        let area = rect(0, 0, 80, 40);
        let l = PreviewLayout::compute(area, false, false, 7);
        let visible = l.output.height as usize;
        assert_eq!(visible, 40);
        assert_eq!(compute_scroll(visible, visible, 0), 0);
    }

    #[test]
    fn compute_scroll_live_follow_when_content_fits() {
        assert_eq!(compute_scroll(5, 10, 0), 0);
        assert_eq!(compute_scroll(5, 10, 20), 0);
    }

    #[test]
    fn compute_scroll_sticks_to_bottom_with_zero_offset() {
        assert_eq!(compute_scroll(100, 20, 0), 80);
    }

    #[test]
    fn compute_scroll_walks_back_by_offset() {
        assert_eq!(compute_scroll(100, 20, 15), 65);
    }

    #[test]
    fn compute_scroll_saturates_at_top() {
        assert_eq!(compute_scroll(100, 20, 500), 0);
    }

    #[test]
    fn visible_line_range_slices_only_the_viewport() {
        // Content fits: the whole snapshot is the window.
        assert_eq!(visible_line_range(5, 10, 0), (0, 5));
        // Live edge (offset 0): the last `visible_height` lines.
        assert_eq!(visible_line_range(100, 20, 0), (80, 100));
        // Walked back 15: window slides up by 15, still 20 rows tall.
        assert_eq!(visible_line_range(100, 20, 15), (65, 85));
        // Saturated past the top: pinned to the first 20 rows, never negative.
        assert_eq!(visible_line_range(100, 20, 500), (0, 20));
    }

    #[test]
    fn scroll_indicator_hidden_when_live() {
        assert_eq!(format_scroll_indicator(100, 20, 0), None);
    }

    #[test]
    fn scroll_indicator_hidden_when_content_fits() {
        assert_eq!(format_scroll_indicator(10, 20, 5), None);
    }

    #[test]
    fn scroll_indicator_reports_position_and_max() {
        assert_eq!(
            format_scroll_indicator(100, 20, 15),
            Some(" [15/80] ".to_string())
        );
    }

    #[test]
    fn scroll_indicator_clamps_to_max() {
        assert_eq!(
            format_scroll_indicator(100, 20, 500),
            Some(" [80/80] ".to_string())
        );
    }

    #[test]
    fn info_panel_marks_arc_not_applicable_for_tools_without_work_arcs() {
        use ratatui::{backend::TestBackend, Terminal};
        let theme = crate::tui::styles::load_theme("empire");
        let mut session = Instance::new("plain", "/tmp/plain");
        session.tool = "claude".into();
        assert!(!crate::session::work_arc::supported(&session));
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|frame| {
                Preview::render_info(frame, frame.area(), &session, &theme, Duration::ZERO)
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = (0..buffer.area.height)
            .map(|y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Arc: n/a"), "{text}");
        assert!(!text.contains("Arc: off"), "{text}");
    }

    /// The info header as `render_preview` sizes it: metadata, resources, arc band.
    fn info_rows(session: &Instance, width: u16) -> Vec<String> {
        use ratatui::{backend::TestBackend, Terminal};
        let theme = crate::tui::styles::load_theme("empire");
        let height = agent_info_height(session) + RESOURCE_ROWS;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                Preview::render_info(frame, frame.area(), session, &theme, Duration::ZERO)
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn a_loaded_steno_arc_shows_its_fields_without_the_consent_switch() {
        use crate::session::work_arc::{steno::ArcLines, StenoArc};
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        session.tool = "claude".into();
        session.agent_session_id = Some("native-id".into());
        assert!(!session.work_arc_enabled);

        // Flag off, no arc: one status line, as before.
        assert_eq!(agent_info_rows(&session), (5, 1));
        let rows = info_rows(&session, 120);
        assert!(rows[7].contains("Arc: off"), "{rows:#?}");
        assert!(!rows[7].contains("expand"), "{rows:#?}");
        let band = Rect::new(0, 7, 120, 1);
        assert_eq!(arc_line_at(band, &session, 5, 8), None);

        // Flag off, arc present: the four fields, their height and their hit rows.
        crate::session::work_arc::steno::set_for_test(
            &mut session,
            Some(StenoArc {
                lines: ArcLines {
                    goal: "Ship the arc panel [w5]".into(),
                    recent: "Ran the suite [w6]".into(),
                    pending: "Open the PR [w6]".into(),
                    notes: "Unknown".into(),
                },
                covered: "covered through w6".into(),
                at: chrono::Utc::now(),
                generated_at: None,
                current: true,
                path: "/tmp/arc.json".into(),
            }),
        );
        assert_eq!(agent_info_rows(&session), (5, 9));
        let rows = info_rows(&session, 120);
        assert!(rows[7].contains("Arc: current"), "{rows:#?}");
        assert!(rows[7].contains("click to expand"), "{rows:#?}");
        assert!(!rows[7].contains("menu: expand"), "{rows:#?}");
        assert!(
            rows[8].starts_with("Goal      Ship the arc panel"),
            "{rows:#?}"
        );
        let band = Rect::new(0, 7, 120, 9);
        assert_eq!(arc_line_at(band, &session, 5, 8), Some(0));
        assert_eq!(arc_line_at(band, &session, 5, 14), Some(3));

        // A stale arc with the flag off shows the same fields under a stale title.
        let mut stale = crate::session::work_arc::steno::arc(&session)
            .unwrap()
            .clone();
        stale.current = false;
        crate::session::work_arc::steno::set_for_test(&mut session, Some(stale));
        assert_eq!(agent_info_rows(&session), (5, 9));
        let rows = info_rows(&session, 120);
        assert!(rows[7].contains("Arc: stale"), "{rows:#?}");
        assert!(
            rows[8].starts_with("Goal      Ship the arc panel"),
            "{rows:#?}"
        );

        // Flag on is unchanged.
        session.work_arc_enabled = true;
        assert_eq!(agent_info_rows(&session), (5, 9));
    }

    /// The info header drawn at the caller's `now`.
    fn info_rows_at(
        session: &Instance,
        width: u16,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Vec<String> {
        use ratatui::{backend::TestBackend, Terminal};
        let theme = crate::tui::styles::load_theme("empire");
        let height = agent_info_height(session) + RESOURCE_ROWS;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                Preview::render_info_at(frame, frame.area(), session, &theme, Duration::ZERO, now)
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    const TITLE_HINT: &str = " · hover a line, click to expand, click a [wN] for its window";

    /// A session whose loaded arc has `covered` as its stamp.
    fn arc_session(
        covered: &str,
        current: bool,
        generated_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Instance {
        use crate::session::work_arc::{steno::ArcLines, StenoArc};
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        session.tool = "claude".into();
        session.agent_session_id = Some("native-id".into());
        crate::session::work_arc::steno::set_for_test(
            &mut session,
            Some(StenoArc {
                lines: ArcLines {
                    goal: "Ship [w5]".into(),
                    recent: "Ran [w6]".into(),
                    pending: "PR [w6]".into(),
                    notes: "Unknown".into(),
                },
                covered: covered.into(),
                at: chrono::Utc::now(),
                generated_at,
                current,
                path: "/tmp/arc.json".into(),
            }),
        );
        session
    }

    /// The arc rule row of the panel drawn `width` wide, without its border dashes.
    fn title_row(session: &Instance, width: u16, now: chrono::DateTime<chrono::Utc>) -> String {
        let rows = info_rows_at(session, width, now);
        // A wide character fills two cells; the second reads as a space in the buffer.
        let mut text = String::new();
        let mut skip = false;
        for ch in rows[7].chars() {
            if std::mem::take(&mut skip) {
                continue;
            }
            skip = unicode_width::UnicodeWidthChar::width(ch) == Some(2);
            text.push(ch);
        }
        text.trim_matches('─').trim().to_string()
    }

    /// The columns of `stamp` a title shows after `marker` (what follows the status and age).
    fn shown_stamp_columns(title: &str, marker: &str, stamp: &str) -> usize {
        use unicode_width::UnicodeWidthStr;
        let Some((_, after)) = title.split_once(marker) else {
            return 0;
        };
        let common: String = after
            .chars()
            .zip(stamp.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a)
            .collect();
        common.width()
    }

    /// What the title was before the age existed: status, stamp and hint clipped once.
    fn title_before_age(status: &str, covered: &str, width: u16) -> String {
        let text = format!(" Arc: {status}, {covered}{TITLE_HINT} ");
        clip_info_text(&text, width.saturating_sub(2))
            .trim()
            .to_string()
    }

    #[test]
    fn the_arc_title_without_an_age_is_unchanged_and_with_one_keeps_the_head() {
        use unicode_width::UnicodeWidthStr;
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let four_min = Some(now - chrono::Duration::minutes(4));
        for covered in [
            "covered through w31 (turns 301-310); reduced w1-w31, ok.",
            "covered through 日本語 w6 (turns 51-53, partial); reduced w1-w6",
        ] {
            let stamp = covered.width();
            for current in [true, false] {
                let status = if current { "current" } else { "stale" };
                let plain = arc_session(covered, current, None);
                let aged = arc_session(covered, current, four_min);
                for width in 25..=130u16 {
                    let old = title_before_age(status, covered, width);
                    // No age: identical to before, at every width.
                    assert_eq!(title_row(&plain, width, now), old, "no age, {width}");

                    let new = title_row(&aged, width, now);
                    assert!(new.starts_with(&format!("Arc: {status}")), "{width}: {new}");
                    let aged_cols = shown_stamp_columns(&new, "4 min ago, ", covered);
                    let head_w = format!(" Arc: {status}, 4 min ago").width();
                    if head_w <= usize::from(width) - 2 {
                        // The age wins; the stamp is clipped to what is left, or is absent.
                        assert!(
                            new.contains(&format!("{status}, 4 min ago")),
                            "{width}: {new}"
                        );
                        assert!(
                            aged_cols == 0 || aged_cols >= stamp.min(3),
                            "{width}: {new}"
                        );
                        if aged_cols == 0 {
                            assert!(new.ends_with("4 min ago"), "{width}: {new}");
                        }
                    } else {
                        assert_eq!(new, old, "age dropped before the status word, {width}");
                    }
                    // Room for everything: the age is there.
                    if width >= 100 && stamp < 70 {
                        assert!(new.contains(", 4 min ago, "), "{width}: {new}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_age_wins_over_the_stamp_and_the_head_stands_alone_below_three_columns() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let covered = "covered through w31 (turns 301-310); reduced w1-w31, ok.";
        let session = arc_session(covered, true, Some(now - chrono::Duration::minutes(4)));
        // The age wins over the stamp: where main showed the whole stamp (74-84) it is clipped.
        for width in [74, 79, 84] {
            let title = title_row(&session, width, now);
            assert!(
                title.contains("current, 4 min ago, covered"),
                "{width}: {title}"
            );
            assert!(
                !title.contains(covered) && title.ends_with('…'),
                "{width}: {title}"
            );
        }
        for width in [85, 100] {
            let title = title_row(&session, width, now);
            assert!(
                title.contains(&format!("current, 4 min ago, {covered}")),
                "{width}: {title}"
            );
        }
        // Three stamp columns is the boundary: 32 shows "cov…", 31 shows the head alone.
        assert_eq!(
            title_row(&session, 32, now),
            "Arc: current, 4 min ago, cov…"
        );
        assert_eq!(title_row(&session, 31, now), "Arc: current, 4 min ago");
        assert_eq!(title_row(&session, 26, now), "Arc: current, 4 min ago");
        // The head does not fit: the age goes before the status word is clipped.
        assert_eq!(
            title_row(&session, 25, now),
            title_before_age("current", covered, 25)
        );
        // With no age the narrow titles keep a partial stamp, not just the status word.
        let plain = arc_session(covered, true, None);
        for width in [25, 40, 60, 73] {
            let title = title_row(&plain, width, now);
            assert!(title.starts_with("Arc: current, c"), "{width}: {title}");
        }
    }

    #[test]
    fn the_plain_arc_row_with_a_loaded_arc_carries_the_age_and_the_menu_hint() {
        // `render_arc_band` draws this row only without a Steno arc, so the title function is
        // called as it would be: no rule, the "menu: expand" hint, no trailing space.
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let session = arc_session(
            "covered through w6",
            true,
            Some(now - chrono::Duration::minutes(4)),
        );
        let row = |width| arc_title(&session, now, " · menu: expand", width, ("Arc: ", ""));
        assert_eq!(
            row(120),
            "Arc: current, 4 min ago, covered through w6 · menu: expand"
        );
        // The hint is clipped first, then the stamp; the head stands alone below 3 columns.
        assert_eq!(
            row(50),
            "Arc: current, 4 min ago, covered through w6 · men…"
        );
        assert_eq!(row(29), "Arc: current, 4 min ago, cov…");
        assert_eq!(row(28), "Arc: current, 4 min ago");
        assert_eq!(row(23), "Arc: current, 4 min ago");
        // The head does not fit: no age, and the status word is clipped as it always was.
        assert_eq!(
            row(22),
            clip_info_text("Arc: current, covered through w6 · menu: expand", 22)
        );
    }

    #[test]
    fn an_empty_stamp_never_clips_the_head_at_its_exact_fit_width() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let session = arc_session("", true, Some(now - chrono::Duration::minutes(4)));
        // " Arc: current, 4 min ago" is 24 columns and the title has width - 2 to itself.
        for width in [26u16, 27, 28, 40] {
            let title = title_row(&session, width, now);
            assert!(
                title.starts_with("Arc: current, 4 min ago"),
                "{width}: {title}"
            );
            assert!(!title.contains("ag…"), "{width}: {title}");
        }
        // One column short, the age goes before the status word is clipped.
        let short = title_row(&session, 25, now);
        assert!(
            !short.contains("min ago") && short.starts_with("Arc: current"),
            "{short}"
        );
    }

    #[test]
    fn the_hidden_fields_row_is_the_plain_status_clipped() {
        let now = chrono::Utc::now();
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        session.tool = "claude".into();
        session.agent_session_id = Some("native-id".into());
        assert!(!arc_fields_shown(&session));
        for width in [8u16, 9, 20, 60] {
            let rows = info_rows_at(&session, width, now);
            let row = rows[7].trim_end().to_string();
            assert_eq!(row, clip_info_text("Arc: off", width).trim_end(), "{width}");
        }
    }

    #[test]
    fn the_arc_title_carries_the_age_and_drops_the_hint_then_the_stamp_first() {
        use crate::session::work_arc::{steno::ArcLines, StenoArc};
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        session.tool = "claude".into();
        session.agent_session_id = Some("native-id".into());
        let set = |session: &mut Instance, current, generated_at| {
            crate::session::work_arc::steno::set_for_test(
                session,
                Some(StenoArc {
                    lines: ArcLines {
                        goal: "Ship [w5]".into(),
                        recent: "Ran [w6]".into(),
                        pending: "PR [w6]".into(),
                        notes: "Unknown".into(),
                    },
                    covered: "covered through w6".into(),
                    at: now,
                    generated_at,
                    current,
                    path: "/tmp/arc.json".into(),
                }),
            );
        };
        let title = |session: &Instance, width, now| info_rows_at(session, width, now)[7].clone();
        let four_min_ago = Some(now - chrono::Duration::minutes(4));

        // Current, stale, and failed-read each carry the age.
        set(&mut session, true, four_min_ago);
        let wide = title(&session, 120, now);
        assert!(
            wide.contains("Arc: current, 4 min ago, covered through w6 · hover"),
            "{wide}"
        );
        set(&mut session, false, four_min_ago);
        assert!(title(&session, 120, now).contains("Arc: stale, 4 min ago, covered"));
        // A failed read keeps the last good arc: stale, flagged, with its own age.
        let mut failed = crate::session::work_arc::steno::arc(&session)
            .unwrap()
            .clone();
        failed.current = false;
        crate::session::work_arc::steno::set_failed_for_test(&mut session, failed);
        assert!(
            title(&session, 120, now).contains("Arc: stale (last read failed), 4 min ago, covered"),
            "{}",
            title(&session, 120, now)
        );

        // The age advances with the clock alone: nothing is re-read.
        set(&mut session, true, four_min_ago);
        let later = now + chrono::Duration::minutes(56);
        assert!(title(&session, 120, later).contains("Arc: current, 1 h ago,"));

        // Missing, unparsable (stored as none) and far-future stamps show no age.
        set(&mut session, true, None);
        assert!(title(&session, 120, now).contains("Arc: current, covered through w6"));
        set(&mut session, true, Some(now + chrono::Duration::hours(2)));
        assert!(title(&session, 120, now).contains("Arc: current, covered through w6"));
        set(
            &mut session,
            true,
            Some(now + chrono::Duration::seconds(30)),
        );
        assert!(title(&session, 120, now).contains("Arc: current, just now, covered"));

        // Narrow: the hint is clipped first, then the covered stamp; the age outlives both.
        set(&mut session, true, four_min_ago);
        let mid = title(&session, 60, now);
        assert!(
            mid.contains("Arc: current, 4 min ago, covered through w6"),
            "{mid}"
        );
        assert!(
            !mid.contains("click to expand") && mid.contains("…"),
            "{mid}"
        );
        // Too narrow for a stamp fragment: the head (status and age) stands alone.
        let narrow = title(&session, 30, now);
        assert!(narrow.contains("Arc: current, 4 min ago "), "{narrow}");
        assert!(!narrow.contains("cov"), "{narrow}");
        // Too narrow for much of anything: the status word is what stays.
        let tiny = title(&session, 14, now);
        assert!(tiny.contains("Arc: curr"), "{tiny}");
    }

    #[test]
    fn info_panel_shows_the_stenographer_arc_for_claude_and_pi() {
        use crate::session::work_arc::{steno::ArcLines, StenoArc};
        let steno = |current| StenoArc {
            lines: ArcLines {
                goal: "Ship the arc panel [w5]".into(),
                recent: "Ran the suite [w6]".into(),
                pending: "Open the PR [w6]".into(),
                notes: "Unknown".into(),
            },
            covered: "covered through w6 (turns 51-53, partial); reduced w1-w6".into(),
            at: chrono::Utc::now(),
            generated_at: None,
            current,
            path: "/tmp/arc.json".into(),
        };
        for tool in ["claude", "pi"] {
            let mut session = Instance::new("synthetic", "/tmp/synthetic");
            session.tool = tool.into();
            session.agent_session_id = Some("native-id".into());
            assert!(
                info_rows(&session, 120).join("\n").contains("Arc: off"),
                "{tool}"
            );
            session.work_arc_enabled = true;
            if tool == "claude" {
                assert!(info_rows(&session, 120).join("\n").contains("Arc: missing"));
            }
            crate::session::work_arc::steno::set_for_test(&mut session, Some(steno(false)));
            let rows = info_rows(&session, 120);
            // metadata 0-4, resources 5-6, arc rule 7, then two rows per line
            assert!(
                rows[7].contains("Arc: stale, covered through w6 (turns 51-53, partial)"),
                "{rows:#?}"
            );
            assert!(rows[7].contains("click to expand"), "{rows:#?}");
            for (row, line) in [
                (8, "Goal      Ship the arc panel [w5]"),
                (10, "Recent    Ran the suite [w6]"),
                (12, "Pending   Open the PR [w6]"),
                (14, "Notes     Unknown"),
            ] {
                assert!(rows[row].starts_with(line), "{tool} {row}: {rows:#?}");
            }
            crate::session::work_arc::steno::set_for_test(&mut session, Some(steno(true)));
            assert!(info_rows(&session, 120)[7].contains("Arc: current, covered"));
        }
    }

    #[test]
    fn arc_lines_wrap_into_two_full_width_rows_and_clip_with_a_cue() {
        use crate::session::work_arc::{steno::ArcLines, StenoArc};
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        session.tool = "claude".into();
        session.agent_session_id = Some("native-id".into());
        session.work_arc_enabled = true;
        let long = "word ".repeat(60);
        crate::session::work_arc::steno::set_for_test(
            &mut session,
            Some(StenoArc {
                lines: ArcLines {
                    goal: long.clone(),
                    recent: "Short [w2]".into(),
                    pending: "Unknown".into(),
                    notes: "Unknown".into(),
                },
                covered: "covered through w2; reduced w1-w2".into(),
                at: chrono::Utc::now(),
                generated_at: None,
                current: true,
                path: "/tmp/arc.json".into(),
            }),
        );
        let rows = info_rows(&session, 80);
        // Full width: the arc rows use columns the badge column takes above them.
        assert!(rows[8].trim_end().chars().count() > 70, "{rows:#?}");
        assert!(rows[9].starts_with("          word"), "{rows:#?}");
        assert!(rows[9].trim_end().ends_with('…'), "{rows:#?}");
        assert!(rows[10].starts_with("Recent    Short [w2]"), "{rows:#?}");
        assert_eq!(rows.len(), 16);
    }

    #[test]
    fn metadata_packs_into_five_rows_with_the_notification_bell() {
        use crate::session::{Status, WorktreeInfo};
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        session.tool = "claude".into();
        session.source_profile = "personal".into();
        session.worktree_info = Some(WorktreeInfo {
            branch: "feature/x".into(),
            main_repo_path: "/repo".into(),
            managed_by_aoe: true,
            created_at: crate::time::Timestamp::now(),
            base_branch: Some("main".into()),
        });
        let rows = info_rows(&session, 140);
        assert!(rows[0].starts_with("Status: "), "{rows:#?}");
        assert!(rows[1].contains("Profile: personal"), "{rows:#?}");
        assert!(rows[1].contains("Tool: claude"), "{rows:#?}");
        assert!(rows[3].contains("Main: /repo"), "{rows:#?}");
        assert!(rows[4].contains("Branch:  feature/x → main"), "{rows:#?}");
        assert!(rows[4].contains("Sandbox: host"), "{rows:#?}");
        // The bell is two cells wide, so compare words rather than columns.
        let first_row = |session: &Instance| {
            info_rows(session, 140)[0]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        for (status, unread, bell) in [
            (Status::Error, true, "🔔 error"),
            (Status::Waiting, true, "🔔 waiting"),
            (Status::Idle, true, "🔔 message"),
        ] {
            session.status = status;
            session.unread = unread;
            assert!(first_row(&session).contains(bell), "{status:?}");
        }
        session.unread = false;
        let quiet = first_row(&session);
        assert!(
            quiet.contains('🔔') && !quiet.contains("message"),
            "{quiet}"
        );
    }

    #[test]
    fn arc_line_at_maps_rows_to_lines_only_while_shown() {
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        let band = Rect::new(0, 10, 80, 9);
        assert_eq!(arc_line_at(band, &session, 5, 12), None, "arc off");
        session.work_arc_enabled = true;
        assert_eq!(arc_line_at(band, &session, 5, 10), None, "the rule row");
        for (row, line) in [(11, 0), (12, 0), (13, 1), (16, 2), (18, 3)] {
            assert_eq!(arc_line_at(band, &session, 5, row), Some(line), "row {row}");
        }
        assert_eq!(arc_line_at(band, &session, 5, 19), None, "below the band");
    }

    #[test]
    fn arc_cite_at_finds_the_window_under_the_pointer() {
        use crate::session::work_arc::{
            steno::ArcLines, ArcIdentity, StenoArc, StoredArc, WorkArc,
        };
        use ratatui::{backend::TestBackend, style::Modifier, Terminal};
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        session.tool = "claude".into();
        session.agent_session_id = Some("native-id".into());
        session.work_arc_enabled = true;
        crate::session::work_arc::steno::set_for_test(
            &mut session,
            Some(StenoArc {
                lines: ArcLines {
                    goal: "Ship it [w1-w3, w6]".into(),
                    recent: "Ran tests [w9]".into(),
                    pending: "Unknown".into(),
                    notes: "Unknown".into(),
                },
                covered: String::new(),
                at: chrono::Utc::now(),
                generated_at: None,
                current: true,
                path: "/tmp/arc.json".into(),
            }),
        );
        let band = Rect::new(2, 10, 80, 9);
        // Goal row: label (10 columns), then "Ship it " (8), then the cite.
        let cite_col = band.x + 10 + 8;
        assert_eq!(
            arc_cite_at(band, &session, cite_col, 11),
            Some(vec![1, 2, 3, 6])
        );
        assert_eq!(
            arc_cite_at(band, &session, cite_col + 10, 11),
            Some(vec![1, 2, 3, 6])
        );
        assert_eq!(
            arc_cite_at(band, &session, cite_col + 11, 11),
            None,
            "past the cite"
        );
        assert_eq!(
            arc_cite_at(band, &session, band.x + 12, 11),
            None,
            "on the text"
        );
        assert_eq!(
            arc_cite_at(band, &session, band.x + 10 + 10, 13),
            Some(vec![9])
        );
        let theme = crate::tui::styles::load_theme("empire");
        let area = Rect::new(0, 0, 120, agent_info_height(&session) + RESOURCE_ROWS);
        let (metadata, arc) = agent_info_rows(&session);
        let rendered_band = InfoAreas::compute(area, metadata, arc).arc;
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| {
                Preview::render_info(frame, frame.area(), &session, &theme, Duration::ZERO)
            })
            .unwrap();
        let (col, row) = (rendered_band.x + ARC_LABEL_WIDTH + 8, rendered_band.y + 1);
        let cell = &terminal.backend().buffer()[(col, row)];
        assert_eq!(cell.symbol(), "[");
        assert!(cell.modifier.contains(Modifier::UNDERLINED));
        session.work_arc_enabled = false;
        assert!(
            arc_cite_at(band, &session, cite_col, 11).is_some(),
            "a loaded Steno arc is clickable without the consent switch"
        );

        session.work_arc_enabled = true;
        session.tool = "pi".into();
        session.agent_session_id = Some("synthetic-pi".into());
        crate::session::work_arc::steno::set_for_test(&mut session, None);
        session.work_arc.record = Some(StoredArc {
            identity: ArcIdentity {
                session_id: session.id.clone(),
                pi_id: "synthetic-pi".into(),
                launch_id: "launch".into(),
                generation: 0,
                leaf: "leaf".into(),
            },
            at: chrono::Utc::now(),
            arc: WorkArc {
                goal: "Keep [w1] as text".into(),
                now: "Reported progress".into(),
                remaining: "Unknown".into(),
                next: "Review".into(),
            },
            selected_route: "fake/route".into(),
            provider: "fake".into(),
            model: "model".into(),
            usage: None,
        });
        assert_eq!(arc_view(&session).1.unwrap()[0].1, "Keep [w1] as text");
        let area = Rect::new(0, 0, 120, agent_info_height(&session) + RESOURCE_ROWS);
        let (metadata, arc) = agent_info_rows(&session);
        let band = InfoAreas::compute(area, metadata, arc).arc;
        let (col, row) = (band.x + ARC_LABEL_WIDTH + 5, band.y + 1);
        assert_eq!(arc_line_at(band, &session, col, row), Some(0));
        assert_eq!(arc_cite_at(band, &session, col, row), None);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| {
                Preview::render_info(frame, frame.area(), &session, &theme, Duration::ZERO)
            })
            .unwrap();
        let cell = &terminal.backend().buffer()[(col, row)];
        assert_eq!(cell.symbol(), "[");
        assert!(!cell.modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn wrap_rows_breaks_at_spaces_and_marks_a_cut() {
        assert_eq!(
            wrap_rows("done it [w1, w3] ok", 13, 3),
            ["done it", "[w1, w3] ok"]
        );
        assert_eq!(wrap_rows("one two three", 7, 3), ["one two", "three"]);
        assert_eq!(
            wrap_rows("one two three four", 7, 2),
            ["one two", "three …"]
        );
        assert_eq!(wrap_rows("abcdefghij", 5, 2), ["abcd…"]);
        assert!(wrap_rows("", 5, 2).is_empty());
    }

    #[test]
    fn work_arc_info_buffer_shows_four_bounded_fields_states_and_expand_hint() {
        use crate::session::work_arc::{ArcIdentity, ArcStatus, StoredArc, WorkArc};
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        session.tool = "pi".into();
        session.agent_session_id = Some("synthetic-pi".into());
        session.work_arc_enabled = true;
        for (status, width) in [
            (ArcStatus::Missing, 55),
            (ArcStatus::Loading, 140),
            (ArcStatus::Stale, 140),
            (ArcStatus::Failed, 55),
            (ArcStatus::Failed, 140),
            (ArcStatus::Unavailable, 55),
        ] {
            session.work_arc_status = Some(status);
            if status == ArcStatus::Stale {
                session.work_arc.record = Some(StoredArc {
                    identity: ArcIdentity {
                        session_id: session.id.clone(),
                        pi_id: "synthetic-pi".into(),
                        launch_id: "launch".into(),
                        generation: 0,
                        leaf: "leaf".into(),
                    },
                    at: chrono::Utc::now(),
                    arc: WorkArc {
                        goal: "Goal evidence ".repeat(20),
                        now: "Reported progress".into(),
                        remaining: "Unknown".into(),
                        next: "Review".into(),
                    },
                    selected_route: "fake/route".into(),
                    provider: "fake".into(),
                    model: "model".into(),
                    usage: None,
                });
            }
            if status == ArcStatus::Failed {
                session.agent_session_id = Some("successor-pi".into());
            }
            let rows = info_rows(&session, width);
            let text = rows.join("\n");
            assert!(
                text.contains(status.label().split_whitespace().next().unwrap()),
                "{text}"
            );
            for (row, label) in [(8, "Goal"), (10, "Recent"), (12, "Pending"), (14, "Notes")] {
                assert!(rows[row].starts_with(label), "{text}");
            }
            if status == ArcStatus::Stale {
                assert!(
                    rows[9].trim_end().ends_with('…'),
                    "clipped Goal has a cue: {text}"
                );
                assert!(rows[7].contains("click to expand"), "{text}");
                let covered = session
                    .work_arc
                    .record
                    .as_ref()
                    .unwrap()
                    .at
                    .with_timezone(&chrono::Local)
                    .format("%m-%d %H:%M %:z")
                    .to_string();
                assert!(
                    text.contains(&covered),
                    "covered time includes local UTC offset: {text}"
                );
            }
            if status == ArcStatus::Failed {
                assert!(
                    text.contains("carried"),
                    "successor cue must be distinguished from same-conversation staleness: {text}"
                );
                if width == 140 {
                    assert!(text.contains("carried forward"), "{text}");
                }
            }
            assert!(
                rows[5].trim().is_empty() && rows[6].trim().is_empty(),
                "arc cannot spill into resources: {text}"
            );
        }
    }

    #[test]
    fn work_arc_geometry_keeps_fields_resources_and_output_separate() {
        let mut session = Instance::new("synthetic", "/tmp/synthetic");
        session.tool = "pi".into();
        session.work_arc_enabled = true;
        for (width, height) in [(140, 40), (55, 30), (30, 8)] {
            let area = Rect::new(0, 0, width, height);
            let metadata = agent_info_height(&session);
            assert_eq!(metadata, 14);
            let layout = PreviewLayout::compute(area, false, true, metadata);
            if height == 8 {
                assert_eq!(layout.output, area);
            }
            if let Some(info) = layout.info {
                let (rows, arc) = agent_info_rows(&session);
                let areas = InfoAreas::compute(info, rows, arc);
                assert_eq!(areas.resources.y, areas.metadata.bottom());
                assert_eq!(areas.resources.height, RESOURCE_ROWS);
                assert!(areas.badges.x > areas.metadata.right());
                assert_eq!(areas.badges.bottom(), areas.arc.y);
                assert_eq!(areas.arc.y, areas.resources.bottom());
                assert_eq!((areas.arc.x, areas.arc.width), (info.x, info.width));
                assert!(layout.output.y > areas.arc.bottom());
            }
            assert_eq!(
                PreviewLayout::compute(area, true, true, metadata).output,
                area
            );
            assert_eq!(
                PreviewLayout::compute(area, false, false, metadata).output,
                area
            );
        }
    }

    #[test]
    fn output_banner_row_is_identical_across_info_variants() {
        use crate::session::WorktreeInfo;
        let mut rows = Vec::new();
        for tool in ["claude", "pi"] {
            for worktree in [None, Some(None), Some(Some("main".to_string()))] {
                let mut s = Instance::new("synthetic", "/tmp/synthetic");
                s.tool = tool.into();
                s.worktree_info = worktree.map(|base_branch| WorktreeInfo {
                    branch: "feature/x".into(),
                    main_repo_path: "/repo".into(),
                    managed_by_aoe: true,
                    created_at: crate::time::Timestamp::now(),
                    base_branch,
                });
                let area = Rect::new(0, 0, 100, 40);
                let layout = PreviewLayout::compute(area, false, true, agent_info_height(&s));
                rows.push((layout.banner.map(|b| b.y), layout.output));
            }
        }
        assert!(rows[0].0.is_some());
        assert!(rows.iter().all(|r| *r == rows[0]), "{rows:?}");
    }

    // `agent_info_height` drives both the preview layout split and the live-send
    // worker geometry, so each branch of the formula gets a case: a one-row drift
    // brings the shifted-preview bug back.
    mod agent_info_height {
        use super::super::agent_info_height;
        use crate::session::{Instance, SandboxInfo, WorktreeInfo};
        use crate::time::Timestamp;

        fn worktree(base_branch: Option<&str>) -> WorktreeInfo {
            WorktreeInfo {
                branch: "feature/x".into(),
                main_repo_path: "/repo".into(),
                managed_by_aoe: true,
                created_at: Timestamp::now(),
                base_branch: base_branch.map(str::to_string),
            }
        }

        fn enabled_sandbox() -> SandboxInfo {
            SandboxInfo {
                provider: None,
                enabled: true,
                container_id: None,
                image: "img".into(),
                container_name: "ctr".into(),
                extra_env: None,
                custom_instruction: None,
                before_start_env: Vec::new(),
                before_start_hook_env: Vec::new(),
                container_workdir: None,
                workspace_root_identity: None,
            }
        }

        /// Status/bell, Profile/Tool, Launch, Path, Branch/Sandbox, then the arc row.
        const FIXED: u16 = 5 + 1;

        fn variants() -> Vec<(&'static str, Instance)> {
            let mut out = Vec::new();
            for tool in ["claude", "pi", "codex"] {
                for sandboxed in [false, true] {
                    for wt in [None, Some(None), Some(Some("main"))] {
                        let mut inst = Instance::new("v", "/tmp/v");
                        inst.tool = tool.into();
                        if sandboxed {
                            inst.sandbox_info = Some(enabled_sandbox());
                        }
                        inst.worktree_info = wt.map(worktree);
                        out.push((tool, inst));
                    }
                }
            }
            let mut disabled = Instance::new("d", "/tmp/d");
            let mut sb = enabled_sandbox();
            sb.enabled = false;
            disabled.sandbox_info = Some(sb);
            out.push(("disabled-sandbox", disabled));
            out
        }

        #[test]
        fn height_is_fixed_across_tool_sandbox_and_worktree() {
            for (name, inst) in variants() {
                assert_eq!(agent_info_height(&inst), FIXED, "{name}");
            }
        }

        #[test]
        fn arc_enabled_adds_two_rows_per_line() {
            for (name, mut inst) in variants() {
                inst.work_arc_enabled = true;
                assert_eq!(agent_info_height(&inst), FIXED + 8, "{name}");
            }
        }
    }

    // Terminal-view counterpart of `agent_info_height`, guarding the same drift:
    // the live-send resize sizes the pane to `inner - terminal_info_height - 1`.
    mod terminal_info_height {
        use super::super::terminal_info_height;
        use crate::session::{Instance, SandboxInfo, WorktreeInfo};
        use crate::time::Timestamp;

        fn enabled_sandbox() -> SandboxInfo {
            SandboxInfo {
                provider: None,
                enabled: true,
                container_id: None,
                image: "img".into(),
                container_name: "ctr".into(),
                extra_env: None,
                custom_instruction: None,
                before_start_env: Vec::new(),
                before_start_hook_env: Vec::new(),
                container_workdir: None,
                workspace_root_identity: None,
            }
        }

        #[test]
        fn plain_session_is_three_rows() {
            let inst = Instance::new("plain", "/tmp/plain");
            assert_eq!(terminal_info_height(&inst), 3);
        }

        #[test]
        fn sandboxed_adds_one_row() {
            let mut inst = Instance::new("sandboxed", "/tmp/sandboxed");
            inst.sandbox_info = Some(enabled_sandbox());
            assert_eq!(terminal_info_height(&inst), 4);
        }

        #[test]
        fn disabled_sandbox_does_not_count() {
            let mut inst = Instance::new("disabled", "/tmp/disabled");
            let mut sandbox = enabled_sandbox();
            sandbox.enabled = false;
            inst.sandbox_info = Some(sandbox);
            assert_eq!(terminal_info_height(&inst), 3);
        }

        #[test]
        fn worktree_info_does_not_count() {
            // Worktree info is an Agent-view-only block; the terminal
            // view doesn't render it, so the height stays at 3.
            let mut inst = Instance::new("wt", "/tmp/wt");
            inst.worktree_info = Some(WorktreeInfo {
                branch: "feature/x".into(),
                main_repo_path: "/repo".into(),
                managed_by_aoe: true,
                created_at: Timestamp::now(),
                base_branch: Some("main".into()),
            });
            assert_eq!(terminal_info_height(&inst), 3);
        }
    }

    /// Rows of a rendered terminal preview, for the hint assertions below.
    fn terminal_preview_rows(
        presence: crate::session::PanePresence,
        pending: bool,
        activate_key: &str,
    ) -> Vec<String> {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let theme = crate::tui::styles::load_theme("empire");
        let instance = Instance::new("pane", "/tmp/pane");
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal
            .draw(|frame| {
                Preview::render_terminal_preview(
                    frame,
                    frame.area(),
                    &instance,
                    presence,
                    CachedPreview::new(None, pending),
                    0,
                    &theme,
                    false,
                    false,
                    activate_key,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn empty_preview_hint_waits_for_the_first_frame() {
        let hint = |pending| {
            terminal_preview_rows(crate::session::PanePresence::Alive, pending, "Enter")
                .iter()
                .any(|row| row.contains("No output available"))
        };
        assert!(
            hint(false),
            "an empty frame for the displayed session paints the hint"
        );
        assert!(
            !hint(true),
            "no frame yet for the displayed session paints nothing"
        );
    }

    /// Absent and exited panes name the effective activation key, or drop the prompt when
    /// activation is unbound.
    #[test]
    fn pane_hints_name_the_activation_key() {
        use crate::session::PanePresence::{Absent, Dead};
        let cases = [
            (Absent, "Enter", "Press Enter to start terminal"),
            (Absent, "Ctrl+Enter", "Press Ctrl+Enter to start terminal"),
            (Absent, "", "Terminal not started"),
            (
                Dead,
                "Ctrl+Enter",
                "Terminal exited; press Ctrl+Enter to restart",
            ),
            (Dead, "", "Terminal exited"),
        ];
        for (presence, key, want) in cases {
            let rows = terminal_preview_rows(presence, false, key);
            assert!(
                rows.iter().any(|row| row.trim() == want),
                "{presence:?} {key:?}: {rows:?}"
            );
        }
    }
}
