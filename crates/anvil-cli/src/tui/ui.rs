use anvil_intent::{
    AttentionState, FindingCategory, FindingSeverity, FindingStatus, GuidelineCheckStatus,
    ReviewJob, ReviewJobStatus, ReviewVerdict, Task, TaskStatus,
};
use anvil_review::{DiffLine, build_patch_diff_lines, format_finding_location, short_sha};
use anvil_verify::StampStatus;
use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, List, ListItem, ListState, Padding, Paragraph, Tabs, Wrap,
    },
};

use super::app::{
    App, ReviewTabView, Tab, plural, task_mode_label, task_status_label, task_tier_label,
};
use super::ui_modals::render_active_modal;

const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

pub(super) const ACCENT: Color = Color::Rgb(234, 88, 12);
pub(super) const SURFACE: Color = Color::Rgb(30, 41, 59);
const BORDER_MUTED: Color = Color::DarkGray;
pub(super) const TEXT_MUTED: Color = Color::DarkGray;
pub(super) const TEXT_SOFT: Color = Color::Gray;
pub(super) const OK_FG: Color = Color::Green;
pub(super) const WARN_FG: Color = Color::Yellow;
pub(super) const ERR_FG: Color = Color::Red;
pub(super) const INFO_FG: Color = Color::Cyan;

#[derive(Debug, Clone, Copy)]
struct TabLayout {
    sidebar: Rect,
    decision: Rect,
    detail: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerdictTone {
    Ready,
    Info,
    Warn,
    Blocked,
}

impl VerdictTone {
    fn color(self) -> Color {
        match self {
            VerdictTone::Ready => OK_FG,
            VerdictTone::Info => INFO_FG,
            VerdictTone::Warn => WARN_FG,
            VerdictTone::Blocked => ERR_FG,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            VerdictTone::Ready => "✓",
            VerdictTone::Info => "●",
            VerdictTone::Warn => "▲",
            VerdictTone::Blocked => "✕",
        }
    }
}

struct DecisionCard {
    title: &'static str,
    verdict: String,
    tone: VerdictTone,
    summary: String,
    secondary: Option<String>,
    actions: Vec<(&'static str, &'static str)>,
}

/// Renders the entire `anvil` supervision TUI onto `frame` using a consistent flex layout.
pub fn render(frame: &mut Frame<'_>, app: &App) {
    let header_h = if frame.area().height >= 24 && frame.area().width >= 72 {
        3
    } else {
        2
    };
    let outer = Layout::vertical([
        Constraint::Length(header_h),
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(2),
    ])
    .margin(1)
    .split(frame.area());

    render_header(frame, app, outer[0]);
    render_tabs(frame, app, outer[1]);

    match app.tab {
        Tab::Overview => render_overview(frame, app, outer[2]),
        Tab::Worktrees => render_worktrees(frame, app, outer[2]),
        Tab::Verify => render_verify(frame, app, outer[2]),
        Tab::Findings => render_findings(frame, app, outer[2]),
        Tab::DoctorPr => render_summary_pr(frame, app, outer[2]),
    }

    render_footer(frame, app, outer[3]);
    render_active_modal(frame, &app.modal);
}

fn split_tab_layout(area: Rect) -> TabLayout {
    let cols = Layout::horizontal([Constraint::Percentage(38), Constraint::Fill(1)])
        .spacing(1)
        .split(area);
    let decision_h = if cols[1].height >= 18 { 7 } else { 5 };
    let right = Layout::vertical([Constraint::Length(decision_h), Constraint::Fill(1)])
        .spacing(1)
        .split(cols[1]);
    TabLayout {
        sidebar: cols[0],
        decision: right[0],
        detail: right[1],
    }
}

pub(super) fn card_block<'a>(title: impl Into<String>, border_fg: Color) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_fg))
        .padding(Padding::horizontal(1))
        .title(Span::styled(
            format!(" {} ", title.into()),
            Style::default().fg(TEXT_SOFT).add_modifier(Modifier::BOLD),
        ))
}

fn render_decision_card(frame: &mut Frame<'_>, area: Rect, card: DecisionCard) {
    let color = card.tone.color();
    let block = card_block(card.title, color);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let header_line = Line::from(vec![
        Span::styled(
            format!("{} {}", card.tone.icon(), card.verdict),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        card.secondary
            .as_deref()
            .map(|sec| Span::styled(format!("   {sec}"), Style::default().fg(TEXT_MUTED)))
            .unwrap_or_else(|| Span::raw("")),
    ]);
    let summary_line = styled_line(card.summary, Color::White);

    frame.render_widget(Paragraph::new(header_line), chunks[0]);
    frame.render_widget(
        Paragraph::new(summary_line).wrap(Wrap { trim: true }),
        chunks[1],
    );
    frame.render_widget(Paragraph::new(action_hints_line(&card.actions)), chunks[2]);
}

fn render_sidebar_list(
    frame: &mut Frame<'_>,
    area: Rect,
    title: impl Into<String>,
    items: Vec<ListItem<'_>>,
    selected: Option<usize>,
) {
    let block = card_block(title, BORDER_MUTED);
    match selected {
        Some(idx) => {
            let mut state = ListState::default();
            state.select(Some(idx));
            let list = List::new(items)
                .block(block)
                .highlight_symbol("▸ ")
                .highlight_style(Style::default().bg(SURFACE).add_modifier(Modifier::BOLD));
            frame.render_stateful_widget(list, area, &mut state);
        }
        None => frame.render_widget(List::new(items).block(block), area),
    }
}

fn render_detail_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    title: impl Into<String>,
    lines: Vec<Line<'static>>,
    scroll: u16,
) {
    let detail = Paragraph::new(lines)
        .block(card_block(title, BORDER_MUTED))
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0));
    frame.render_widget(detail, area);
}

pub(super) fn action_hints_line(hints: &[(&str, &str)]) -> Line<'static> {
    let gap = if hints.len() >= 5 { "  " } else { "   " };
    let mut spans = Vec::with_capacity(hints.len() * 3);
    for (idx, (key, label)) in hints.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw(gap));
        }
        spans.push(Span::styled(
            format!("[{key}]"),
            Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    Line::from(spans)
}

fn kv_line(label: &str, value: impl Into<String>, value_style: Style) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<14}"), Style::default().fg(TEXT_MUTED)),
        Span::styled(value.into(), value_style),
    ])
}

fn section_heading(title: &str) -> Line<'static> {
    Line::from(Span::styled(
        title.to_string(),
        Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
    ))
}

fn hairline(frame: &mut Frame<'_>, area: Rect) {
    let line = "─".repeat(area.width as usize);
    frame.render_widget(
        Paragraph::new(Span::styled(line, Style::default().fg(BORDER_MUTED))),
        area,
    );
}

fn anvil_logo_lines() -> [Line<'static>; 2] {
    [
        Line::from(vec![
            Span::raw(" "),
            Span::styled("▀▀", Style::default().fg(TEXT_SOFT)),
            Span::styled("█", Style::default().fg(ACCENT)),
            Span::styled("████", Style::default().fg(Color::White)),
            Span::styled("▀ ", Style::default().fg(TEXT_SOFT)),
        ]),
        Line::from(vec![
            Span::raw("   "),
            Span::styled("▄", Style::default().fg(ACCENT)),
            Span::styled("█▀█", Style::default().fg(TEXT_SOFT)),
            Span::styled("▄  ", Style::default().fg(ACCENT)),
        ]),
    ]
}

fn render_header(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let repo_name = app
        .workspace_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace");
    let branch = app
        .repo_git
        .as_ref()
        .and_then(|g| g.branch.as_deref())
        .unwrap_or("detached");
    let head = app
        .repo_git
        .as_ref()
        .and_then(|g| g.head_sha.as_deref())
        .map(short_sha)
        .unwrap_or("unborn");

    let left = Line::from(vec![
        Span::styled(
            "anvil",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)),
        Span::styled(
            repo_name.to_string(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("  {branch}@{head}"), Style::default().fg(TEXT_SOFT)),
    ]);

    let dirty_count = app.repo_git.as_ref().map(|g| g.dirty_count()).unwrap_or(0);
    let git_pill = if dirty_count == 0 {
        Span::styled("clean", Style::default().fg(OK_FG))
    } else {
        Span::styled(
            format!("{dirty_count} modified"),
            Style::default().fg(WARN_FG),
        )
    };

    let verify_pill = if app.verifying {
        let ch = SPINNER[(app.tick_count as usize) % SPINNER.len()];
        Span::styled(format!("{ch} running checks"), Style::default().fg(INFO_FG))
    } else {
        match app.verify_report.as_ref().map(|v| v.stamp_status) {
            Some(StampStatus::Clean) => Span::styled("✓ checks passed", Style::default().fg(OK_FG)),
            Some(StampStatus::Failed) => {
                Span::styled("✗ checks failed", Style::default().fg(ERR_FG))
            }
            Some(StampStatus::StaleModified | StampStatus::StaleHeadMoved) => {
                Span::styled("○ checks outdated", Style::default().fg(WARN_FG))
            }
            _ => Span::styled("○ not checked", Style::default().fg(TEXT_MUTED)),
        }
    };

    let mut right_spans = vec![
        git_pill,
        Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)),
        verify_pill,
    ];
    let sp_ch = SPINNER[(app.tick_count as usize) % SPINNER.len()];
    if app.reviewing {
        right_spans.push(Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)));
        right_spans.push(Span::styled(
            format!("{sp_ch} running review"),
            Style::default().fg(INFO_FG),
        ));
    }
    if app.refining {
        right_spans.push(Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)));
        right_spans.push(Span::styled(
            format!("{sp_ch} refining"),
            Style::default().fg(INFO_FG),
        ));
    }
    if app.auditing_garden {
        right_spans.push(Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)));
        right_spans.push(Span::styled(
            format!("{sp_ch} garden audit"),
            Style::default().fg(INFO_FG),
        ));
    }

    let open_findings = app.open_findings_count();
    if open_findings > 0 {
        let noun = plural(open_findings, "review issue", "review issues");
        right_spans.push(Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)));
        right_spans.push(Span::styled(
            format!("{open_findings} {noun}"),
            Style::default().fg(WARN_FG),
        ));
    }

    if let Some(d) = &app.doctor_report
        && !d.ok
    {
        let err_count = d.errors.len();
        let noun = plural(err_count, "setup issue", "setup issues");
        right_spans.push(Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)));
        right_spans.push(Span::styled(
            format!("{err_count} {noun}"),
            Style::default().fg(ERR_FG),
        ));
    }

    let right_line = Line::from(right_spans);
    let right_w = right_line.width() as u16;
    let render_top_bar = |frame: &mut Frame<'_>, row: Rect| {
        let bar = Layout::horizontal([Constraint::Fill(1), Constraint::Length(right_w)])
            .flex(Flex::SpaceBetween)
            .split(row);
        frame.render_widget(Paragraph::new(left), bar[0]);
        frame.render_widget(Paragraph::new(right_line), bar[1]);
    };

    if area.height >= 3 && area.width >= 70 {
        let rows = Layout::vertical([Constraint::Length(2), Constraint::Length(1)]).split(area);
        let cols = Layout::horizontal([Constraint::Length(11), Constraint::Fill(1)]).split(rows[0]);
        frame.render_widget(Paragraph::new(anvil_logo_lines().to_vec()), cols[0]);

        let right_rows =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(cols[1]);
        render_top_bar(frame, right_rows[0]);

        let sub = Line::from(vec![
            Span::styled(
                format!(
                    "{} {}",
                    app.tasks.len(),
                    plural(app.tasks.len(), "task", "tasks")
                ),
                Style::default().fg(TEXT_MUTED),
            ),
            Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)),
            Span::styled(
                format!(
                    "{} {}",
                    app.worktrees.len(),
                    plural(app.worktrees.len(), "workspace", "workspaces")
                ),
                Style::default().fg(TEXT_MUTED),
            ),
        ]);
        frame.render_widget(Paragraph::new(sub), right_rows[1]);
        hairline(frame, rows[1]);
    } else {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);
        render_top_bar(frame, rows[0]);
        hairline(frame, rows[1]);
    }
}

fn render_tabs(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);
    let open_findings = app.open_findings_count();
    let wt_count = app.worktrees.len();

    let titles: Vec<Line<'_>> = Tab::ALL
        .iter()
        .map(|t| {
            let label = match t {
                Tab::Worktrees if wt_count > 0 => format!(" {} ({wt_count}) ", t.title()),
                Tab::Findings if open_findings > 0 => format!(" {} ({open_findings}) ", t.title()),
                _ => format!(" {} ", t.title()),
            };
            Line::from(label)
        })
        .collect();

    let tabs = Tabs::new(titles)
        .select(app.tab as usize)
        .style(Style::default().fg(TEXT_MUTED))
        .highlight_style(
            Style::default()
                .fg(Color::White)
                .bg(SURFACE)
                .add_modifier(Modifier::BOLD),
        )
        .divider(Span::raw("  "));
    frame.render_widget(tabs, rows[0]);
    hairline(frame, rows[1]);
}

fn evaluate_task_readiness(app: &App, task: &Task) -> DecisionCard {
    let secondary = Some(format!("{} — {}", task.id, task.title));
    let open_findings = app.open_findings_for_task(&task.id);
    let has_violation = app
        .worktrees
        .iter()
        .find(|w| w.lease.task_id == task.id)
        .is_some_and(|w| w.lease_violation.is_some());
    let stamp = app.verify_report.as_ref().map(|v| v.stamp_status);

    let (verdict, tone, summary, actions) = if task.status == TaskStatus::Done {
        let sha = task.closed_sha.as_deref().map(short_sha).unwrap_or("-");
        (
            "APPROVED",
            VerdictTone::Ready,
            format!(
                "Approved on commit {sha} — {}",
                task.close_evidence.as_deref().unwrap_or("checks passed")
            ),
            vec![
                ("R", "Request changes"),
                ("w", "Workspace"),
                ("n", "New task"),
            ],
        )
    } else if task.status == TaskStatus::Cancelled {
        (
            "CANCELLED",
            VerdictTone::Warn,
            "Task was cancelled.".to_string(),
            vec![("s", "Reopen"), ("n", "New task")],
        )
    } else if has_violation {
        (
            "BLOCKED — OUTSIDE ALLOWED FILES",
            VerdictTone::Blocked,
            "The AI edited files outside this task's allowed list. Inspect in Tab 2.".to_string(),
            vec![("2", "View workspace"), ("R", "Request changes")],
        )
    } else if task.status == TaskStatus::Blocked {
        (
            "BLOCKED",
            VerdictTone::Blocked,
            task.attention_msg
                .clone()
                .unwrap_or_else(|| "This task is blocked and needs your input.".to_string()),
            vec![("R", "Request changes"), ("v", "Run checks")],
        )
    } else if open_findings > 0 {
        let noun = if open_findings == 1 {
            "issue"
        } else {
            "issues"
        };
        (
            "NEEDS REVIEW",
            VerdictTone::Warn,
            format!("{open_findings} review {noun} must be resolved before approving."),
            vec![
                ("4", "Review issues"),
                ("R", "Request changes"),
                ("v", "Run checks"),
            ],
        )
    } else if app.verifying {
        (
            "RUNNING CHECKS...",
            VerdictTone::Info,
            "Running build, lint, and test checks on your latest code.".to_string(),
            vec![("3", "View checks")],
        )
    } else {
        match stamp {
            Some(StampStatus::Clean) if task.attention == AttentionState::NeedsAgent => (
                "WAITING FOR AI",
                VerdictTone::Info,
                task.attention_msg
                    .clone()
                    .unwrap_or_else(|| "Change request sent — waiting for the AI to update.".to_string()),
                vec![("A", "Approve anyway"), ("s", "Change status")],
            ),
            Some(StampStatus::Clean) => (
                "READY TO APPROVE",
                VerdictTone::Ready,
                "All checks passed on the latest commit, 0 open issues, and only allowed files were edited.".to_string(),
                vec![
                    ("A", "Approve & close"),
                    ("R", "Request changes"),
                    ("v", "Re-run checks"),
                ],
            ),
            Some(StampStatus::Failed) => (
                "CHECKS FAILED",
                VerdictTone::Blocked,
                "Build, lint, or tests failed. Inspect errors in Tab 3.".to_string(),
                vec![
                    ("3", "View errors"),
                    ("v", "Re-run checks"),
                    ("R", "Request changes"),
                ],
            ),
            Some(StampStatus::StaleModified | StampStatus::StaleHeadMoved) => (
                "CHECKS OUTDATED",
                VerdictTone::Warn,
                "Files or commits changed after the last check run.".to_string(),
                vec![("v", "Re-run checks"), ("R", "Request changes")],
            ),
            _ => (
                "NOT CHECKED YET",
                VerdictTone::Warn,
                "Run checks to confirm everything builds and passes before approving.".to_string(),
                vec![
                    ("v", "Run checks"),
                    ("R", "Request changes"),
                    ("w", "Open workspace"),
                ],
            ),
        }
    };

    DecisionCard {
        title: "Next Step",
        verdict: verdict.to_string(),
        tone,
        summary,
        secondary,
        actions,
    }
}

fn render_overview(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let layout = split_tab_layout(area);

    let items: Vec<ListItem<'_>> = if app.tasks.is_empty() {
        empty_list_item("No tasks yet.", TEXT_SOFT, "Press [n] to create one.")
    } else {
        app.tasks
            .iter()
            .map(|t| {
                let (dot, dot_color) = match t.status {
                    TaskStatus::Done => ("✓", OK_FG),
                    TaskStatus::Blocked => ("✕", ERR_FG),
                    TaskStatus::InReview => ("●", WARN_FG),
                    TaskStatus::InProgress => ("◐", INFO_FG),
                    TaskStatus::Open => ("○", TEXT_SOFT),
                    TaskStatus::Cancelled => ("–", TEXT_MUTED),
                };
                let mut line1 = vec![
                    Span::styled(format!("{dot} "), Style::default().fg(dot_color)),
                    Span::styled(t.title.clone(), Style::default().fg(Color::White)),
                ];
                if t.attention == AttentionState::NeedsHuman {
                    line1.push(Span::styled(
                        "  YOUR TURN",
                        Style::default().fg(WARN_FG).add_modifier(Modifier::BOLD),
                    ));
                } else if t.attention == AttentionState::NeedsAgent {
                    line1.push(Span::styled(
                        "  AI WORKING",
                        Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
                    ));
                }

                let open_f = app.open_findings_for_task(&t.id);
                let mut line2 = vec![Span::styled(
                    format!("  {} · {}", t.id, task_status_label(t.status)),
                    Style::default().fg(TEXT_MUTED),
                )];
                if open_f > 0 {
                    line2.push(Span::styled(
                        format!(" · {open_f} {}", plural(open_f, "issue", "issues")),
                        Style::default().fg(WARN_FG),
                    ));
                }
                ListItem::new(vec![Line::from(line1), Line::from(line2)])
            })
            .collect()
    };

    render_sidebar_list(
        frame,
        layout.sidebar,
        "Tasks",
        items,
        (!app.tasks.is_empty()).then_some(app.selected_task),
    );

    let card = match app.selected_task_ref() {
        Some(t) => evaluate_task_readiness(app, t),
        None if app.needs_init => DecisionCard {
            title: "Getting Started",
            verdict: "SETUP NEEDED".to_string(),
            tone: VerdictTone::Warn,
            summary: "This repo isn't set up for Anvil yet. Press [I] to add anvil.json, safe Git hooks, and run setup checks.".to_string(),
            secondary: None,
            actions: vec![("I", "Set up repo"), ("n", "New task")],
        },
        None => DecisionCard {
            title: "Next Step",
            verdict: "NO TASK SELECTED".to_string(),
            tone: VerdictTone::Info,
            summary: "Create a task so Anvil can isolate AI edits in a workspace and verify checks before you approve.".to_string(),
            secondary: None,
            actions: vec![("n", "New task"), ("v", "Run checks")],
        },
    };
    render_decision_card(frame, layout.decision, card);
    render_detail_pane(
        frame,
        layout.detail,
        "Task Details & Activity",
        build_overview_detail_lines(app),
        app.detail_scroll,
    );
}

fn how_anvil_works_lines() -> Vec<Line<'static>> {
    vec![
        section_heading("How Anvil Works"),
        styled_line("  1. Create a task [n]", INFO_FG),
        styled_line(
            "     Give the AI a goal and choose which files it may edit.",
            TEXT_SOFT,
        ),
        styled_line("  2. Open a workspace [w]", INFO_FG),
        styled_line(
            "     Isolate AI edits so your main branch stays untouched.",
            TEXT_SOFT,
        ),
        styled_line("  3. Run checks [v] & Approve [A]", INFO_FG),
        styled_line(
            "     Confirm build and tests pass, then press [A] to approve.",
            TEXT_SOFT,
        ),
    ]
}

fn build_overview_detail_lines(app: &App) -> Vec<Line<'static>> {
    let Some(t) = app.selected_task_ref() else {
        if app.needs_init {
            let mut lines = vec![
                styled_line("This repository hasn't been set up for Anvil yet.", WARN_FG),
                styled_line(
                    "Press [I] to add AGENTS.md, .agents/ rules & skills, safe Git hooks, and run setup checks.",
                    TEXT_SOFT,
                ),
                Line::from(""),
            ];
            lines.extend(how_anvil_works_lines());
            return lines;
        }
        return how_anvil_works_lines();
    };

    let mut lines = vec![section_heading("Task Overview")];
    if !t.description.is_empty() {
        lines.push(kv_line(
            "Goal",
            t.description.clone(),
            Style::default().fg(Color::White),
        ));
    }
    lines.push(kv_line(
        "Review Level",
        task_tier_label(t.tier),
        Style::default().fg(TEXT_SOFT),
    ));
    lines.push(kv_line(
        "Edit Access",
        task_mode_label(t.mode),
        Style::default().fg(TEXT_SOFT),
    ));
    lines.push(kv_line(
        "Branch",
        t.branch.as_deref().unwrap_or("main workspace"),
        Style::default().fg(TEXT_SOFT),
    ));
    if let Some(ref wt) = t.worktree_path {
        lines.push(kv_line(
            "Workspace",
            wt.clone(),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    lines.push(kv_line(
        "Allowed Files",
        if t.owned_paths.is_empty() {
            "Any file".to_string()
        } else {
            t.owned_paths.join(", ")
        },
        Style::default().fg(TEXT_SOFT),
    ));
    if let Some(ref owner) = t.claimed_by {
        lines.push(kv_line(
            "Assigned To",
            owner.clone(),
            Style::default().fg(INFO_FG),
        ));
    }
    if let Some(ref gh) = app.git_health {
        lines.push(kv_line(
            "Last 30 Days",
            format!(
                "{} commits · {:.1}% reverted · {:+} lines",
                gh.commits_analyzed, gh.revert_rate_pct, gh.net_loc
            ),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    if let Some(ref st) = app.anvil_stats
        && st.total_verify_runs > 0
    {
        let rate = (st.clean_verify_runs as f64 / st.total_verify_runs as f64) * 100.0;
        lines.push(kv_line(
            "Checks Passed",
            format!(
                "{}/{} ({rate:.0}%)",
                st.clean_verify_runs, st.total_verify_runs
            ),
            Style::default().fg(OK_FG),
        ));
    }

    if let Some(ref note) = t.handoff_note {
        lines.push(Line::from(""));
        lines.push(section_heading("Latest Note"));
        lines.push(styled_line(note.clone(), Color::White));
    }

    if !t.acceptance_criteria.is_empty() {
        lines.push(Line::from(""));
        lines.push(section_heading("Acceptance Criteria"));
        for c in &t.acceptance_criteria {
            lines.push(Line::from(vec![
                Span::styled("  • ", Style::default().fg(ACCENT)),
                Span::styled(c.clone(), Style::default().fg(TEXT_SOFT)),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(section_heading("Recent Activity"));
    if app.recent_events.is_empty() {
        lines.push(styled_line("  No activity recorded yet.", TEXT_MUTED));
    } else {
        for ev in app.recent_events.iter().take(6) {
            let ts = ev.ts.format_hms();
            let tid = ev.task_id.as_deref().unwrap_or("-");
            lines.push(Line::from(vec![
                Span::styled(format!("  {ts}  "), Style::default().fg(TEXT_MUTED)),
                Span::styled(
                    format!("{:<22} ", human_event_label(&ev.kind)),
                    Style::default().fg(INFO_FG),
                ),
                Span::styled(tid.to_string(), Style::default().fg(TEXT_SOFT)),
            ]));
        }
    }

    lines
}

pub(super) fn styled_line(text: impl Into<String>, fg: Color) -> Line<'static> {
    Line::from(Span::styled(text.into(), Style::default().fg(fg)))
}

fn empty_list_item(
    title: impl Into<String>,
    fg: Color,
    hint: &'static str,
) -> Vec<ListItem<'static>> {
    vec![ListItem::new(vec![
        styled_line(title, fg),
        styled_line(hint, TEXT_MUTED),
    ])]
}

fn push_indented_section(
    lines: &mut Vec<Line<'static>>,
    heading: &'static str,
    body: &str,
    fg: Color,
) {
    lines.push(section_heading(heading));
    for line in body.lines() {
        lines.push(styled_line(format!("  {line}"), fg));
    }
    if body.lines().count() == 0 {
        lines.push(Line::from(""));
    }
    lines.push(Line::from(""));
}

fn human_event_label(kind: &str) -> &str {
    match kind {
        "task_created" => "Task created",
        "task_updated" => "Task updated",
        "task_claimed" => "AI started work",
        "claim_expired" => "AI claim expired",
        "task_handoff" => "Handed off",
        "task_attention_flagged" => "Attention needed",
        "task_closed" => "Task approved & closed",
        "verify_recorded" => "Checks finished",
        "commit_recorded" => "Git commit made",
        "finding_opened" => "Issue opened",
        "finding_reanchored" => "Issue line updated",
        "finding_resolved" => "Issue updated",
        "finding_commented" => "Comment added",
        "review_enqueued" => "Review queued",
        "review_started" => "Review started",
        "review_completed" => "Code review finished",
        "review_failed" => "Code review failed",
        "learning_added" => "Mute rule saved",
        "learning_deactivated" => "Mute rule removed",
        other => other,
    }
}

fn render_worktrees(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let layout = split_tab_layout(area);

    let items: Vec<ListItem<'_>> = if app.worktrees.is_empty() {
        empty_list_item(
            "No isolated workspaces yet.",
            TEXT_SOFT,
            "Pick a task in Tab 1 and press [w] to isolate AI edits.",
        )
    } else {
        app.worktrees
            .iter()
            .map(|row| {
                let dirty_count = row.status.as_ref().map(|s| s.dirty_count()).unwrap_or(0);
                let (dot, dot_fg, status_badge) = if row.lease_violation.is_some() {
                    (
                        "✕",
                        ERR_FG,
                        Span::styled(
                            "  OUTSIDE ALLOWED FILES",
                            Style::default().fg(ERR_FG).add_modifier(Modifier::BOLD),
                        ),
                    )
                } else if dirty_count > 0 {
                    (
                        "●",
                        WARN_FG,
                        Span::styled(
                            format!("  {dirty_count} changed"),
                            Style::default().fg(WARN_FG),
                        ),
                    )
                } else {
                    (
                        "✓",
                        OK_FG,
                        Span::styled("  clean", Style::default().fg(OK_FG)),
                    )
                };
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!("{dot} "), Style::default().fg(dot_fg)),
                        Span::styled(row.lease.task_id.clone(), Style::default().fg(Color::White)),
                        status_badge,
                    ]),
                    styled_line(format!("  {}", row.lease.branch), TEXT_MUTED),
                ])
            })
            .collect()
    };

    render_sidebar_list(
        frame,
        layout.sidebar,
        "Isolated Workspaces",
        items,
        (!app.worktrees.is_empty()).then_some(app.selected_worktree),
    );

    let card = if let Some(row) = app.selected_worktree_ref() {
        if let Some(ref viol) = row.lease_violation {
            DecisionCard {
                title: "Workspace & Git Safety",
                verdict: "OUTSIDE ALLOWED FILES".to_string(),
                tone: VerdictTone::Blocked,
                summary: viol.clone(),
                secondary: Some(format!("{} · {}", row.lease.task_id, row.lease.branch)),
                actions: vec![("X", "Remove workspace"), ("o", "Unlock Git (2m)")],
            }
        } else {
            let dirty = row.status.as_ref().map(|s| s.dirty_count()).unwrap_or(0);
            let file_noun = if dirty == 1 { "file" } else { "files" };
            DecisionCard {
                title: "Workspace & Git Safety",
                verdict: "SAFE — WITHIN ALLOWED FILES".to_string(),
                tone: VerdictTone::Ready,
                summary: format!(
                    "All edits stay inside allowed files ({dirty} uncommitted {file_noun})."
                ),
                secondary: Some(format!("{} · {}", row.lease.task_id, row.lease.branch)),
                actions: vec![("X", "Remove workspace"), ("o", "Unlock Git (2m)")],
            }
        }
    } else {
        DecisionCard {
            title: "Workspace & Git Safety",
            verdict: "GIT SAFETY ON".to_string(),
            tone: VerdictTone::Info,
            summary: "Destructive Git commands (reset, stash, clean, amend, force-push) are blocked to protect your work.".to_string(),
            secondary: None,
            actions: vec![("o", "Unlock Git"), ("P", "Prune"), ("h", "Hooks"), ("1", "Tasks")],
        }
    };
    render_decision_card(frame, layout.decision, card);

    let mut lines = Vec::new();
    if let Some(row) = app.selected_worktree_ref() {
        lines.push(section_heading("Selected Workspace"));
        lines.push(kv_line(
            "Branch",
            row.lease.branch.clone(),
            Style::default().fg(Color::White),
        ));
        let rel_path = row
            .lease
            .worktree_path
            .strip_prefix(&app.workspace_root)
            .unwrap_or(&row.lease.worktree_path)
            .display()
            .to_string();
        lines.push(kv_line("Folder", rel_path, Style::default().fg(TEXT_SOFT)));
        lines.push(kv_line(
            "Allowed Files",
            if row.lease.owned_paths.is_empty() {
                "Any file".to_string()
            } else {
                row.lease.owned_paths.join(", ")
            },
            Style::default().fg(TEXT_SOFT),
        ));
        if let Some(ref snap) = row.status {
            let dirty = snap.dirty_paths();
            lines.push(Line::from(""));
            lines.push(section_heading("Changed Files"));
            if dirty.is_empty() {
                lines.push(styled_line("  No uncommitted changes.", OK_FG));
            } else {
                let path_color = if row.lease_violation.is_some() {
                    WARN_FG
                } else {
                    TEXT_SOFT
                };
                for path in dirty {
                    lines.push(Line::from(vec![
                        Span::styled("  • ", Style::default().fg(path_color)),
                        Span::styled(path, Style::default().fg(Color::White)),
                    ]));
                }
            }
        }
        lines.push(Line::from(""));
    }

    lines.push(section_heading("Main Repo & Git Safety"));
    if let Some(ref g) = app.repo_git {
        lines.push(kv_line(
            "Branch",
            g.branch.as_deref().unwrap_or("detached"),
            Style::default().fg(Color::White),
        ));
        lines.push(kv_line(
            "Working Tree",
            format!(
                "{} staged · {} modified · {} untracked",
                g.staged.len(),
                g.modified.len(),
                g.untracked.len()
            ),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    match &app.active_override {
        Some(tok) => {
            lines.push(kv_line(
                "Git Safety",
                format!("Temporarily unlocked ({}s left)", tok.remaining_secs()),
                Style::default().fg(WARN_FG).add_modifier(Modifier::BOLD),
            ));
            lines.push(kv_line(
                "Run in shell",
                format!("export ANVIL_GIT_OVERRIDE_TOKEN={}", tok.token),
                Style::default().fg(TEXT_SOFT),
            ));
        }
        None => lines.push(kv_line(
            "Git Safety",
            "Protected (press [o] to unlock for 2 min)",
            Style::default().fg(OK_FG),
        )),
    }
    lines.push(kv_line(
        "Git Hooks",
        format!(
            "pre/post-commit: {} · pre-push: {} (press [h])",
            if app.hooks_status.core_installed() {
                "ON"
            } else {
                "OFF"
            },
            if app.hooks_status.pre_push {
                "ON"
            } else {
                "OFF"
            }
        ),
        Style::default().fg(TEXT_SOFT),
    ));

    render_detail_pane(
        frame,
        layout.detail,
        "Workspace Details & Git Safety",
        lines,
        app.detail_scroll,
    );
}

fn render_verify(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let layout = split_tab_layout(area);
    let mut check_items = Vec::new();
    if let Some(ref v) = app.verify_report {
        let state_for = |ok: bool| match v.stamp_status {
            StampStatus::Missing => CheckState::Pending,
            StampStatus::StaleModified | StampStatus::StaleHeadMoved => {
                if ok {
                    CheckState::Stale
                } else {
                    CheckState::Fail
                }
            }
            _ => {
                if ok {
                    CheckState::Pass
                } else {
                    CheckState::Fail
                }
            }
        };
        if v.checks.steps.is_empty() {
            check_items.push(check_list_item(
                "Compile",
                "cargo check",
                state_for(v.checks.check_ok),
            ));
            check_items.push(check_list_item(
                "Linter",
                "cargo clippy -- -D warnings",
                state_for(v.checks.clippy_ok),
            ));
            let test_sub = if v.stamp_status == StampStatus::Missing {
                "cargo test".to_string()
            } else {
                format!(
                    "{} passed, {} failed",
                    v.checks.tests_passed, v.checks.tests_failed
                )
            };
            check_items.push(check_list_item(
                "Tests",
                &test_sub,
                state_for(v.checks.test_ok),
            ));
            check_items.push(check_list_item(
                "Test quality",
                "Checks tests make real assertions",
                state_for(v.checks.anti_tautology_ok),
            ));
        } else {
            let single_test_step = v.checks.steps.iter().filter(|s| s.kind == "test").count() == 1;
            for step in &v.checks.steps {
                let detail = if step.kind == "test"
                    && single_test_step
                    && v.stamp_status != StampStatus::Missing
                {
                    format!(
                        "{} ({} passed, {} failed)",
                        step.command, v.checks.tests_passed, v.checks.tests_failed
                    )
                } else {
                    step.command.clone()
                };
                check_items.push(check_list_item(
                    &step.label,
                    &detail,
                    state_for(step.passed),
                ));
            }
        }
        check_items.push(ListItem::new(vec![
            Line::from(""),
            kv_line(
                "Commit",
                short_sha(&v.head_sha),
                Style::default().fg(Color::White),
            ),
            kv_line(
                "Last Level",
                v.profile.to_string(),
                Style::default().fg(INFO_FG),
            ),
            kv_line(
                "Next Profile",
                format!("{} (press [p] / [O])", app.verify_opts.profile),
                Style::default().fg(TEXT_SOFT),
            ),
            kv_line(
                "Stop Hook",
                match &app.repo_policy {
                    Some(p) => format!("{} ({}) [H]", p.stop_hook.mode, p.stop_hook.profile),
                    None => "not initialized".to_string(),
                },
                Style::default().fg(TEXT_SOFT),
            ),
            kv_line(
                "Language",
                v.checks.scope.clone(),
                Style::default().fg(TEXT_SOFT),
            ),
        ]));
    } else {
        check_items.extend(empty_list_item(
            "No check results yet.",
            TEXT_SOFT,
            "Press [v] to run checks ([p] profile · [O] options · [H] stop hook).",
        ));
        check_items.push(ListItem::new(vec![
            Line::from(""),
            kv_line(
                "Next Profile",
                format!("{} ([p] / [O])", app.verify_opts.profile),
                Style::default().fg(INFO_FG),
            ),
            kv_line(
                "Stop Hook",
                match &app.repo_policy {
                    Some(p) => format!("{} ({}) [H]", p.stop_hook.mode, p.stop_hook.profile),
                    None => "not initialized".to_string(),
                },
                Style::default().fg(TEXT_SOFT),
            ),
        ]));
    }

    render_sidebar_list(frame, layout.sidebar, "Checks", check_items, None);
    render_decision_card(frame, layout.decision, build_verify_decision_card(app));

    let mut right_lines = Vec::new();
    if let Some(ref v) = app.verify_report {
        if !v.checks.lint_violations.is_empty() {
            right_lines.push(Line::from(Span::styled(
                "Weak or Fake Tests Found",
                Style::default().fg(ERR_FG).add_modifier(Modifier::BOLD),
            )));
            for lv in &v.checks.lint_violations {
                right_lines.push(Line::from(format!(
                    "  • {}:{} `{}` — {}",
                    lv.file, lv.line, lv.test_name, lv.detail
                )));
            }
            right_lines.push(Line::from(""));
        }
        if !v.checks.policy_violations.is_empty() {
            right_lines.push(Line::from(Span::styled(
                "Project Rule Violations",
                Style::default().fg(ERR_FG).add_modifier(Modifier::BOLD),
            )));
            for pv in &v.checks.policy_violations {
                right_lines.push(Line::from(format!(
                    "  • [{}] {}:{} — {}",
                    pv.rule_id, pv.file, pv.line, pv.detail
                )));
                right_lines.push(styled_line(format!("    Fix: {}", pv.remediation), WARN_FG));
            }
            right_lines.push(Line::from(""));
        }
        if !v.checks.diagnostics.is_empty() {
            right_lines.push(Line::from(Span::styled(
                "Errors & Warnings",
                Style::default().fg(ERR_FG).add_modifier(Modifier::BOLD),
            )));
            for d in &v.checks.diagnostics {
                right_lines.push(Line::from(format!("  {d}")));
            }
            right_lines.push(Line::from(""));
        }

        right_lines.push(section_heading("What Passed"));
        for f in &v.verified_facts {
            right_lines.push(Line::from(vec![
                Span::styled("  ✓ ", Style::default().fg(OK_FG)),
                Span::styled(f.clone(), Style::default().fg(Color::White)),
            ]));
        }
        if !v.artifacts.is_empty() {
            right_lines.push(Line::from(""));
            right_lines.push(section_heading("Saved Outputs"));
            for art in &v.artifacts {
                let short_hash = &art.blake3[..12.min(art.blake3.len())];
                right_lines.push(Line::from(format!(
                    "  • {} ({}) — {} ({} B)",
                    art.name, art.rel_path, short_hash, art.size_bytes
                )));
            }
        }
        if !v.benchmarks.is_empty() {
            right_lines.push(Line::from(""));
            right_lines.push(section_heading("Benchmarks"));
            for b in &v.benchmarks {
                let delta = b
                    .delta_pct
                    .map_or_else(String::new, |d| format!(" ({d:+.2}%)"));
                let (sym, style) = if b.passed {
                    ("✓", Style::default().fg(OK_FG))
                } else {
                    ("✗", Style::default().fg(ERR_FG))
                };
                right_lines.push(Line::from(vec![
                    Span::styled(format!("  {sym} "), style),
                    Span::raw(format!(
                        "{} ({}): {:.3} {}{delta}",
                        b.step, b.metric_name, b.value, b.unit
                    )),
                ]));
            }
        }
        if !v.inferences.is_empty() {
            right_lines.push(Line::from(""));
            right_lines.push(section_heading("Notes"));
            for inf in &v.inferences {
                right_lines.push(Line::from(format!("  • {inf}")));
            }
        }
        if !v.unverified_assumptions.is_empty() {
            right_lines.push(Line::from(""));
            right_lines.push(Line::from(Span::styled(
                "Not Checked Automatically",
                Style::default().fg(WARN_FG).add_modifier(Modifier::BOLD),
            )));
            for ua in &v.unverified_assumptions {
                right_lines.push(Line::from(format!("  • {ua}")));
            }
        }
    } else {
        right_lines.push(styled_line(
            "Press [v] to run build, lint, and test checks.",
            TEXT_MUTED,
        ));
    }

    render_detail_pane(
        frame,
        layout.detail,
        "Check Output & Details",
        right_lines,
        app.detail_scroll,
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckState {
    Pass,
    Fail,
    Stale,
    Pending,
}

fn check_list_item(name: &str, detail: &str, state: CheckState) -> ListItem<'static> {
    let (icon, color, badge) = match state {
        CheckState::Pass => ("✓", OK_FG, "PASS"),
        CheckState::Fail => ("✕", ERR_FG, "FAIL"),
        CheckState::Stale => ("○", WARN_FG, "OUTDATED"),
        CheckState::Pending => ("○", TEXT_MUTED, "PENDING"),
    };
    ListItem::new(vec![
        Line::from(vec![
            Span::styled(format!("{icon} "), Style::default().fg(color)),
            Span::styled(format!("{name:<14}"), Style::default().fg(Color::White)),
            Span::styled(
                badge,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
        ]),
        styled_line(format!("  {detail}"), TEXT_MUTED),
    ])
}

fn build_verify_decision_card(app: &App) -> DecisionCard {
    if app.verifying {
        return DecisionCard {
            title: "Check Results",
            verdict: "RUNNING CHECKS...".to_string(),
            tone: VerdictTone::Info,
            summary: "Running formatting, lint, typecheck, and tests...".to_string(),
            secondary: None,
            actions: vec![("r", "Refresh")],
        };
    }

    let Some(ref v) = app.verify_report else {
        return DecisionCard {
            title: "Check Results",
            verdict: "NOT CHECKED YET".to_string(),
            tone: VerdictTone::Warn,
            summary: "No checks have run for this task or workspace yet.".to_string(),
            secondary: Some(format!("Profile: {}", app.verify_opts.profile)),
            actions: vec![
                ("v", "Run checks"),
                ("p", "Profile"),
                ("O", "Options"),
                ("H", "Stop hook"),
            ],
        };
    };

    let short_head = short_sha(&v.head_sha);
    let total_steps = if v.checks.steps.is_empty() {
        4
    } else {
        v.checks.steps.len()
    };
    match v.stamp_status {
        StampStatus::Clean => DecisionCard {
            title: "Check Results",
            verdict: "ALL CHECKS PASSED".to_string(),
            tone: VerdictTone::Ready,
            summary: format!(
                "All {total_steps} checks passed ({} test(s)) on commit {short_head} with no uncommitted edits.",
                v.checks.tests_passed
            ),
            secondary: Some(format!("Commit {short_head} · next: {}", app.verify_opts.profile)),
            actions: vec![("v", "Re-run"), ("p", "Profile"), ("O", "Options"), ("A", "Approve")],
        },
        StampStatus::Failed => {
            let reason = v
                .blocker
                .as_ref()
                .map(|b| format!("{} — {}", b.condition, b.action_needed))
                .unwrap_or_else(|| "One or more checks failed.".to_string());
            DecisionCard {
                title: "Check Results",
                verdict: "CHECKS FAILED".to_string(),
                tone: VerdictTone::Blocked,
                summary: reason,
                secondary: Some(format!("Commit {short_head} · next: {}", app.verify_opts.profile)),
                actions: vec![("v", "Re-run"), ("p", "Profile"), ("O", "Options"), ("H", "Stop hook")],
            }
        }
        StampStatus::StaleModified => DecisionCard {
            title: "Check Results",
            verdict: "OUTDATED — FILES CHANGED".to_string(),
            tone: VerdictTone::Warn,
            summary: "Files changed after the last passing run. Re-run checks before approving."
                .to_string(),
            secondary: Some(format!("Commit {short_head} · next: {}", app.verify_opts.profile)),
            actions: vec![("v", "Re-run"), ("p", "Profile"), ("O", "Options"), ("H", "Stop hook")],
        },
        StampStatus::StaleHeadMoved => DecisionCard {
            title: "Check Results",
            verdict: "OUTDATED — NEW COMMIT".to_string(),
            tone: VerdictTone::Warn,
            summary:
                "New commits were added after the last passing run. Re-run checks on the latest commit."
                    .to_string(),
            secondary: Some(format!("Commit {short_head} · next: {}", app.verify_opts.profile)),
            actions: vec![("v", "Re-run"), ("p", "Profile"), ("O", "Options"), ("H", "Stop hook")],
        },
        StampStatus::Missing => DecisionCard {
            title: "Check Results",
            verdict: "NOT CHECKED YET".to_string(),
            tone: VerdictTone::Warn,
            summary: "Run checks to confirm everything builds and passes on the latest commit."
                .to_string(),
            secondary: Some(format!("Commit {short_head} · next: {}", app.verify_opts.profile)),
            actions: vec![("v", "Run checks"), ("p", "Profile"), ("O", "Options"), ("H", "Stop hook")],
        },
    }
}

fn render_findings(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let layout = split_tab_layout(area);

    match app.review_view {
        ReviewTabView::Walkthrough => {
            render_walkthrough_tab(frame, app, layout);
            return;
        }
        ReviewTabView::Insights => {
            render_insights_tab(frame, app, layout);
            return;
        }
        ReviewTabView::Issues => {}
    }

    let filter_label = if app.findings_open_only {
        "open"
    } else {
        "all"
    };
    let active_tid = app.selected_task_ref().map(|t| t.id.as_str());
    let scope_label = if app.findings_task_only {
        active_tid.unwrap_or("task")
    } else {
        "all tasks"
    };
    let total_in_scope = app
        .all_findings
        .iter()
        .filter(|f| {
            !app.findings_task_only || active_tid.is_none() || f.task_id.as_deref() == active_tid
        })
        .count();

    let sidebar_inner_w = layout.sidebar.width.saturating_sub(6) as usize;
    let items: Vec<ListItem<'_>> = if app.findings.is_empty() {
        if app.findings_open_only && total_in_scope > 0 {
            empty_list_item(
                format!("All clear — 0 open issues ({total_in_scope} in history)."),
                OK_FG,
                "Press [f] to view history, or [L] for review summary.",
            )
        } else {
            empty_list_item(
                "No review issues yet.",
                OK_FG,
                "Press [f] (open/all), [t] (this task/all), or [L] (summary).",
            )
        }
    } else {
        app.findings
            .iter()
            .map(|f| {
                let is_open = f.status == FindingStatus::Open;
                let sev_upper = f.severity.as_str().to_uppercase();
                let sev_style = if is_open {
                    let color = match f.severity {
                        FindingSeverity::Critical | FindingSeverity::High => ERR_FG,
                        FindingSeverity::Medium => WARN_FG,
                        FindingSeverity::Low | FindingSeverity::Info => INFO_FG,
                    };
                    Style::default().fg(color).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(TEXT_MUTED)
                };
                let (lead_icon, st_label, st_color, title_fg) = match f.status {
                    FindingStatus::Open => ("●", "OPEN", WARN_FG, Color::White),
                    FindingStatus::Resolved => ("✓", "FIXED", OK_FG, TEXT_SOFT),
                    FindingStatus::WontFix => ("–", "IGNORED", TEXT_MUTED, TEXT_MUTED),
                };

                let loc = format_finding_location(f.file.as_str(), f.line, f.line_end);
                let prefix = format!("  {} · ", f.id);
                let show_patch_tag = is_open && f.suggested_patch.is_some();
                let suffix_chars = if show_patch_tag { 12 } else { 0 };
                let loc_budget = sidebar_inner_w
                    .saturating_sub(prefix.chars().count() + st_label.len() + 3 + suffix_chars)
                    .max(18);
                let short_loc = shorten_location(&loc, loc_budget);

                let mut line2 = vec![
                    Span::styled(prefix, Style::default().fg(TEXT_MUTED)),
                    Span::styled(st_label, Style::default().fg(st_color)),
                    Span::styled(format!(" · {short_loc}"), Style::default().fg(TEXT_MUTED)),
                ];
                if show_patch_tag {
                    line2.push(Span::styled(" · fix ready", Style::default().fg(OK_FG)));
                }
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!("{lead_icon} [{sev_upper}] "), sev_style),
                        Span::styled(f.display_title(), Style::default().fg(title_fg)),
                    ]),
                    Line::from(line2),
                ])
            })
            .collect()
    };

    render_sidebar_list(
        frame,
        layout.sidebar,
        format!("Review Issues ({filter_label} · {scope_label})"),
        items,
        (!app.findings.is_empty()).then_some(app.selected_finding),
    );

    let card = if let Some(f) = app.selected_finding_ref() {
        let tone = match f.status {
            FindingStatus::Resolved | FindingStatus::WontFix => VerdictTone::Ready,
            FindingStatus::Open => match f.severity {
                FindingSeverity::Critical | FindingSeverity::High => VerdictTone::Blocked,
                FindingSeverity::Medium | FindingSeverity::Low | FindingSeverity::Info => {
                    VerdictTone::Warn
                }
            },
        };
        let loc = format_finding_location(f.file.as_str(), f.line, f.line_end);
        let secondary = match f.guideline_ref.as_deref() {
            Some(guide) => format!("{} · {loc} · {guide}", f.id),
            None => format!("{} · {loc}", f.id),
        };
        let mut actions = Vec::new();
        if f.status == FindingStatus::Open {
            if f.suggested_patch.is_some() {
                actions.push(("a", "Apply fix"));
            }
            actions.push(("x", "Fixed"));
            actions.push(("W", "Ignore"));
            actions.push(("c", "Comment"));
            actions.push(("l", "Mute rule"));
        } else {
            actions.push(("c", "Comment"));
            actions.push(("f", "Open/All"));
            actions.push(("L", "Summary"));
        }

        DecisionCard {
            title: "Selected Issue",
            verdict: format!(
                "{} · {}",
                f.severity.as_str().to_uppercase(),
                human_finding_status(f.status)
            ),
            tone,
            summary: f.display_title(),
            secondary: Some(secondary),
            actions,
        }
    } else {
        let summary = if app.findings_open_only && total_in_scope > 0 {
            format!("0 open issues ({total_in_scope} resolved or ignored in history).")
        } else {
            "No review issues to handle right now.".to_string()
        };
        DecisionCard {
            title: "Selected Issue",
            verdict: "ALL CLEAR".to_string(),
            tone: VerdictTone::Ready,
            summary,
            secondary: None,
            actions: vec![
                ("g", "Run/Pack review"),
                ("F", "Refine"),
                ("N", "Open issue"),
                ("i", "Insights"),
                ("L", "Summary"),
            ],
        }
    };
    render_decision_card(frame, layout.decision, card);
    render_detail_pane(
        frame,
        layout.detail,
        "Issue Details & Fix",
        build_finding_detail_lines(app),
        app.detail_scroll,
    );
}

fn shorten_location(loc: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if loc.chars().count() <= max_chars {
        return loc.to_string();
    }
    // Keep the trailing file:line segment visible in narrow sidebars.
    if let Some((_, tail)) = loc.rsplit_once('/') {
        let candidate = format!("…/{tail}");
        if candidate.chars().count() <= max_chars {
            return candidate;
        }
    }
    let keep = max_chars.saturating_sub(1);
    let skip = loc.chars().count().saturating_sub(keep);
    let tail: String = loc.chars().skip(skip).collect();
    format!("…{tail}")
}

fn human_finding_status(status: FindingStatus) -> &'static str {
    match status {
        FindingStatus::Open => "Needs action",
        FindingStatus::Resolved => "Already fixed",
        FindingStatus::WontFix => "Ignored",
    }
}

fn human_finding_category(cat: FindingCategory) -> &'static str {
    match cat {
        FindingCategory::Bug => "bug",
        FindingCategory::Security => "security",
        FindingCategory::Concurrency => "concurrency",
        FindingCategory::ErrorHandling => "error handling",
        FindingCategory::Performance => "performance",
        FindingCategory::TestGap => "missing test",
        FindingCategory::Design => "design",
        FindingCategory::Nitpick => "minor note",
    }
}

fn render_walkthrough_tab(frame: &mut Frame<'_>, app: &App, layout: TabLayout) {
    let active_tid = app.selected_task_ref().map(|t| t.id.as_str());
    let scoped_jobs: Vec<&ReviewJob> = app
        .review_jobs
        .iter()
        .filter(|j| {
            !app.findings_task_only || active_tid.is_none() || j.task_id.as_deref() == active_tid
        })
        .collect();
    let active_job = scoped_jobs
        .iter()
        .copied()
        .find(|j| j.status == ReviewJobStatus::Completed)
        .or_else(|| scoped_jobs.first().copied());

    let mut layer_items = Vec::new();
    if let Some(job) = active_job {
        if job.walkthrough_layers.is_empty() {
            layer_items.push(ListItem::new(styled_line(
                "No file breakdown recorded for this review.",
                TEXT_MUTED,
            )));
        } else {
            for wf in &job.walkthrough_layers {
                layer_items.push(ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            format!("[{}] ", wf.layer),
                            Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(wf.path.clone(), Style::default().fg(Color::White)),
                    ]),
                    styled_line(format!("  {}", wf.summary), TEXT_SOFT),
                ]));
            }
        }
    } else {
        layer_items.push(ListItem::new(styled_line(
            "No code reviews yet. Press [g] to run or pack a review.",
            TEXT_MUTED,
        )));
    }
    let rev_noun = if scoped_jobs.len() == 1 {
        "review"
    } else {
        "reviews"
    };
    render_sidebar_list(
        frame,
        layout.sidebar,
        format!("Changed Files ({} {rev_noun})", scoped_jobs.len()),
        layer_items,
        None,
    );

    let card = if let Some(job) = active_job {
        let tone = match job.verdict {
            Some(ReviewVerdict::Pass) => VerdictTone::Ready,
            Some(ReviewVerdict::Fail) => VerdictTone::Blocked,
            _ => VerdictTone::Info,
        };
        let verdict_label = match job.verdict {
            Some(ReviewVerdict::Pass) => "PASSED".to_string(),
            Some(ReviewVerdict::PassWithNitpicks) => "PASSED WITH MINOR NOTES".to_string(),
            Some(ReviewVerdict::Fail) => "NEEDS FIXES".to_string(),
            None => job.status.as_str().to_uppercase(),
        };
        DecisionCard {
            title: "Review Summary",
            verdict: verdict_label,
            tone,
            summary: job
                .summary_md
                .clone()
                .unwrap_or_else(|| "Code review summary generated.".to_string()),
            secondary: Some(format!(
                "{} · review effort {}/5 · risk {}",
                job.id,
                job.effort_score.unwrap_or(0),
                job.risk_level.map(|r| r.as_str()).unwrap_or("-")
            )),
            actions: vec![
                ("g", "Run/Pack review"),
                ("i", "Insights"),
                ("C", "Clean up"),
                ("L", "Issues"),
            ],
        }
    } else {
        DecisionCard {
            title: "Review Summary",
            verdict: "NO REVIEWS YET".to_string(),
            tone: VerdictTone::Info,
            summary: "No code review summary has been recorded yet.".to_string(),
            secondary: Some(format!(
                "Auto-enqueue: {} · Auto-worker: {}",
                if app.review_config.auto_enqueue_on_commit {
                    "ON"
                } else {
                    "OFF"
                },
                if app.worker_config.auto_run_worker {
                    "ON"
                } else {
                    "OFF"
                }
            )),
            actions: vec![("g", "Run/Pack review"), ("i", "Insights"), ("L", "Issues")],
        }
    };
    render_decision_card(frame, layout.decision, card);

    let mut lines = Vec::new();
    if let Some(job) = active_job {
        if !job.guideline_checks.is_empty() {
            lines.push(section_heading("Project Rules Checked"));
            for gc in &job.guideline_checks {
                let (badge, color) = match gc.status {
                    GuidelineCheckStatus::Pass => ("✓ PASS", OK_FG),
                    GuidelineCheckStatus::Fail => ("✕ FAIL", ERR_FG),
                    GuidelineCheckStatus::Na => ("– N/A ", TEXT_MUTED),
                };
                let mut spans = vec![
                    Span::styled(
                        format!("  {badge} "),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(gc.guideline.clone(), Style::default().fg(Color::White)),
                ];
                if !gc.note.trim().is_empty() {
                    spans.push(Span::styled(
                        format!(" — {}", gc.note.trim()),
                        Style::default().fg(TEXT_SOFT),
                    ));
                }
                lines.push(Line::from(spans));
            }
            lines.push(Line::from(""));
        }
        if let Some(ref diag) = job.mermaid_diagram {
            push_indented_section(&mut lines, "Flow Diagram", diag, TEXT_SOFT);
        }
        if let Some(ref sc) = job.statechart_mermaid {
            push_indented_section(&mut lines, "User Flow", sc, TEXT_SOFT);
        }
        if !job.nitpicks.is_empty() {
            lines.push(section_heading("Minor Notes"));
            for n in &job.nitpicks {
                lines.push(styled_line(format!("  • {n}"), TEXT_MUTED));
            }
        }
    }
    if lines.is_empty() {
        lines.push(styled_line(
            "Press [L] to go back to the review issues list.",
            TEXT_MUTED,
        ));
    }
    render_detail_pane(
        frame,
        layout.detail,
        "Summary, Rules & Diagram",
        lines,
        app.detail_scroll,
    );
}

fn render_insights_tab(frame: &mut Frame<'_>, app: &App, layout: TabLayout) {
    let items: Vec<ListItem<'_>> = if app.learnings.is_empty() {
        empty_list_item(
            "No active mute/learning rules.",
            TEXT_SOFT,
            "Press [a] to add a learning rule.",
        )
    } else {
        app.learnings
            .iter()
            .map(|r| {
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!("● {} ", r.id), Style::default().fg(INFO_FG)),
                        Span::styled(r.pattern.clone(), Style::default().fg(Color::White)),
                    ]),
                    styled_line(
                        format!("  {} · hits: {}", r.path_glob, r.hit_count),
                        TEXT_MUTED,
                    ),
                ])
            })
            .collect()
    };

    render_sidebar_list(
        frame,
        layout.sidebar,
        format!("Active Mute Rules ({})", app.learnings.len()),
        items,
        (!app.learnings.is_empty()).then_some(app.selected_learning),
    );

    let card = if let Some(ref ins) = app.insights_report {
        DecisionCard {
            title: "Review Insights & Learnings",
            verdict: format!(
                "{} REVIEWS · {} RULES",
                ins.total_reviews, ins.active_learnings
            ),
            tone: VerdictTone::Info,
            summary: format!(
                "{} total finding(s): {} open, {} ignored (wont_fix).",
                ins.total_findings, ins.open_findings, ins.wont_fix_findings
            ),
            secondary: app
                .selected_learning_ref()
                .map(|r| format!("Selected: {} ({})", r.id, r.path_glob)),
            actions: vec![
                ("a", "Add rule"),
                ("d", "Remove rule"),
                ("g", "Run review"),
                ("i", "Issues"),
                ("L", "Summary"),
            ],
        }
    } else {
        DecisionCard {
            title: "Review Insights & Learnings",
            verdict: "INSIGHTS UNAVAILABLE".to_string(),
            tone: VerdictTone::Warn,
            summary: "No review database state available yet.".to_string(),
            secondary: None,
            actions: vec![("a", "Add rule"), ("i", "Issues")],
        }
    };
    render_decision_card(frame, layout.decision, card);

    let mut lines = Vec::new();
    if let Some(rule) = app.selected_learning_ref() {
        lines.push(section_heading("Selected Mute Rule"));
        lines.push(kv_line("ID", rule.id.clone(), Style::default().fg(INFO_FG)));
        lines.push(kv_line(
            "Path Glob",
            rule.path_glob.clone(),
            Style::default().fg(Color::White),
        ));
        lines.push(kv_line(
            "Pattern",
            rule.pattern.clone(),
            Style::default().fg(Color::White),
        ));
        lines.push(kv_line(
            "Rationale",
            rule.rationale.clone(),
            Style::default().fg(TEXT_SOFT),
        ));
        lines.push(Line::from(""));
    }

    if let Some(ref ins) = app.insights_report {
        if !ins.graduation_candidates.is_empty() {
            lines.push(section_heading("Inverse Trust Pyramid Graduation"));
            for gc in &ins.graduation_candidates {
                lines.push(Line::from(format!(
                    "  • [{}] {} ({}x) — {}",
                    gc.pyramid_layer, gc.target, gc.count, gc.action
                )));
            }
            lines.push(Line::from(""));
        }
        if !ins.hotspots.is_empty() {
            lines.push(section_heading("Defect Hotspots"));
            for h in ins.hotspots.iter().take(8) {
                lines.push(styled_line(
                    format!(
                        "  • {} — {} total ({} open, {} ignored)",
                        h.file, h.total_findings, h.open_findings, h.wont_fix_findings
                    ),
                    TEXT_SOFT,
                ));
            }
            lines.push(Line::from(""));
        }
        if !ins.suggested_guidelines.is_empty() {
            lines.push(section_heading("Suggested Guidelines"));
            for g in &ins.suggested_guidelines {
                lines.push(styled_line(format!("  • {g}"), TEXT_SOFT));
            }
        }
    }
    if lines.is_empty() {
        lines.push(styled_line(
            "Run reviews or add learning rules with [a].",
            TEXT_MUTED,
        ));
    }
    render_detail_pane(
        frame,
        layout.detail,
        "Hotspots, Graduation & Rules",
        lines,
        app.detail_scroll,
    );
}

fn build_finding_detail_lines(app: &App) -> Vec<Line<'static>> {
    let Some(f) = app.selected_finding_ref() else {
        return vec![styled_line(
            "Select an issue on the left to inspect code and apply a fix.",
            TEXT_MUTED,
        )];
    };

    let mut lines = Vec::new();
    push_indented_section(&mut lines, "What's Wrong", &f.mechanism, Color::White);

    if let Some(ref patch) = f.suggested_patch {
        let fix_heading = if f.status == FindingStatus::Open {
            "Suggested Fix (press [a] to apply)"
        } else {
            "Suggested Fix"
        };
        lines.push(Line::from(Span::styled(
            fix_heading,
            Style::default().fg(OK_FG).add_modifier(Modifier::BOLD),
        )));
        for dline in build_patch_diff_lines(
            app.selected_finding_snippet.as_ref(),
            f.line,
            f.line_end,
            patch,
        ) {
            match dline {
                DiffLine::Removed { text, .. } => {
                    lines.push(styled_line(format!("- {text}"), ERR_FG));
                }
                DiffLine::Added { text } => {
                    lines.push(styled_line(format!("+ {text}"), OK_FG));
                }
            }
        }
        lines.push(Line::from(""));
    }

    lines.push(section_heading("Code Context"));
    if let Some(ref snip) = app.selected_finding_snippet {
        let hl_start = f.line.unwrap_or(0);
        let hl_end = f.line_end.unwrap_or(hl_start).max(hl_start);
        for (ln, text) in &snip.lines {
            let in_range = *ln >= hl_start && *ln <= hl_end;
            let style = if in_range {
                Style::default().fg(WARN_FG).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(TEXT_MUTED)
            };
            let marker = if in_range { "▸" } else { " " };
            lines.push(Line::from(Span::styled(
                format!("{marker}{ln:>4} │ {text}"),
                style,
            )));
        }
    } else {
        lines.push(styled_line("  Code snippet unavailable.", TEXT_MUTED));
    }

    lines.push(Line::from(""));
    lines.push(section_heading("Details & Comments"));
    if let Some(ref guide) = f.guideline_ref {
        lines.push(kv_line("Rule", guide.clone(), Style::default().fg(INFO_FG)));
    }
    lines.push(kv_line(
        "Type",
        format!(
            "{} ({} confidence)",
            human_finding_category(f.category),
            f.confidence
        ),
        Style::default().fg(TEXT_SOFT),
    ));
    if let Some(ref tid) = f.task_id {
        lines.push(kv_line("Task", tid.clone(), Style::default().fg(TEXT_SOFT)));
    }
    if let Some(ref jid) = f.review_job_id {
        lines.push(kv_line(
            "Review",
            format!("{jid} (press [L] for summary)"),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    if let Some(ref cmd) = f.repro_cmd {
        lines.push(kv_line(
            "How to repro",
            cmd.clone(),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    if let Some(ref model) = f.reviewer_model {
        lines.push(kv_line(
            "Found by",
            model.clone(),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    if let Some(ref sha) = f.resolved_sha {
        lines.push(kv_line(
            "Fixed commit",
            short_sha(sha),
            Style::default().fg(OK_FG),
        ));
    }
    if let Some(ref note) = f.resolution_note {
        lines.push(kv_line(
            "Note",
            note.clone(),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    if !app.selected_finding_comments.is_empty() {
        lines.push(Line::from(""));
        for c in &app.selected_finding_comments {
            lines.push(Line::from(vec![
                Span::styled(format!("  [{}] ", c.author), Style::default().fg(INFO_FG)),
                Span::styled(c.body.clone(), Style::default().fg(Color::White)),
            ]));
        }
    }

    lines
}

fn render_summary_pr(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let layout = split_tab_layout(area);

    let doctor_ok = app.doctor_report.as_ref().is_some_and(|d| d.ok);
    let verify_clean = app
        .verify_report
        .as_ref()
        .is_some_and(|v| v.stamp_status == StampStatus::Clean);
    let open_findings = app.open_findings_count();
    let any_violation = app.worktrees.iter().any(|w| w.lease_violation.is_some());

    let hygiene_detail = match &app.doctor_report {
        Some(d) if d.ok => format!("ALL {} CHECKS OK", d.checks_passed),
        Some(d) => format!(
            "{} error(s), {} warning(s)",
            d.errors.len(),
            d.warnings.len()
        ),
        None => "Not checked".to_string(),
    };
    let (verify_detail, verify_state) = match app.verify_report.as_ref().map(|v| v.stamp_status) {
        Some(StampStatus::Clean) => ("Passed on latest commit".to_string(), CheckState::Pass),
        Some(StampStatus::Failed) => ("Checks failed".to_string(), CheckState::Fail),
        Some(StampStatus::StaleModified | StampStatus::StaleHeadMoved) => {
            ("Outdated — re-run checks".to_string(), CheckState::Stale)
        }
        _ => ("Not checked yet".to_string(), CheckState::Pending),
    };

    let mut health_items = vec![
        check_list_item(
            "Repo setup",
            &hygiene_detail,
            if doctor_ok {
                CheckState::Pass
            } else {
                CheckState::Fail
            },
        ),
        check_list_item("Tests & lint", &verify_detail, verify_state),
        check_list_item(
            "Review issues",
            &format!("{open_findings} open"),
            if open_findings == 0 {
                CheckState::Pass
            } else {
                CheckState::Stale
            },
        ),
        check_list_item(
            "File scope",
            if any_violation {
                "Edits outside allowed files"
            } else {
                "All edits in allowed files"
            },
            if any_violation {
                CheckState::Fail
            } else {
                CheckState::Pass
            },
        ),
    ];
    if let Some(ref gh) = app.git_health {
        health_items.push(check_list_item(
            "Last 30 days",
            &format!(
                "{:.1}% reverted · {:+} lines",
                gh.revert_rate_pct, gh.net_loc
            ),
            if gh.revert_rate_pct <= 5.0 {
                CheckState::Pass
            } else {
                CheckState::Stale
            },
        ));
    }

    if let Some(ref d) = app.doctor_report
        && let Some(ref g) = d.garden
    {
        let garden_issues = g.policy_violations.len()
            + g.uncovered_source_files.len()
            + g.unwired_verify_steps.len()
            + g.stale_worktrees.len();
        health_items.push(check_list_item(
            "Garden audit",
            &format!(
                "{} policy · {} uncovered · {} unwired · {} stale",
                g.policy_violations.len(),
                g.uncovered_source_files.len(),
                g.unwired_verify_steps.len(),
                g.stale_worktrees.len()
            ),
            if garden_issues == 0 {
                CheckState::Pass
            } else {
                CheckState::Stale
            },
        ));
    }

    if let Some(ref d) = app.doctor_report
        && (!d.errors.is_empty() || !d.warnings.is_empty())
    {
        let mut issue_lines = vec![Line::from("")];
        for err in &d.errors {
            issue_lines.push(styled_line(
                format!("✕ {}: {}", err.check, err.message),
                ERR_FG,
            ));
        }
        for warn in &d.warnings {
            issue_lines.push(styled_line(
                format!("▲ {}: {}", warn.check, warn.message),
                WARN_FG,
            ));
        }
        health_items.push(ListItem::new(issue_lines));
    }

    render_sidebar_list(
        frame,
        layout.sidebar,
        if app.doctor_garden {
            "Pre-Ship Checklist (Garden ON)"
        } else {
            "Pre-Ship Checklist"
        },
        health_items,
        None,
    );

    let mut blockers = Vec::new();
    if !doctor_ok {
        blockers.push("fix repo setup errors");
    }
    if !verify_clean {
        blockers.push("run checks [v]");
    }
    if open_findings > 0 {
        blockers.push("resolve open review issues");
    }
    if any_violation {
        blockers.push("fix out-of-scope edits");
    }

    let card = if blockers.is_empty() {
        DecisionCard {
            title: "Ready to Ship?",
            verdict: "READY TO APPROVE & SHIP".to_string(),
            tone: VerdictTone::Ready,
            summary: "Repo setup is healthy, all checks passed, and 0 review issues remain."
                .to_string(),
            secondary: app.selected_task_ref().map(|t| t.id.clone()),
            actions: vec![
                ("A", "Approve"),
                ("g", "Garden"),
                ("p", "Walkthrough"),
                ("e", "Export PR"),
            ],
        }
    } else {
        let tone = if any_violation || !doctor_ok {
            VerdictTone::Blocked
        } else {
            VerdictTone::Warn
        };
        DecisionCard {
            title: "Ready to Ship?",
            verdict: "NOT READY YET".to_string(),
            tone,
            summary: format!("Remaining: {}.", blockers.join(" · ")),
            secondary: app.selected_task_ref().map(|t| t.id.clone()),
            actions: vec![
                ("v", "Checks"),
                ("g", "Garden"),
                ("p", "Walkthrough"),
                ("e", "Export PR"),
            ],
        }
    };
    render_decision_card(frame, layout.decision, card);
    render_detail_pane(
        frame,
        layout.detail,
        if app.pr_with_walkthrough {
            "Pull Request Summary (with walkthrough)"
        } else {
            "Pull Request Summary"
        },
        build_pr_preview_lines(app),
        app.detail_scroll,
    );
}

fn build_pr_preview_lines(app: &App) -> Vec<Line<'static>> {
    let Some(ref bundle) = app.pr_preview else {
        return vec![styled_line(
            "PR summary unavailable (no git commits yet).",
            TEXT_MUTED,
        )];
    };

    bundle
        .markdown
        .lines()
        .map(|line| {
            if line.starts_with("## ") {
                Line::from(Span::styled(
                    line.to_string(),
                    Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
                ))
            } else if line.starts_with("### ") {
                Line::from(Span::styled(
                    line.to_string(),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ))
            } else if line.starts_with("- ") || line.starts_with("* ") {
                styled_line(line, TEXT_SOFT)
            } else {
                styled_line(line, Color::White)
            }
        })
        .collect()
}

fn render_footer(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);

    let msg_style = if app.banner_is_error {
        Style::default().fg(ERR_FG)
    } else if app.banner_message.starts_with("Tip:") || app.banner_message.starts_with("Ready") {
        Style::default().fg(TEXT_MUTED)
    } else {
        Style::default().fg(OK_FG)
    };
    frame.render_widget(
        Paragraph::new(Span::styled(&app.banner_message, msg_style)),
        rows[0],
    );

    let tab_hints: &[(&str, &str)] = match app.tab {
        Tab::Overview if app.needs_init => &[
            ("I", "Init"),
            ("n", "New"),
            ("v", "Checks"),
            ("p", "Ctx pack"),
        ],
        Tab::Overview => &[
            ("n", "New"),
            ("e", "Edit"),
            ("y", "Claim"),
            ("w", "Workspace"),
            ("p", "Ctx"),
            ("A", "Approve"),
        ],
        Tab::Worktrees => &[
            ("j/k", "Select"),
            ("X", "Remove"),
            ("P", "Prune"),
            ("h", "Hooks"),
            ("o", "Unlock"),
        ],
        Tab::Verify => &[
            ("v", "Run"),
            ("p", "Profile"),
            ("O", "Options"),
            ("H", "Stop hook"),
            ("A", "Approve"),
        ],
        Tab::Findings if app.review_view == ReviewTabView::Walkthrough => &[
            ("g", "Review"),
            ("F", "Refine"),
            ("i", "Insights"),
            ("C", "Clean up"),
            ("L", "Issues"),
        ],
        Tab::Findings if app.review_view == ReviewTabView::Insights => &[
            ("a", "Add rule"),
            ("d", "Remove"),
            ("g", "Review"),
            ("i", "Issues"),
            ("L", "Summary"),
        ],
        Tab::Findings
            if app
                .selected_finding_ref()
                .is_some_and(|f| f.status == FindingStatus::Open) =>
        {
            &[
                ("a", "Apply fix"),
                ("x", "Fixed"),
                ("g", "Review"),
                ("N", "Open"),
                ("i", "Insights"),
                ("L", "Summary"),
            ]
        }
        Tab::Findings => &[
            ("g", "Review"),
            ("F", "Refine"),
            ("N", "Open"),
            ("f", "Open/All"),
            ("i", "Insights"),
            ("L", "Summary"),
        ],
        Tab::DoctorPr => &[
            ("g", "Garden"),
            ("p", "Walkthrough"),
            ("e", "Export"),
            ("A", "Approve"),
        ],
    };

    let global_hints = &[
        ("1-5", "Tabs"),
        ("T", "Toggles"),
        ("?", "Help"),
        ("q", "Quit"),
    ];
    let right_line = action_hints_line(global_hints);
    let right_w = right_line.width() as u16;
    let bar = Layout::horizontal([Constraint::Fill(1), Constraint::Length(right_w)])
        .flex(Flex::SpaceBetween)
        .split(rows[1]);

    frame.render_widget(Paragraph::new(action_hints_line(tab_hints)), bar[0]);
    frame.render_widget(Paragraph::new(right_line), bar[1]);
}

pub(super) fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vertical = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(r);
    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(vertical[1])[1]
}
