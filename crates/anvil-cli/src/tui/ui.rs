use anvil_intent::{
    AttentionState, FindingCategory, FindingSeverity, FindingStatus, GuidelineCheckStatus,
    ReviewJob, ReviewJobStatus, ReviewVerdict, Task, TaskMode, TaskStatus, TaskTier,
};
use anvil_review::{DiffLine, build_patch_diff_lines, format_finding_location, short_sha};
use anvil_verify::StampStatus;
use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Tabs,
        Wrap,
    },
};

use super::app::{App, FormField, ModalState, Tab};

const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

const ACCENT: Color = Color::Rgb(234, 88, 12);
const SURFACE: Color = Color::Rgb(30, 41, 59);
const BORDER_MUTED: Color = Color::DarkGray;
const TEXT_MUTED: Color = Color::DarkGray;
const TEXT_SOFT: Color = Color::Gray;
const OK_FG: Color = Color::Green;
const WARN_FG: Color = Color::Yellow;
const ERR_FG: Color = Color::Red;
const INFO_FG: Color = Color::Cyan;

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

    match &app.modal {
        ModalState::None => {}
        ModalState::Help => render_help_modal(frame),
        ModalState::ConfirmCloseWorktree { task_id } => render_confirm_close_modal(frame, task_id),
        ModalState::NewTask(form) => render_new_task_modal(frame, form),
        ModalState::FindingComment { finding_id, body } => {
            render_text_input_modal(
                frame,
                " Add Comment ",
                &format!("Comment on {finding_id} (Enter sends · Esc cancels)"),
                body,
            );
        }
        ModalState::RequestChanges { task_id, note } => {
            render_text_input_modal(
                frame,
                " Request Changes ",
                &format!("Tell the AI what to change for {task_id} (Enter sends · Esc cancels)"),
                note,
            );
        }
    }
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

fn card_block<'a>(title: impl Into<String>, border_fg: Color) -> Block<'a> {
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
    let summary_line = Line::from(Span::styled(
        card.summary,
        Style::default().fg(Color::White),
    ));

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

fn render_modal_box(
    frame: &mut Frame<'_>,
    pct_x: u16,
    pct_y: u16,
    title: &str,
    border_fg: Color,
    lines: Vec<Line<'static>>,
) {
    let area = centered_rect(pct_x, pct_y, frame.area());
    frame.render_widget(Clear, area);
    let modal = Paragraph::new(lines)
        .block(card_block(title, border_fg))
        .wrap(Wrap { trim: false });
    frame.render_widget(modal, area);
}

fn action_hints_line(hints: &[(&str, &str)]) -> Line<'static> {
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

    let open_findings = app.open_findings_count();
    if open_findings > 0 {
        let noun = if open_findings == 1 {
            "review issue"
        } else {
            "review issues"
        };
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
        let noun = if err_count == 1 {
            "setup issue"
        } else {
            "setup issues"
        };
        right_spans.push(Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)));
        right_spans.push(Span::styled(
            format!("{err_count} {noun}"),
            Style::default().fg(ERR_FG),
        ));
    }

    let right_line = Line::from(right_spans);
    let right_w = right_line.width() as u16;

    if area.height >= 3 && area.width >= 70 {
        let rows = Layout::vertical([Constraint::Length(2), Constraint::Length(1)]).split(area);
        let cols = Layout::horizontal([Constraint::Length(11), Constraint::Fill(1)]).split(rows[0]);
        frame.render_widget(Paragraph::new(anvil_logo_lines().to_vec()), cols[0]);

        let right_rows =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(cols[1]);
        let bar = Layout::horizontal([Constraint::Fill(1), Constraint::Length(right_w)])
            .flex(Flex::SpaceBetween)
            .split(right_rows[0]);
        frame.render_widget(Paragraph::new(left), bar[0]);
        frame.render_widget(Paragraph::new(right_line), bar[1]);

        let task_noun = if app.tasks.len() == 1 {
            "task"
        } else {
            "tasks"
        };
        let ws_noun = if app.worktrees.len() == 1 {
            "workspace"
        } else {
            "workspaces"
        };
        let sub = Line::from(vec![
            Span::styled(
                format!("{} {task_noun}", app.tasks.len()),
                Style::default().fg(TEXT_MUTED),
            ),
            Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)),
            Span::styled(
                format!("{} {ws_noun}", app.worktrees.len()),
                Style::default().fg(TEXT_MUTED),
            ),
        ]);
        frame.render_widget(Paragraph::new(sub), right_rows[1]);
        hairline(frame, rows[1]);
    } else {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);
        let bar = Layout::horizontal([Constraint::Fill(1), Constraint::Length(right_w)])
            .flex(Flex::SpaceBetween)
            .split(rows[0]);
        frame.render_widget(Paragraph::new(left), bar[0]);
        frame.render_widget(Paragraph::new(right_line), bar[1]);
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
        vec![ListItem::new(vec![
            Line::from(Span::styled(
                "No tasks yet.",
                Style::default().fg(TEXT_SOFT),
            )),
            Line::from(Span::styled(
                "Press [n] to create one.",
                Style::default().fg(TEXT_MUTED),
            )),
        ])]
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
                    format!("  {} · {}", t.id, human_task_status(t.status)),
                    Style::default().fg(TEXT_MUTED),
                )];
                if open_f > 0 {
                    let noun = if open_f == 1 { "issue" } else { "issues" };
                    line2.push(Span::styled(
                        format!(" · {open_f} {noun}"),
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
            summary: "This repo isn't set up for Anvil yet. Press [I] to add agent rules, safe Git hooks, and run setup checks.".to_string(),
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
        Line::from(Span::styled(
            "  1. Create a task [n]",
            Style::default().fg(INFO_FG),
        )),
        Line::from(Span::styled(
            "     Give the AI a goal and choose which files it may edit.",
            Style::default().fg(TEXT_SOFT),
        )),
        Line::from(Span::styled(
            "  2. Open a workspace [w]",
            Style::default().fg(INFO_FG),
        )),
        Line::from(Span::styled(
            "     Isolate AI edits so your main branch stays untouched.",
            Style::default().fg(TEXT_SOFT),
        )),
        Line::from(Span::styled(
            "  3. Run checks [v] & Approve [A]",
            Style::default().fg(INFO_FG),
        )),
        Line::from(Span::styled(
            "     Confirm build and tests pass, then press [A] to approve.",
            Style::default().fg(TEXT_SOFT),
        )),
    ]
}

fn build_overview_detail_lines(app: &App) -> Vec<Line<'static>> {
    let Some(t) = app.selected_task_ref() else {
        if app.needs_init {
            let mut lines = vec![
                Line::from(Span::styled(
                    "This repository hasn't been set up for Anvil yet.",
                    Style::default().fg(WARN_FG),
                )),
                Line::from(Span::styled(
                    "Press [I] to add AGENTS.md, .agents/ rules & skills, safe Git hooks, and run setup checks.",
                    Style::default().fg(TEXT_SOFT),
                )),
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
    let tier_label = match t.tier {
        TaskTier::Quick => "Quick",
        TaskTier::Standard => "Standard",
        TaskTier::Arch => "Architecture",
    };
    let mode_label = match t.mode {
        TaskMode::Implement => "AI can edit files",
        TaskMode::ReadOnly => "Read-only (no edits)",
    };
    lines.push(kv_line(
        "Review Level",
        tier_label,
        Style::default().fg(TEXT_SOFT),
    ));
    lines.push(kv_line(
        "Edit Access",
        mode_label,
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
        lines.push(Line::from(Span::styled(
            note.clone(),
            Style::default().fg(Color::White),
        )));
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
        lines.push(Line::from(Span::styled(
            "  No activity recorded yet.",
            Style::default().fg(TEXT_MUTED),
        )));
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

fn human_task_status(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Open => "open",
        TaskStatus::InProgress => "in progress",
        TaskStatus::InReview => "in review",
        TaskStatus::Done => "approved",
        TaskStatus::Blocked => "blocked",
        TaskStatus::Cancelled => "cancelled",
    }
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
        vec![ListItem::new(vec![
            Line::from(Span::styled(
                "No isolated workspaces yet.",
                Style::default().fg(TEXT_SOFT),
            )),
            Line::from(Span::styled(
                "Pick a task in Tab 1 and press [w] to isolate AI edits.",
                Style::default().fg(TEXT_MUTED),
            )),
        ])]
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
                    Line::from(Span::styled(
                        format!("  {}", row.lease.branch),
                        Style::default().fg(TEXT_MUTED),
                    )),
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
            actions: vec![("o", "Unlock Git (2m)"), ("1", "Back to tasks")],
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
                lines.push(Line::from(Span::styled(
                    "  No uncommitted changes.",
                    Style::default().fg(OK_FG),
                )));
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
                "Check Level",
                v.profile.to_string(),
                Style::default().fg(INFO_FG),
            ),
            kv_line(
                "Language",
                v.checks.scope.clone(),
                Style::default().fg(TEXT_SOFT),
            ),
        ]));
    } else {
        check_items.push(ListItem::new(vec![
            Line::from(Span::styled(
                "No check results yet.",
                Style::default().fg(TEXT_SOFT),
            )),
            Line::from(Span::styled(
                "Press [v] to run checks now.",
                Style::default().fg(TEXT_MUTED),
            )),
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
                right_lines.push(Line::from(Span::styled(
                    format!("    Fix: {}", pv.remediation),
                    Style::default().fg(WARN_FG),
                )));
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
        right_lines.push(Line::from(Span::styled(
            "Press [v] to run build, lint, and test checks.",
            Style::default().fg(TEXT_MUTED),
        )));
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
        Line::from(Span::styled(
            format!("  {detail}"),
            Style::default().fg(TEXT_MUTED),
        )),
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
            secondary: None,
            actions: vec![("v", "Run checks")],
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
            secondary: Some(format!("Commit {short_head}")),
            actions: vec![("v", "Re-run checks"), ("A", "Approve task")],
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
                secondary: Some(format!("Commit {short_head}")),
                actions: vec![("v", "Re-run checks")],
            }
        }
        StampStatus::StaleModified => DecisionCard {
            title: "Check Results",
            verdict: "OUTDATED — FILES CHANGED".to_string(),
            tone: VerdictTone::Warn,
            summary: "Files changed after the last passing run. Re-run checks before approving."
                .to_string(),
            secondary: Some(format!("Commit {short_head}")),
            actions: vec![("v", "Re-run checks")],
        },
        StampStatus::StaleHeadMoved => DecisionCard {
            title: "Check Results",
            verdict: "OUTDATED — NEW COMMIT".to_string(),
            tone: VerdictTone::Warn,
            summary:
                "New commits were added after the last passing run. Re-run checks on the latest commit."
                    .to_string(),
            secondary: Some(format!("Commit {short_head}")),
            actions: vec![("v", "Re-run checks")],
        },
        StampStatus::Missing => DecisionCard {
            title: "Check Results",
            verdict: "NOT CHECKED YET".to_string(),
            tone: VerdictTone::Warn,
            summary: "Run checks to confirm everything builds and passes on the latest commit."
                .to_string(),
            secondary: Some(format!("Commit {short_head}")),
            actions: vec![("v", "Run checks")],
        },
    }
}

fn render_findings(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let layout = split_tab_layout(area);

    if app.findings_walkthrough_view {
        render_walkthrough_tab(frame, app, layout);
        return;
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
            vec![ListItem::new(vec![
                Line::from(Span::styled(
                    format!("All clear — 0 open issues ({total_in_scope} in history)."),
                    Style::default().fg(OK_FG),
                )),
                Line::from(Span::styled(
                    "Press [f] to view history, or [L] for review summary.",
                    Style::default().fg(TEXT_MUTED),
                )),
            ])]
        } else {
            vec![ListItem::new(vec![
                Line::from(Span::styled(
                    "No review issues yet.",
                    Style::default().fg(OK_FG),
                )),
                Line::from(Span::styled(
                    "Press [f] (open/all), [t] (this task/all), or [L] (summary).",
                    Style::default().fg(TEXT_MUTED),
                )),
            ])]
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
            actions: vec![("f", "Open/All"), ("t", "Task/All"), ("L", "Summary")],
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
            layer_items.push(ListItem::new(Line::from(Span::styled(
                "No file breakdown recorded for this review.",
                Style::default().fg(TEXT_MUTED),
            ))));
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
                    Line::from(Span::styled(
                        format!("  {}", wf.summary),
                        Style::default().fg(TEXT_SOFT),
                    )),
                ]));
            }
        }
    } else {
        layer_items.push(ListItem::new(Line::from(Span::styled(
            "No code reviews yet. Ask your AI to run /code-review.",
            Style::default().fg(TEXT_MUTED),
        ))));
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
            actions: vec![("L", "Back to issues"), ("C", "Clean up fixed")],
        }
    } else {
        DecisionCard {
            title: "Review Summary",
            verdict: "NO REVIEWS YET".to_string(),
            tone: VerdictTone::Info,
            summary: "No code review summary has been recorded yet.".to_string(),
            secondary: None,
            actions: vec![("L", "Back to issues")],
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
            lines.push(section_heading("Flow Diagram"));
            for dline in diag.lines() {
                lines.push(Line::from(Span::styled(
                    format!("  {dline}"),
                    Style::default().fg(TEXT_SOFT),
                )));
            }
            lines.push(Line::from(""));
        }
        if let Some(ref sc) = job.statechart_mermaid {
            lines.push(section_heading("User Flow"));
            for sline in sc.lines() {
                lines.push(Line::from(Span::styled(
                    format!("  {sline}"),
                    Style::default().fg(TEXT_SOFT),
                )));
            }
            lines.push(Line::from(""));
        }
        if !job.nitpicks.is_empty() {
            lines.push(section_heading("Minor Notes"));
            for n in &job.nitpicks {
                lines.push(Line::from(Span::styled(
                    format!("  • {n}"),
                    Style::default().fg(TEXT_MUTED),
                )));
            }
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "Press [L] to go back to the review issues list.",
            Style::default().fg(TEXT_MUTED),
        )));
    }
    render_detail_pane(
        frame,
        layout.detail,
        "Summary, Rules & Diagram",
        lines,
        app.detail_scroll,
    );
}

fn build_finding_detail_lines(app: &App) -> Vec<Line<'static>> {
    let Some(f) = app.selected_finding_ref() else {
        return vec![Line::from(Span::styled(
            "Select an issue on the left to inspect code and apply a fix.",
            Style::default().fg(TEXT_MUTED),
        ))];
    };

    let mut lines = Vec::new();
    lines.push(section_heading("What's Wrong"));
    for mline in f.mechanism.lines() {
        lines.push(Line::from(Span::styled(
            format!("  {mline}"),
            Style::default().fg(Color::White),
        )));
    }
    if f.mechanism.lines().count() == 0 {
        lines.push(Line::from(""));
    }
    lines.push(Line::from(""));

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
                    lines.push(Line::from(Span::styled(
                        format!("- {text}"),
                        Style::default().fg(ERR_FG),
                    )));
                }
                DiffLine::Added { text } => {
                    lines.push(Line::from(Span::styled(
                        format!("+ {text}"),
                        Style::default().fg(OK_FG),
                    )));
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
        lines.push(Line::from(Span::styled(
            "  Code snippet unavailable.",
            Style::default().fg(TEXT_MUTED),
        )));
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
        && (!d.errors.is_empty() || !d.warnings.is_empty())
    {
        let mut issue_lines = vec![Line::from("")];
        for err in &d.errors {
            issue_lines.push(Line::from(Span::styled(
                format!("✕ {}: {}", err.check, err.message),
                Style::default().fg(ERR_FG),
            )));
        }
        for warn in &d.warnings {
            issue_lines.push(Line::from(Span::styled(
                format!("▲ {}: {}", warn.check, warn.message),
                Style::default().fg(WARN_FG),
            )));
        }
        health_items.push(ListItem::new(issue_lines));
    }

    render_sidebar_list(
        frame,
        layout.sidebar,
        "Pre-Ship Checklist",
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
                ("A", "Approve task"),
                ("v", "Re-run checks"),
                ("r", "Refresh"),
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
                ("v", "Run checks"),
                ("4", "Review issues"),
                ("r", "Refresh"),
            ],
        }
    };
    render_decision_card(frame, layout.decision, card);
    render_detail_pane(
        frame,
        layout.detail,
        "Pull Request Summary",
        build_pr_preview_lines(app),
        app.detail_scroll,
    );
}

fn build_pr_preview_lines(app: &App) -> Vec<Line<'static>> {
    let Some(ref bundle) = app.pr_preview else {
        return vec![Line::from(Span::styled(
            "PR summary unavailable (no git commits yet).",
            Style::default().fg(TEXT_MUTED),
        ))];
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
                Line::from(Span::styled(
                    line.to_string(),
                    Style::default().fg(TEXT_SOFT),
                ))
            } else {
                Line::from(Span::styled(
                    line.to_string(),
                    Style::default().fg(Color::White),
                ))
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
            ("I", "Set up repo"),
            ("n", "New task"),
            ("v", "Run checks"),
            ("r", "Refresh"),
        ],
        Tab::Overview => &[
            ("j/k", "Select"),
            ("A", "Approve"),
            ("R", "Changes"),
            ("n", "New task"),
            ("w", "Workspace"),
            ("v", "Checks"),
        ],
        Tab::Worktrees => &[
            ("j/k", "Select"),
            ("X", "Remove"),
            ("o", "Unlock Git (2m)"),
            ("r", "Refresh"),
        ],
        Tab::Verify => &[("v", "Run checks"), ("j/k", "Scroll"), ("A", "Approve")],
        Tab::Findings if app.findings_walkthrough_view => &[
            ("j/k", "Scroll"),
            ("C", "Clean up"),
            ("L", "Back to issues"),
        ],
        Tab::Findings
            if app
                .selected_finding_ref()
                .is_some_and(|f| f.status == FindingStatus::Open) =>
        {
            &[
                ("j/k", "Select"),
                ("a", "Apply fix"),
                ("x", "Mark fixed"),
                ("f", "Open/All"),
                ("t", "Task/All"),
                ("L", "Summary"),
            ]
        }
        Tab::Findings => &[
            ("j/k", "Select"),
            ("c", "Comment"),
            ("f", "Open/All"),
            ("t", "Task/All"),
            ("L", "Summary"),
        ],
        Tab::DoctorPr => &[
            ("j/k", "Scroll"),
            ("A", "Approve"),
            ("v", "Run checks"),
            ("r", "Refresh"),
        ],
    };

    let global_hints = &[("1-5", "Tabs"), ("?", "Help"), ("q", "Quit")];
    let right_line = action_hints_line(global_hints);
    let right_w = right_line.width() as u16;
    let bar = Layout::horizontal([Constraint::Fill(1), Constraint::Length(right_w)])
        .flex(Flex::SpaceBetween)
        .split(rows[1]);

    frame.render_widget(Paragraph::new(action_hints_line(tab_hints)), bar[0]);
    frame.render_widget(Paragraph::new(right_line), bar[1]);
}

fn render_help_modal(frame: &mut Frame<'_>) {
    let lines = vec![
        Line::from(Span::styled(
            "Workflow: [n] New task → [w] Open workspace → [v] Run checks → [A] Approve",
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "Navigation & Approval",
            Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
        )),
        Line::from("  1..5 / Tab       Switch tabs (J / K fast-scroll details)"),
        Line::from("  j / k / ↑ / ↓    Select item or scroll details"),
        Line::from("  A / R            Approve & close task / Request changes from AI"),
        Line::from(""),
        Line::from(Span::styled(
            "Tasks, Workspaces & Checks",
            Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
        )),
        Line::from("  I                Set up repo for Anvil (rules, hooks, health checks)"),
        Line::from("  n / s / m        New task / Change status / Toggle read-only"),
        Line::from("  w / X            Open or remove isolated workspace"),
        Line::from("  v / o / r        Run checks / Unlock Git safety (2m) / Refresh"),
        Line::from(""),
        Line::from(Span::styled(
            "Code Review (Tab 4)",
            Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
        )),
        Line::from("  a / x / W        Apply suggested fix / Mark fixed / Ignore"),
        Line::from("  c / l / C        Add comment / Mute similar / Clean up fixed"),
        Line::from("  f / t / L        Open vs All / Task vs All / Review summary"),
        Line::from("  Esc / ? / q      Close popup / Quit Anvil"),
    ];
    render_modal_box(
        frame,
        74,
        74,
        "Shortcuts & Workflow (Esc to close)",
        INFO_FG,
        lines,
    );
}

fn render_confirm_close_modal(frame: &mut Frame<'_>, task_id: &str) {
    let lines = vec![
        Line::from(format!("Remove isolated workspace for `{task_id}`?")),
        Line::from(Span::styled(
            "Main repo files stay untouched.",
            Style::default().fg(TEXT_MUTED),
        )),
        Line::from(""),
        action_hints_line(&[("y", "Remove"), ("n / Esc", "Cancel")]),
    ];
    render_modal_box(frame, 56, 28, "Remove Workspace?", WARN_FG, lines);
}

fn render_new_task_modal(frame: &mut Frame<'_>, form: &super::app::NewTaskForm) {
    let marker = |target: FormField| if form.field == target { "▸ " } else { "  " };
    let lines = vec![
        Line::from(Span::styled(
            "Tab next field · Left/Right pick option · Enter create · Esc cancel",
            Style::default().fg(TEXT_MUTED),
        )),
        Line::from(""),
        Line::from(format!(
            "{}Title:          {}",
            marker(FormField::Title),
            form.title
        )),
        Line::from(format!(
            "{}Size / Risk:    <{}>",
            marker(FormField::Tier),
            form.tier_label()
        )),
        Line::from(format!(
            "{}Edit Access:    <{}>",
            marker(FormField::Mode),
            form.mode_label()
        )),
        Line::from(format!(
            "{}Allowed Files:  {}",
            marker(FormField::OwnedPaths),
            form.owned_paths
        )),
        Line::from(Span::styled(
            "  Optional comma-separated paths, e.g. src/**, tests/** (blank = any file)",
            Style::default().fg(TEXT_MUTED),
        )),
    ];
    render_modal_box(frame, 70, 46, "Create New Task", INFO_FG, lines);
}

fn render_text_input_modal(frame: &mut Frame<'_>, title: &str, prompt: &str, value: &str) {
    let lines = vec![
        Line::from(Span::styled(
            prompt.to_string(),
            Style::default().fg(TEXT_SOFT),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("▸ ", Style::default().fg(ACCENT)),
            Span::styled(value.to_string(), Style::default().fg(Color::White)),
        ]),
    ];
    render_modal_box(frame, 64, 28, title.trim(), INFO_FG, lines);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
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
