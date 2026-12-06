use anvil_intent::{
    AttentionState, FindingSeverity, FindingStatus, GuidelineCheckStatus, ReviewJob,
    ReviewJobStatus, ReviewVerdict, Task, TaskMode, TaskStatus, TaskTier,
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
                " Finding Comment ",
                &format!("Comment on {finding_id} (Enter submits · Esc cancels)"),
                body,
            );
        }
        ModalState::RequestChanges { task_id, note } => {
            render_text_input_modal(
                frame,
                " Request Changes ",
                &format!(
                    "Describe changes needed for {task_id} (Enter sends to agent · Esc cancels)"
                ),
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
    let mut spans = Vec::with_capacity(hints.len() * 3);
    for (idx, (key, label)) in hints.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw("   "));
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
        Span::styled(format!("{dirty_count} dirty"), Style::default().fg(WARN_FG))
    };

    let verify_pill = if app.verifying {
        let ch = SPINNER[(app.tick_count as usize) % SPINNER.len()];
        Span::styled(format!("{ch} verifying"), Style::default().fg(INFO_FG))
    } else {
        match app.verify_report.as_ref().map(|v| v.stamp_status) {
            Some(StampStatus::Clean) => Span::styled("✓ verified", Style::default().fg(OK_FG)),
            Some(StampStatus::Failed) => {
                Span::styled("✗ checks failed", Style::default().fg(ERR_FG))
            }
            Some(StampStatus::StaleModified | StampStatus::StaleHeadMoved) => {
                Span::styled("○ stale", Style::default().fg(WARN_FG))
            }
            _ => Span::styled("○ unverified", Style::default().fg(TEXT_MUTED)),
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
            "finding"
        } else {
            "findings"
        };
        right_spans.push(Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)));
        right_spans.push(Span::styled(
            format!("{open_findings} open {noun}"),
            Style::default().fg(WARN_FG),
        ));
    }

    if let Some(d) = &app.doctor_report
        && !d.ok
    {
        right_spans.push(Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)));
        right_spans.push(Span::styled(
            format!("{} hygiene err", d.errors.len()),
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

        let sub = Line::from(vec![
            Span::styled(
                format!("{} task(s)", app.tasks.len()),
                Style::default().fg(TEXT_MUTED),
            ),
            Span::styled("  ·  ", Style::default().fg(TEXT_MUTED)),
            Span::styled(
                format!("{} worktree(s)", app.worktrees.len()),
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
                "Closed at {sha} — {}",
                task.close_evidence.as_deref().unwrap_or("verified")
            ),
            vec![
                ("R", "Request changes"),
                ("w", "Worktree"),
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
            "BLOCKED — OUT OF SCOPE",
            VerdictTone::Blocked,
            "Files were modified outside allowed paths. Review in Worktrees tab.".to_string(),
            vec![("2", "Inspect worktree"), ("R", "Request changes")],
        )
    } else if task.status == TaskStatus::Blocked {
        (
            "BLOCKED",
            VerdictTone::Blocked,
            task.attention_msg
                .clone()
                .unwrap_or_else(|| "Task is blocked and needs intervention.".to_string()),
            vec![("R", "Request changes"), ("v", "Run verify")],
        )
    } else if open_findings > 0 {
        let noun = if open_findings == 1 {
            "finding"
        } else {
            "findings"
        };
        (
            "NEEDS REVIEW",
            VerdictTone::Warn,
            format!("{open_findings} open {noun} must be resolved before approving."),
            vec![
                ("4", "Review findings"),
                ("R", "Request changes"),
                ("v", "Verify"),
            ],
        )
    } else if app.verifying {
        (
            "VERIFYING...",
            VerdictTone::Info,
            "Running compile, clippy, tests, and AST checks on HEAD.".to_string(),
            vec![("3", "View checks")],
        )
    } else {
        match stamp {
            Some(StampStatus::Clean) if task.attention == AttentionState::NeedsAgent => (
                "WAITING FOR AGENT",
                VerdictTone::Info,
                task.attention_msg
                    .clone()
                    .unwrap_or_else(|| "Changes requested — waiting for agent update.".to_string()),
                vec![("A", "Approve anyway"), ("s", "Cycle status")],
            ),
            Some(StampStatus::Clean) => (
                "READY TO APPROVE",
                VerdictTone::Ready,
                "All checks pass on HEAD, 0 open findings, and scope is clean.".to_string(),
                vec![
                    ("A", "Approve & close"),
                    ("R", "Request changes"),
                    ("v", "Re-verify"),
                ],
            ),
            Some(StampStatus::Failed) => (
                "CHECKS FAILED",
                VerdictTone::Blocked,
                "Typecheck, linter, or tests failed. Review errors in Verify tab.".to_string(),
                vec![
                    ("3", "View errors"),
                    ("v", "Re-run verify"),
                    ("R", "Request changes"),
                ],
            ),
            Some(StampStatus::StaleModified | StampStatus::StaleHeadMoved) => (
                "NEEDS RE-VERIFY",
                VerdictTone::Warn,
                "Files or commits changed since last verification.".to_string(),
                vec![("v", "Re-verify"), ("R", "Request changes")],
            ),
            _ => (
                "UNVERIFIED",
                VerdictTone::Warn,
                "Run verification to confirm checks pass before approving.".to_string(),
                vec![
                    ("v", "Run verify"),
                    ("R", "Request changes"),
                    ("w", "Worktree"),
                ],
            ),
        }
    };

    DecisionCard {
        title: "Approval Decision",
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
                "Press n to create a task.",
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
                        "  REVIEW",
                        Style::default().fg(WARN_FG).add_modifier(Modifier::BOLD),
                    ));
                } else if t.attention == AttentionState::NeedsAgent {
                    line1.push(Span::styled(
                        "  AGENT",
                        Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
                    ));
                }

                let open_f = app.open_findings_for_task(&t.id);
                let mut line2 = vec![Span::styled(
                    format!("  {} · {}", t.id, human_task_status(t.status)),
                    Style::default().fg(TEXT_MUTED),
                )];
                if open_f > 0 {
                    line2.push(Span::styled(
                        format!(" · {open_f} open"),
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
            title: "Workspace Onboarding",
            verdict: "REPO NOT INITIALIZED".to_string(),
            tone: VerdictTone::Warn,
            summary: "No Anvil scaffolding found (.agents/, AGENTS.md). Initialize repo setup, Git hooks, and health checks in one step.".to_string(),
            secondary: None,
            actions: vec![("I", "Initialize repo"), ("n", "New task")],
        },
        None => DecisionCard {
            title: "Approval Decision",
            verdict: "NO TASK SELECTED".to_string(),
            tone: VerdictTone::Info,
            summary: "Create a task to track work, isolate edits, and approve changes.".to_string(),
            secondary: None,
            actions: vec![("n", "New task"), ("v", "Verify workspace")],
        },
    };
    render_decision_card(frame, layout.decision, card);
    render_detail_pane(
        frame,
        layout.detail,
        "Task Summary & Activity",
        build_overview_detail_lines(app),
        app.detail_scroll,
    );
}

fn build_overview_detail_lines(app: &App) -> Vec<Line<'static>> {
    let Some(t) = app.selected_task_ref() else {
        if app.needs_init {
            return vec![
                Line::from(Span::styled(
                    "Workspace is not initialized for Anvil yet.",
                    Style::default().fg(WARN_FG),
                )),
                Line::from(Span::styled(
                    "Press `I` to scaffold AGENTS.md, CLAUDE.md, .agents/, install Git hooks, and run doctor.",
                    Style::default().fg(TEXT_MUTED),
                )),
            ];
        }
        return vec![Line::from(Span::styled(
            "Select a task on the left or press `n` to create one.",
            Style::default().fg(TEXT_MUTED),
        ))];
    };

    let mut lines = vec![section_heading("Overview")];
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
        TaskMode::Implement => "Read-Write",
        TaskMode::ReadOnly => "Read-Only",
    };
    lines.push(kv_line(
        "Policy",
        format!("{tier_label} · {mode_label}"),
        Style::default().fg(TEXT_SOFT),
    ));
    lines.push(kv_line(
        "Branch",
        t.branch.as_deref().unwrap_or("main workspace"),
        Style::default().fg(TEXT_SOFT),
    ));
    if let Some(ref wt) = t.worktree_path {
        lines.push(kv_line(
            "Worktree",
            wt.clone(),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    lines.push(kv_line(
        "Allowed Paths",
        if t.owned_paths.is_empty() {
            "unrestricted".to_string()
        } else {
            t.owned_paths.join(", ")
        },
        Style::default().fg(TEXT_SOFT),
    ));
    if let Some(ref owner) = t.claimed_by {
        lines.push(kv_line(
            "Claimed By",
            owner.clone(),
            Style::default().fg(INFO_FG),
        ));
    }
    if let Some(ref gh) = app.git_health {
        lines.push(kv_line(
            "Git 30d",
            format!(
                "{} commits · {:.1}% revert · {:.1}% 48h-fix · {:+} net LOC",
                gh.commits_analyzed, gh.revert_rate_pct, gh.fix_forward_rate_pct, gh.net_loc
            ),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    if let Some(ref st) = app.anvil_stats
        && st.total_verify_runs > 0
    {
        let rate = (st.clean_verify_runs as f64 / st.total_verify_runs as f64) * 100.0;
        lines.push(kv_line(
            "Clean Verify",
            format!(
                "{}/{} ({rate:.1}%)",
                st.clean_verify_runs, st.total_verify_runs
            ),
            Style::default().fg(OK_FG),
        ));
    }

    if let Some(ref note) = t.handoff_note {
        lines.push(Line::from(""));
        lines.push(section_heading("Latest Handoff"));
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
            "  No events recorded yet.",
            Style::default().fg(TEXT_MUTED),
        )));
    } else {
        for ev in app.recent_events.iter().take(6) {
            let ts = ev.ts.format_hms();
            let tid = ev.task_id.as_deref().unwrap_or("-");
            lines.push(Line::from(vec![
                Span::styled(format!("  {ts}  "), Style::default().fg(TEXT_MUTED)),
                Span::styled(format!("{:<18} ", ev.kind), Style::default().fg(INFO_FG)),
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

fn render_worktrees(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let layout = split_tab_layout(area);

    let items: Vec<ListItem<'_>> = if app.worktrees.is_empty() {
        vec![ListItem::new(vec![
            Line::from(Span::styled(
                "No active worktrees.",
                Style::default().fg(TEXT_SOFT),
            )),
            Line::from(Span::styled(
                "Select a task in Overview and press w.",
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
                            "  LEASE VIOLATION",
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
        "Worktrees",
        items,
        (!app.worktrees.is_empty()).then_some(app.selected_worktree),
    );

    let card = if let Some(row) = app.selected_worktree_ref() {
        if let Some(ref viol) = row.lease_violation {
            DecisionCard {
                title: "Scope & Git Guard",
                verdict: "LEASE VIOLATION".to_string(),
                tone: VerdictTone::Blocked,
                summary: viol.clone(),
                secondary: Some(format!("{} · {}", row.lease.task_id, row.lease.branch)),
                actions: vec![("X", "Close worktree"), ("o", "120s override")],
            }
        } else {
            let dirty = row.status.as_ref().map(|s| s.dirty_count()).unwrap_or(0);
            DecisionCard {
                title: "Scope & Git Guard",
                verdict: "SCOPE CLEAN".to_string(),
                tone: VerdictTone::Ready,
                summary: format!(
                    "All changes stay within allowed paths ({dirty} uncommitted file(s))."
                ),
                secondary: Some(format!("{} · {}", row.lease.task_id, row.lease.branch)),
                actions: vec![("X", "Close worktree"), ("o", "120s override")],
            }
        }
    } else {
        DecisionCard {
            title: "Scope & Git Guard",
            verdict: "GIT GUARD ACTIVE".to_string(),
            tone: VerdictTone::Info,
            summary: "Destructive Git operations (reset, stash, clean, amend, force-push) require an override token.".to_string(),
            secondary: None,
            actions: vec![("o", "Issue 120s override"), ("1", "Open task view")],
        }
    };
    render_decision_card(frame, layout.decision, card);

    let mut lines = Vec::new();
    if let Some(row) = app.selected_worktree_ref() {
        lines.push(section_heading("Selected Worktree"));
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
        lines.push(kv_line("Path", rel_path, Style::default().fg(TEXT_SOFT)));
        lines.push(kv_line(
            "Allowed Paths",
            if row.lease.owned_paths.is_empty() {
                "unrestricted".to_string()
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
                    "  Working tree clean.",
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

    lines.push(section_heading("Main Repository & Override Token"));
    if let Some(ref g) = app.repo_git {
        lines.push(kv_line(
            "Branch",
            g.branch.as_deref().unwrap_or("detached"),
            Style::default().fg(Color::White),
        ));
        lines.push(kv_line(
            "Status",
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
                "Override",
                format!("Active Git Override Token ({}s left)", tok.remaining_secs()),
                Style::default().fg(WARN_FG).add_modifier(Modifier::BOLD),
            ));
            lines.push(kv_line(
                "Token",
                tok.token.clone(),
                Style::default().fg(TEXT_SOFT),
            ));
        }
        None => lines.push(kv_line(
            "Git Override",
            "Locked (press o to issue a 120s token)",
            Style::default().fg(OK_FG),
        )),
    }

    render_detail_pane(
        frame,
        layout.detail,
        "Files & Repository Guard",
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
                "AST anti-tautology lint",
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
                "Profile",
                v.profile.to_string(),
                Style::default().fg(INFO_FG),
            ),
            kv_line(
                "Scope",
                v.checks.scope.clone(),
                Style::default().fg(TEXT_SOFT),
            ),
        ]));
    } else {
        check_items.push(ListItem::new(vec![
            Line::from(Span::styled(
                "No checks recorded yet.",
                Style::default().fg(TEXT_SOFT),
            )),
            Line::from(Span::styled(
                "Press `v` to verify the workspace.",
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
                "Anti-Tautology Lint Violations",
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
                "Policy Guard Violations",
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
                "Diagnostics",
                Style::default().fg(ERR_FG).add_modifier(Modifier::BOLD),
            )));
            for d in &v.checks.diagnostics {
                right_lines.push(Line::from(format!("  {d}")));
            }
            right_lines.push(Line::from(""));
        }

        right_lines.push(section_heading("Verified Facts"));
        for f in &v.verified_facts {
            right_lines.push(Line::from(vec![
                Span::styled("  ✓ ", Style::default().fg(OK_FG)),
                Span::styled(f.clone(), Style::default().fg(Color::White)),
            ]));
        }
        if !v.artifacts.is_empty() {
            right_lines.push(Line::from(""));
            right_lines.push(section_heading("Stamped Artifacts"));
            for art in &v.artifacts {
                let short_hash = &art.blake3[..12.min(art.blake3.len())];
                right_lines.push(Line::from(format!(
                    "  • {} ({}) — blake3:{} ({} B)",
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
            right_lines.push(section_heading("Inferences"));
            for inf in &v.inferences {
                right_lines.push(Line::from(format!("  • {inf}")));
            }
        }
        if !v.unverified_assumptions.is_empty() {
            right_lines.push(Line::from(""));
            right_lines.push(Line::from(Span::styled(
                "Unverified Assumptions",
                Style::default().fg(WARN_FG).add_modifier(Modifier::BOLD),
            )));
            for ua in &v.unverified_assumptions {
                right_lines.push(Line::from(format!("  • {ua}")));
            }
        }
    } else {
        right_lines.push(Line::from(Span::styled(
            "Press `v` to run verification checks.",
            Style::default().fg(TEXT_MUTED),
        )));
    }

    render_detail_pane(
        frame,
        layout.detail,
        "Results & Diagnostics",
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
        CheckState::Stale => ("○", WARN_FG, "STALE"),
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
            title: "Verification Verdict",
            verdict: "RUNNING CHECKS...".to_string(),
            tone: VerdictTone::Info,
            summary: "Executing format, typecheck, lint, and test verification checks.".to_string(),
            secondary: None,
            actions: vec![("r", "Refresh")],
        };
    }

    let Some(ref v) = app.verify_report else {
        return DecisionCard {
            title: "Verification Verdict",
            verdict: "UNVERIFIED".to_string(),
            tone: VerdictTone::Warn,
            summary: "No verification run found for this workspace yet.".to_string(),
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
            title: "Verification Verdict",
            verdict: "VERIFIED ON HEAD".to_string(),
            tone: VerdictTone::Ready,
            summary: format!(
                "All {total_steps} checks passed ({} test(s)) on commit {short_head} with no uncommitted edits.",
                v.checks.tests_passed
            ),
            secondary: Some(format!("HEAD {short_head}")),
            actions: vec![("v", "Re-run checks"), ("A", "Approve task")],
        },
        StampStatus::Failed => {
            let reason = v
                .blocker
                .as_ref()
                .map(|b| format!("{} — {}", b.condition, b.action_needed))
                .unwrap_or_else(|| "One or more verification checks failed.".to_string());
            DecisionCard {
                title: "Verification Verdict",
                verdict: "CHECKS FAILED".to_string(),
                tone: VerdictTone::Blocked,
                summary: reason,
                secondary: Some(format!("HEAD {short_head}")),
                actions: vec![("v", "Re-run checks")],
            }
        }
        StampStatus::StaleModified => DecisionCard {
            title: "Verification Verdict",
            verdict: "STALE — FILES EDITED".to_string(),
            tone: VerdictTone::Warn,
            summary:
                "Workspace files changed after the last passing check. Re-verify before approving."
                    .to_string(),
            secondary: Some(format!("HEAD {short_head}")),
            actions: vec![("v", "Re-verify")],
        },
        StampStatus::StaleHeadMoved => DecisionCard {
            title: "Verification Verdict",
            verdict: "STALE — NEW COMMIT".to_string(),
            tone: VerdictTone::Warn,
            summary: "HEAD moved after the last passing check. Re-verify on the current commit."
                .to_string(),
            secondary: Some(format!("HEAD {short_head}")),
            actions: vec![("v", "Re-verify")],
        },
        StampStatus::Missing => DecisionCard {
            title: "Verification Verdict",
            verdict: "UNVERIFIED".to_string(),
            tone: VerdictTone::Warn,
            summary: "Run verification to prove typecheck, lint, and tests pass on HEAD."
                .to_string(),
            secondary: Some(format!("HEAD {short_head}")),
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
    let scope_label = if app.findings_task_only {
        app.selected_task_ref()
            .map(|t| t.id.as_str())
            .unwrap_or("task")
    } else {
        "all tasks"
    };
    let items: Vec<ListItem<'_>> = if app.findings.is_empty() {
        vec![ListItem::new(vec![
            Line::from(Span::styled(
                "No findings match the current filter.",
                Style::default().fg(OK_FG),
            )),
            Line::from(Span::styled(
                "Press `f` (open/all), `t` (task scope), or `L` (walkthrough).",
                Style::default().fg(TEXT_MUTED),
            )),
        ])]
    } else {
        app.findings
            .iter()
            .map(|f| {
                let sev_color = match f.severity {
                    FindingSeverity::Critical | FindingSeverity::High => ERR_FG,
                    FindingSeverity::Medium => WARN_FG,
                    FindingSeverity::Low | FindingSeverity::Info => INFO_FG,
                };
                let (st_label, st_color) = match f.status {
                    FindingStatus::Open => ("OPEN", WARN_FG),
                    FindingStatus::Resolved => ("RESOLVED", OK_FG),
                    FindingStatus::WontFix => ("SKIPPED", TEXT_MUTED),
                };
                let loc = format_finding_location(f.file.as_str(), f.line, f.line_end);
                let mut line2 = vec![
                    Span::styled(format!("  {} · ", f.id), Style::default().fg(TEXT_MUTED)),
                    Span::styled(st_label, Style::default().fg(st_color)),
                    Span::styled(format!(" · {loc}"), Style::default().fg(TEXT_MUTED)),
                ];
                if let Some(ref guide) = f.guideline_ref {
                    line2.push(Span::styled(
                        format!(" · {guide}"),
                        Style::default().fg(INFO_FG),
                    ));
                }
                if f.suggested_patch.is_some() {
                    line2.push(Span::styled(" · patch ready", Style::default().fg(OK_FG)));
                }
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            format!("● [{}] ", f.severity.as_str().to_uppercase()),
                            Style::default().fg(sev_color).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(f.display_title(), Style::default().fg(Color::White)),
                    ]),
                    Line::from(line2),
                ])
            })
            .collect()
    };

    render_sidebar_list(
        frame,
        layout.sidebar,
        format!("Findings ({filter_label} · {scope_label})"),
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
        if f.suggested_patch.is_some() {
            actions.push(("a", "Apply patch"));
        }
        actions.push(("x", "Resolve"));
        actions.push(("W", "Skip"));
        actions.push(("c", "Comment"));
        actions.push(("l", "Save rule"));

        DecisionCard {
            title: "Review Decision",
            verdict: format!("{} · {}", f.severity.as_str().to_uppercase(), f.status),
            tone,
            summary: f.display_title(),
            secondary: Some(secondary),
            actions,
        }
    } else {
        DecisionCard {
            title: "Review Decision",
            verdict: "NO OPEN FINDINGS".to_string(),
            tone: VerdictTone::Ready,
            summary: "Nothing left to review under the current filter.".to_string(),
            secondary: None,
            actions: vec![("f", "Open/all"), ("t", "Task scope"), ("L", "Walkthrough")],
        }
    };
    render_decision_card(frame, layout.decision, card);
    render_detail_pane(
        frame,
        layout.detail,
        "Code Context & Discussion",
        build_finding_detail_lines(app),
        app.detail_scroll,
    );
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
                "No layer breakdown recorded for this review.",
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
            "No review jobs yet. Run `anvil review pack` + `ingest`.",
            Style::default().fg(TEXT_MUTED),
        ))));
    }
    render_sidebar_list(
        frame,
        layout.sidebar,
        format!("Walkthrough ({} jobs)", scoped_jobs.len()),
        layer_items,
        None,
    );

    let card = if let Some(job) = active_job {
        let tone = match job.verdict {
            Some(ReviewVerdict::Pass) => VerdictTone::Ready,
            Some(ReviewVerdict::Fail) => VerdictTone::Blocked,
            _ => VerdictTone::Info,
        };
        let verdict_label = job
            .verdict
            .map(|v| v.as_str().to_string())
            .unwrap_or_else(|| job.status.as_str().to_string())
            .to_uppercase();
        DecisionCard {
            title: "Review Walkthrough",
            verdict: verdict_label,
            tone,
            summary: job
                .summary_md
                .clone()
                .unwrap_or_else(|| "Review walkthrough generated.".to_string()),
            secondary: Some(format!(
                "{} · effort {}/5 · risk {}",
                job.id,
                job.effort_score.unwrap_or(0),
                job.risk_level.map(|r| r.as_str()).unwrap_or("-")
            )),
            actions: vec![("L", "Findings list"), ("C", "Compact stale")],
        }
    } else {
        DecisionCard {
            title: "Review Walkthrough",
            verdict: "NO REVIEWS".to_string(),
            tone: VerdictTone::Info,
            summary: "No review walkthrough recorded yet.".to_string(),
            secondary: None,
            actions: vec![("L", "Findings list")],
        }
    };
    render_decision_card(frame, layout.decision, card);

    let mut lines = Vec::new();
    if let Some(job) = active_job {
        if !job.guideline_checks.is_empty() {
            lines.push(section_heading("Guideline Compliance"));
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
            lines.push(section_heading("Architecture / Flow Diagram"));
            for dline in diag.lines() {
                lines.push(Line::from(Span::styled(
                    format!("  {dline}"),
                    Style::default().fg(TEXT_SOFT),
                )));
            }
            lines.push(Line::from(""));
        }
        if let Some(ref sc) = job.statechart_mermaid {
            lines.push(section_heading("User-POV Statechart"));
            for sline in sc.lines() {
                lines.push(Line::from(Span::styled(
                    format!("  {sline}"),
                    Style::default().fg(TEXT_SOFT),
                )));
            }
            lines.push(Line::from(""));
        }
        if !job.nitpicks.is_empty() {
            lines.push(section_heading("Nitpicks & Suppressed"));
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
            "Press `L` to return to the findings list.",
            Style::default().fg(TEXT_MUTED),
        )));
    }
    render_detail_pane(
        frame,
        layout.detail,
        "Diagram & Notes",
        lines,
        app.detail_scroll,
    );
}

fn build_finding_detail_lines(app: &App) -> Vec<Line<'static>> {
    let Some(f) = app.selected_finding_ref() else {
        return vec![Line::from(Span::styled(
            "Select a finding on the left to inspect code and apply fixes.",
            Style::default().fg(TEXT_MUTED),
        ))];
    };

    let mut lines = Vec::new();
    lines.push(section_heading("Finding & Guideline"));
    for mline in f.mechanism.lines() {
        lines.push(Line::from(Span::styled(
            format!("  {mline}"),
            Style::default().fg(Color::White),
        )));
    }
    if f.mechanism.lines().count() == 0 {
        lines.push(Line::from(""));
    }
    if let Some(ref guide) = f.guideline_ref {
        lines.push(kv_line(
            "Guideline",
            guide.clone(),
            Style::default().fg(INFO_FG),
        ));
    }
    lines.push(kv_line(
        "Category",
        format!("{} ({} confidence)", f.category, f.confidence),
        Style::default().fg(TEXT_SOFT),
    ));
    if let Some(ref tid) = f.task_id {
        lines.push(kv_line("Task", tid.clone(), Style::default().fg(TEXT_SOFT)));
    }
    if let Some(ref jid) = f.review_job_id {
        let rev_txt = app
            .selected_finding_review_job()
            .and_then(|j| j.summary_md.as_deref())
            .and_then(|s| s.lines().find(|l| !l.trim().is_empty()))
            .map(|sum| format!("{jid} — {}", sum.trim()))
            .unwrap_or_else(|| jid.clone());
        lines.push(kv_line("Review", rev_txt, Style::default().fg(TEXT_SOFT)));
    }
    if let Some(ref cmd) = f.repro_cmd {
        lines.push(kv_line(
            "Repro",
            cmd.clone(),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    lines.push(Line::from(""));

    if let Some(ref patch) = f.suggested_patch {
        lines.push(Line::from(Span::styled(
            "Suggested Fix (press a to apply)",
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

    lines.push(section_heading("Source Context"));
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
            "  Source preview unavailable.",
            Style::default().fg(TEXT_MUTED),
        )));
    }

    lines.push(Line::from(""));
    lines.push(section_heading("Discussion & Resolution"));
    if let Some(ref model) = f.reviewer_model {
        lines.push(kv_line(
            "Reviewer",
            model.clone(),
            Style::default().fg(TEXT_SOFT),
        ));
    }
    if let Some(ref sha) = f.resolved_sha {
        lines.push(kv_line(
            "Resolved SHA",
            short_sha(sha),
            Style::default().fg(OK_FG),
        ));
    }
    if let Some(ref note) = f.resolution_note {
        lines.push(kv_line(
            "Resolution",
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
        Some(d) if d.ok => format!("HEALTHY ({} checks passed)", d.checks_passed),
        Some(d) => format!(
            "{} error(s), {} warning(s)",
            d.errors.len(),
            d.warnings.len()
        ),
        None => "not checked".to_string(),
    };
    let (verify_detail, verify_state) = match app.verify_report.as_ref().map(|v| v.stamp_status) {
        Some(StampStatus::Clean) => ("Clean on current HEAD".to_string(), CheckState::Pass),
        Some(StampStatus::Failed) => ("Checks failed".to_string(), CheckState::Fail),
        Some(StampStatus::StaleModified | StampStatus::StaleHeadMoved) => {
            ("Stale — re-verify".to_string(), CheckState::Stale)
        }
        _ => ("Not verified yet".to_string(), CheckState::Pending),
    };

    let mut health_items = vec![
        check_list_item(
            "Repo hygiene",
            &hygiene_detail,
            if doctor_ok {
                CheckState::Pass
            } else {
                CheckState::Fail
            },
        ),
        check_list_item("HEAD verify", &verify_detail, verify_state),
        check_list_item(
            "Findings",
            &format!("{open_findings} open"),
            if open_findings == 0 {
                CheckState::Pass
            } else {
                CheckState::Stale
            },
        ),
        check_list_item(
            "Worktrees",
            if any_violation {
                "Out-of-scope edits"
            } else {
                "Clean scope"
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
            "Git 30d",
            &format!("{:.1}% revert · {:+} LOC", gh.revert_rate_pct, gh.net_loc),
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
        "Readiness & Hygiene",
        health_items,
        None,
    );

    let mut blockers = Vec::new();
    if !doctor_ok {
        blockers.push("fix repo hygiene errors");
    }
    if !verify_clean {
        blockers.push("run verification (v)");
    }
    if open_findings > 0 {
        blockers.push("resolve open findings");
    }
    if any_violation {
        blockers.push("clear worktree lease violation");
    }

    let card = if blockers.is_empty() {
        DecisionCard {
            title: "PR Readiness",
            verdict: "READY TO APPROVE & SHIP".to_string(),
            tone: VerdictTone::Ready,
            summary: "Hygiene is healthy, HEAD verification passed, and 0 findings remain open."
                .to_string(),
            secondary: app.selected_task_ref().map(|t| t.id.clone()),
            actions: vec![("A", "Approve task"), ("v", "Re-verify"), ("r", "Refresh")],
        }
    } else {
        let tone = if any_violation || !doctor_ok {
            VerdictTone::Blocked
        } else {
            VerdictTone::Warn
        };
        DecisionCard {
            title: "PR Readiness",
            verdict: "ACTION NEEDED BEFORE PR".to_string(),
            tone,
            summary: format!("Remaining: {}.", blockers.join(" · ")),
            secondary: app.selected_task_ref().map(|t| t.id.clone()),
            actions: vec![
                ("v", "Run verify"),
                ("4", "Review findings"),
                ("r", "Refresh"),
            ],
        }
    };
    render_decision_card(frame, layout.decision, card);
    render_detail_pane(
        frame,
        layout.detail,
        "PR Summary Preview",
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
    } else if app.banner_message.starts_with("Ready") {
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
            ("I", "Init repo"),
            ("n", "New"),
            ("v", "Verify"),
            ("r", "Refresh"),
        ],
        Tab::Overview => &[
            ("j/k", "Select"),
            ("A", "Approve"),
            ("R", "Changes"),
            ("n", "New"),
            ("w", "Worktree"),
            ("v", "Verify"),
        ],
        Tab::Worktrees => &[
            ("j/k", "Select"),
            ("X", "Close worktree"),
            ("o", "120s override"),
            ("r", "Refresh"),
        ],
        Tab::Verify => &[("v", "Run verify"), ("j/k", "Scroll"), ("A", "Approve")],
        Tab::Findings => &[
            ("j/k", "Select"),
            ("a", "Patch"),
            ("x", "Resolve"),
            ("c", "Comment"),
            ("t", "Task"),
            ("L", "Walkthrough"),
        ],
        Tab::DoctorPr => &[
            ("j/k", "Scroll"),
            ("A", "Approve"),
            ("v", "Verify"),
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
            "Navigation & Decisions",
            Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
        )),
        Line::from("  1..5 / Tab       Switch tabs"),
        Line::from("  j / k / ↑ / ↓    Select item or scroll details (J / K fast scroll)"),
        Line::from("  A                Approve & close task (requires clean HEAD + 0 findings)"),
        Line::from("  R                Request changes and hand task back to agent"),
        Line::from(""),
        Line::from(Span::styled(
            "Tasks, Worktrees & Checks",
            Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
        )),
        Line::from("  I                Initialize repo (.agents/, AGENTS.md, hooks, doctor)"),
        Line::from("  n / s / m        New task / Cycle status / Toggle read-only mode"),
        Line::from("  w / X            Open or close isolated worktree"),
        Line::from("  v / o / r        Run HEAD verify / Issue 120s git override / Refresh"),
        Line::from(""),
        Line::from(Span::styled(
            "Code Review Findings",
            Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
        )),
        Line::from("  a / x / W        Apply suggested patch / Resolve / Mark won't-fix"),
        Line::from("  c / l / C        Comment / Save learning rule / Compact stale findings"),
        Line::from("  f / t / L        Open filter / Task scope / Walkthrough view"),
        Line::from(""),
        Line::from("  Esc / ? / q      Close modal / Quit"),
    ];
    render_modal_box(
        frame,
        66,
        68,
        "Keyboard Shortcuts (`Esc` to close)",
        INFO_FG,
        lines,
    );
}

fn render_confirm_close_modal(frame: &mut Frame<'_>, task_id: &str) {
    let lines = vec![
        Line::from(format!("Close and prune worktree for `{task_id}`?")),
        Line::from(""),
        action_hints_line(&[("y", "Confirm"), ("n / Esc", "Cancel")]),
    ];
    render_modal_box(frame, 54, 24, "Confirm Close Worktree", WARN_FG, lines);
}

fn render_new_task_modal(frame: &mut Frame<'_>, form: &super::app::NewTaskForm) {
    let marker = |target: FormField| if form.field == target { "▸ " } else { "  " };
    let lines = vec![
        Line::from(Span::styled(
            "Tab moves fields · Left/Right changes options · Enter submits · Esc cancels",
            Style::default().fg(TEXT_MUTED),
        )),
        Line::from(""),
        Line::from(format!("{}Title: {}", marker(FormField::Title), form.title)),
        Line::from(format!(
            "{}Tier:  <{}>",
            marker(FormField::Tier),
            form.tier_label()
        )),
        Line::from(format!(
            "{}Mode:  <{}>",
            marker(FormField::Mode),
            form.mode_label()
        )),
        Line::from(format!(
            "{}Allowed Paths (comma-sep): {}",
            marker(FormField::OwnedPaths),
            form.owned_paths
        )),
    ];
    render_modal_box(frame, 64, 42, "Create New Task", INFO_FG, lines);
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
