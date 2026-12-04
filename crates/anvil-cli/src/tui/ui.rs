use anvil_intent::{
    AttentionState, FindingSeverity, FindingStatus, TaskMode, TaskStatus, TaskTier, route_task,
};
use anvil_verify::StampStatus;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap},
};

use super::app::{App, FormField, ModalState, Tab};

const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

/// Renders the entire `anvil` command center TUI onto `frame`.
pub fn render(frame: &mut Frame<'_>, app: &App) {
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(2),
            Constraint::Min(10),
            Constraint::Length(3),
        ])
        .split(frame.area());

    render_header(frame, app, outer[0]);
    render_tabs(frame, app, outer[1]);

    match app.tab {
        Tab::Overview => render_overview(frame, app, outer[2]),
        Tab::Worktrees => render_worktrees(frame, app, outer[2]),
        Tab::Verify => render_verify(frame, app, outer[2]),
        Tab::Findings => render_findings(frame, app, outer[2]),
        Tab::DoctorPr => render_doctor_pr(frame, app, outer[2]),
    }

    render_footer(frame, app, outer[3]);

    match &app.modal {
        ModalState::None => {}
        ModalState::Help => render_help_modal(frame),
        ModalState::ConfirmCloseWorktree { task_id } => render_confirm_close_modal(frame, task_id),
        ModalState::NewTask(form) => render_new_task_modal(frame, form),
    }
}

fn render_header(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let branch = app
        .repo_git
        .as_ref()
        .and_then(|g| g.branch.as_deref())
        .unwrap_or("detached");
    let head = app
        .repo_git
        .as_ref()
        .and_then(|g| g.head_sha.as_deref())
        .map(|s| &s[..s.len().min(7)])
        .unwrap_or("unborn");
    let dirty_badge = match app.repo_git.as_ref().map(|g| g.clean) {
        Some(true) => Span::styled(" CLEAN ", Style::default().fg(Color::Black).bg(Color::Green)),
        _ => Span::styled(" DIRTY ", Style::default().fg(Color::Black).bg(Color::Yellow)),
    };

    let verify_badge = if app.verifying {
        let frame_ch = SPINNER[(app.tick_count as usize) % SPINNER.len()];
        Span::styled(
            format!(" {frame_ch} VERIFYING "),
            Style::default().fg(Color::Black).bg(Color::Cyan),
        )
    } else {
        match app.verify_report.as_ref().map(|v| v.stamp_status) {
            Some(StampStatus::Clean) => Span::styled(
                " HEAD: VERIFIED ",
                Style::default().fg(Color::Black).bg(Color::Green),
            ),
            Some(StampStatus::Failed) => Span::styled(
                " HEAD: FAILED ",
                Style::default().fg(Color::White).bg(Color::Red),
            ),
            Some(StampStatus::StaleModified) => Span::styled(
                " HEAD: STALE (EDITED) ",
                Style::default().fg(Color::Black).bg(Color::Yellow),
            ),
            Some(StampStatus::StaleHeadMoved) => Span::styled(
                " HEAD: STALE (MOVED) ",
                Style::default().fg(Color::Black).bg(Color::Yellow),
            ),
            _ => Span::styled(
                " HEAD: UNVERIFIED ",
                Style::default().fg(Color::White).bg(Color::DarkGray),
            ),
        }
    };

    let doctor_badge = match app.doctor_report.as_ref() {
        Some(d) if d.ok => Span::styled(" DOCTOR: OK ", Style::default().fg(Color::Green)),
        Some(d) => Span::styled(
            format!(" DOCTOR: {}E/{}W ", d.errors.len(), d.warnings.len()),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        None => Span::styled(" DOCTOR: ? ", Style::default().fg(Color::DarkGray)),
    };

    let open_findings = app
        .stats
        .as_ref()
        .map(|s| s.open_findings)
        .unwrap_or(0);
    let total_tasks = app.tasks.len();

    let title_line = Line::from(vec![
        Span::styled(
            " ANVIL COMMAND CENTER ",
            Style::default()
                .fg(Color::Rgb(228, 77, 38))
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("│ "),
        Span::styled(format!("{branch}@{head} "), Style::default().fg(Color::Cyan)),
        dirty_badge,
        Span::raw(" "),
        verify_badge,
        Span::raw(" │ "),
        Span::raw(format!("Tasks: {total_tasks} │ Worktrees: {} │ Open Findings: {open_findings} │ ", app.worktrees.len())),
        doctor_badge,
    ]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(format!(" {} ", app.workspace_root.display()));
    let para = Paragraph::new(title_line).block(block);
    frame.render_widget(para, area);
}

fn render_tabs(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let titles: Vec<Line<'_>> = Tab::ALL
        .iter()
        .map(|t| Line::from(format!(" {} ", t.title())))
        .collect();
    let tabs = Tabs::new(titles)
        .select(app.tab as usize)
        .style(Style::default().fg(Color::Gray))
        .highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Rgb(228, 77, 38))
                .add_modifier(Modifier::BOLD),
        )
        .divider(Span::raw("│"));
    frame.render_widget(tabs, area);
}

fn render_overview(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(46), Constraint::Percentage(54)])
        .split(area);

    // Left: Tasks list
    let items: Vec<ListItem<'_>> = if app.tasks.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "No tasks yet. Press `n` to create a task.",
            Style::default().fg(Color::DarkGray),
        )))]
    } else {
        app.tasks
            .iter()
            .map(|t| {
                let status_style = match t.status {
                    TaskStatus::Open => Style::default().fg(Color::Cyan),
                    TaskStatus::InProgress => Style::default().fg(Color::Yellow),
                    TaskStatus::InReview => Style::default().fg(Color::Magenta),
                    TaskStatus::Done => Style::default().fg(Color::Green),
                    TaskStatus::Blocked => Style::default().fg(Color::Red),
                    TaskStatus::Cancelled => Style::default().fg(Color::DarkGray),
                };
                let tier_tag = match t.tier {
                    TaskTier::Quick => "Q",
                    TaskTier::Standard => "S",
                    TaskTier::Arch => "A",
                };
                let mode_tag = match t.mode {
                    TaskMode::ReadOnly => "RO",
                    TaskMode::Implement => "RW",
                };
                let verify_dot = match t.last_verify_passed {
                    Some(true) => Span::styled("✓ ", Style::default().fg(Color::Green)),
                    Some(false) => Span::styled("✗ ", Style::default().fg(Color::Red)),
                    None => Span::styled("· ", Style::default().fg(Color::DarkGray)),
                };
                let mut spans = vec![
                    verify_dot,
                    Span::styled(format!("{:<8} ", t.id), Style::default().add_modifier(Modifier::BOLD)),
                    Span::styled(format!("[{:<11}] ", t.status.as_str()), status_style),
                    Span::styled(format!("{tier_tag}/{mode_tag} "), Style::default().fg(Color::Gray)),
                ];
                if t.attention == AttentionState::NeedsHuman {
                    spans.push(Span::styled("!HUMAN ", Style::default().fg(Color::Black).bg(Color::Red)));
                } else if t.attention == AttentionState::NeedsAgent {
                    spans.push(Span::styled("!AGENT ", Style::default().fg(Color::Black).bg(Color::Cyan)));
                }
                spans.push(Span::raw(&t.title));
                ListItem::new(Line::from(spans))
            })
            .collect()
    };

    let mut list_state = ListState::default();
    if !app.tasks.is_empty() {
        list_state.select(Some(app.selected_task));
    }
    let tasks_list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Tasks (`j/k` select · `n` new · `s` status · `m` RO/RW) "),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(35, 42, 54))
                .add_modifier(Modifier::BOLD),
        );
    frame.render_stateful_widget(tasks_list, cols[0], &mut list_state);

    // Right split: Inspector + Live Event Stream
    let right_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
        .split(cols[1]);

    let detail_lines = build_task_inspector_lines(app);
    let inspector = Paragraph::new(detail_lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Task Inspector & Scale Router (`w` open wt · `v` verify) "),
        )
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));
    frame.render_widget(inspector, right_rows[0]);

    let event_items: Vec<ListItem<'_>> = if app.recent_events.is_empty() {
        vec![ListItem::new(Span::styled(
            "No events recorded in .anvil/events.jsonl yet.",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        app.recent_events
            .iter()
            .map(|ev| {
                let ts = ev.ts.format("%H:%M:%S").to_string();
                let tid = ev.task_id.as_deref().unwrap_or("-");
                ListItem::new(Line::from(vec![
                    Span::styled(format!("#{:<3} {ts} ", ev.seq), Style::default().fg(Color::DarkGray)),
                    Span::styled(format!("{:<16} ", ev.kind), Style::default().fg(Color::Cyan)),
                    Span::raw(format!("task={tid}")),
                ]))
            })
            .collect()
    };
    let events_list = List::new(event_items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Live Event Stream (.anvil/events.jsonl) "),
    );
    frame.render_widget(events_list, right_rows[1]);
}

fn build_task_inspector_lines(app: &App) -> Vec<Line<'static>> {
    let Some(t) = app.selected_task_ref() else {
        return vec![Line::from("No task selected. Press `n` to create one.")];
    };
    let route = route_task(t.tier, t.mode);
    let mut lines = vec![
        Line::from(vec![
            Span::styled("ID: ", Style::default().fg(Color::Gray)),
            Span::styled(t.id.clone(), Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(format!("   Tier: {}   Mode: {}   Status: {}", t.tier, t.mode, t.status)),
        ]),
        Line::from(format!("Title: {}", t.title)),
    ];
    if !t.description.is_empty() {
        lines.push(Line::from(format!("Scope: {}", t.description)));
    }
    lines.push(Line::from(vec![
        Span::styled("Scale Route: ", Style::default().fg(Color::Cyan)),
        Span::raw(format!(
            "ceremony_bypassed={}  spec={}  plan={}  review={}  mutations={}",
            route.ceremony_bypassed,
            route.requires_spec,
            route.requires_plan,
            route.requires_adversarial_review,
            route.allows_mutations
        )),
    ]));
    lines.push(Line::from(format!(
        "Worktree: {}   Branch: {}",
        t.worktree_path.as_deref().unwrap_or("none"),
        t.branch.as_deref().unwrap_or("none")
    )));
    lines.push(Line::from(format!(
        "Owned Paths: {}",
        if t.owned_paths.is_empty() {
            "(unrestricted)".to_string()
        } else {
            t.owned_paths.join(", ")
        }
    )));
    lines.push(Line::from(format!(
        "Metrics: rev={}  verify_runs={}  findings_opened={}  findings_resolved={}",
        t.revision, t.verify_runs, t.findings_opened, t.findings_resolved
    )));
    if t.claimed_by.is_some() || t.attention != AttentionState::None {
        lines.push(Line::from(format!(
            "Claim: {}   Attention: {} {}",
            t.claimed_by.as_deref().unwrap_or("unclaimed"),
            t.attention,
            t.attention_msg.as_deref().unwrap_or("")
        )));
    }
    if let Some(ref note) = t.handoff_note {
        lines.push(Line::from(format!("Handoff: {note}")));
    }
    if let Some(ref sha) = t.closed_sha {
        lines.push(Line::from(format!(
            "Closed: {} ({})",
            sha.chars().take(7).collect::<String>(),
            t.close_evidence.as_deref().unwrap_or("-")
        )));
    }
    if !t.acceptance_criteria.is_empty() {
        lines.push(Line::from(Span::styled(
            "Acceptance Criteria:",
            Style::default().fg(Color::Yellow),
        )));
        for c in &t.acceptance_criteria {
            lines.push(Line::from(format!("  • {c}")));
        }
    }
    lines
}

fn render_worktrees(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
        .split(area);

    let wt_items: Vec<ListItem<'_>> = if app.worktrees.is_empty() {
        vec![ListItem::new(Span::styled(
            "No active worktrees. Select a task in Overview and press `w`.",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        app.worktrees
            .iter()
            .map(|row| {
                let dirty_count = row
                    .status
                    .as_ref()
                    .map(|s| s.dirty_paths().len())
                    .unwrap_or(0);
                let badge = if row.lease_violation.is_some() {
                    Span::styled(" LEASE VIOLATION ", Style::default().fg(Color::White).bg(Color::Red))
                } else if dirty_count > 0 {
                    Span::styled(format!(" {dirty_count} dirty "), Style::default().fg(Color::Yellow))
                } else {
                    Span::styled(" clean ", Style::default().fg(Color::Green))
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{:<10} ", row.lease.task_id),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{:<18} ", row.lease.branch), Style::default().fg(Color::Cyan)),
                    badge,
                ]))
            })
            .collect()
    };

    let mut state = ListState::default();
    if !app.worktrees.is_empty() {
        state.select(Some(app.selected_worktree));
    }
    let list = List::new(wt_items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Active Worktrees & Path Leases (`X` close · `o` override token) "),
        )
        .highlight_style(Style::default().bg(Color::Rgb(35, 42, 54)));
    frame.render_stateful_widget(list, cols[0], &mut state);

    let mut lines = Vec::new();
    if let Some(row) = app.selected_worktree_ref() {
        lines.push(Line::from(format!("Task ID: {}", row.lease.task_id)));
        lines.push(Line::from(format!("Path: {}", row.lease.worktree_path.display())));
        lines.push(Line::from(format!("Branch: {}", row.lease.branch)));
        lines.push(Line::from(format!(
            "Owned Paths: {}",
            if row.lease.owned_paths.is_empty() {
                "(none)".to_string()
            } else {
                row.lease.owned_paths.join(", ")
            }
        )));
        if let Some(ref viol) = row.lease_violation {
            lines.push(Line::from(Span::styled(
                format!("ALERT: {viol}"),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )));
        }
        if let Some(ref snap) = row.status {
            let dirty = snap.dirty_paths();
            lines.push(Line::from(format!(
                "Dirty files ({}): {}",
                dirty.len(),
                if dirty.is_empty() {
                    "clean".to_string()
                } else {
                    dirty.join(", ")
                }
            )));
        }
    } else {
        lines.push(Line::from("No worktree selected."));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Main Repo Git Guard Status:",
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )));
    if let Some(ref g) = app.repo_git {
        lines.push(Line::from(format!(
            "Branch: {}   Staged: {}   Modified: {}   Untracked: {}   Conflicted: {}",
            g.branch.as_deref().unwrap_or("detached"),
            g.staged.len(),
            g.modified.len(),
            g.untracked.len(),
            g.conflicted.len()
        )));
    }
    match &app.active_override {
        Some(tok) => {
            let rem = tok.remaining_secs();
            lines.push(Line::from(Span::styled(
                format!("Active Git Override Token: {} ({rem}s remaining)", tok.token),
                Style::default().fg(Color::Yellow),
            )));
        }
        None => {
            lines.push(Line::from(
                "Git Override Token: none (destructive git ops blocked; press `o` to issue 120s token)",
            ));
        }
    }

    let detail = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(" Lease & Git Guard Inspector "))
        .wrap(Wrap { trim: false });
    frame.render_widget(detail, cols[1]);
}

fn render_verify(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(46), Constraint::Percentage(54)])
        .split(area);

    let mut left_lines = Vec::new();
    let mut right_lines = Vec::new();

    if let Some(ref v) = app.verify_report {
        left_lines.push(Line::from(format!("Scope: {}", v.checks.scope)));
        left_lines.push(Line::from(format!("Target Root: {}", v.target_root)));
        left_lines.push(Line::from(format!("HEAD SHA: {}", v.head_sha)));
        left_lines.push(Line::from(format!(
            "Stamped HEAD: {}",
            v.stamped_head.as_deref().unwrap_or("NONE (refused/stale)")
        )));
        left_lines.push(Line::from(format!("Tree blake3: {}", &v.tree_blake3[..v.tree_blake3.len().min(20)])));
        left_lines.push(Line::from(""));
        left_lines.push(status_bool_line("cargo check", v.checks.check_ok));
        left_lines.push(status_bool_line("cargo clippy -- -D warnings", v.checks.clippy_ok));
        left_lines.push(status_bool_line("cargo test", v.checks.test_ok));
        left_lines.push(status_bool_line("AST anti-tautology lint", v.checks.anti_tautology_ok));
        left_lines.push(Line::from(format!(
            "Tests: {} passed, {} failed, {} ignored",
            v.checks.tests_passed, v.checks.tests_failed, v.checks.tests_ignored
        )));
        if let Some(ref blocker) = v.blocker {
            left_lines.push(Line::from(""));
            left_lines.push(Line::from(Span::styled(
                format!("BLOCKER [{}]:", blocker.condition),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )));
            left_lines.push(Line::from(format!("  Evidence: {}", blocker.evidence)));
            left_lines.push(Line::from(format!("  Action: {}", blocker.action_needed)));
        }

        right_lines.push(Line::from(Span::styled(
            "Verified Facts:",
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        )));
        for f in &v.verified_facts {
            right_lines.push(Line::from(format!("  • {f}")));
        }
        if !v.inferences.is_empty() {
            right_lines.push(Line::from(Span::styled(
                "Inferences:",
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )));
            for inf in &v.inferences {
                right_lines.push(Line::from(format!("  • {inf}")));
            }
        }
        if !v.unverified_assumptions.is_empty() {
            right_lines.push(Line::from(Span::styled(
                "Unverified Assumptions:",
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            )));
            for ua in &v.unverified_assumptions {
                right_lines.push(Line::from(format!("  • {ua}")));
            }
        }
        if !v.checks.lint_violations.is_empty() {
            right_lines.push(Line::from(Span::styled(
                "AST Anti-Tautology Violations:",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )));
            for lv in &v.checks.lint_violations {
                right_lines.push(Line::from(format!(
                    "  • {}:{} `{}` — {}",
                    lv.file, lv.line, lv.test_name, lv.detail
                )));
            }
        }
        if !v.checks.diagnostics.is_empty() {
            right_lines.push(Line::from(Span::styled(
                "Deduplicated Diagnostics:",
                Style::default().fg(Color::Red),
            )));
            for d in &v.checks.diagnostics {
                right_lines.push(Line::from(format!("  {d}")));
            }
        }
    } else {
        left_lines.push(Line::from("No verification report available. Press `v` to run."));
    }

    let left = Paragraph::new(left_lines)
        .block(Block::default().borders(Borders::ALL).title(" HEAD-Stamped Reality Gate (`v` run verify) "))
        .wrap(Wrap { trim: false });
    let right = Paragraph::new(right_lines)
        .block(Block::default().borders(Borders::ALL).title(" Epistemic Output & Diagnostics (`j/k` scroll) "))
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));

    frame.render_widget(left, cols[0]);
    frame.render_widget(right, cols[1]);
}

fn status_bool_line(label: &str, ok: bool) -> Line<'static> {
    let badge = if ok {
        Span::styled("PASS", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))
    } else {
        Span::styled("FAIL", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD))
    };
    Line::from(vec![badge, Span::raw(format!("  {label}"))])
}

fn render_findings(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
        .split(area);

    let items: Vec<ListItem<'_>> = if app.findings.is_empty() {
        vec![ListItem::new(Span::styled(
            "Zero findings matching current filter.",
            Style::default().fg(Color::Green),
        ))]
    } else {
        app.findings
            .iter()
            .map(|f| {
                let sev_style = match f.severity {
                    FindingSeverity::Critical | FindingSeverity::High => Style::default().fg(Color::Red),
                    FindingSeverity::Medium => Style::default().fg(Color::Yellow),
                    FindingSeverity::Low | FindingSeverity::Info => Style::default().fg(Color::Cyan),
                };
                let st_label = match f.status {
                    FindingStatus::Open => "OPEN",
                    FindingStatus::Resolved => "DONE",
                    FindingStatus::WontFix => "SKIP",
                };
                let loc = match f.line {
                    Some(l) => format!("{}:{l}", f.file),
                    None => f.file.clone(),
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{:<6} ", f.id), Style::default().add_modifier(Modifier::BOLD)),
                    Span::styled(format!("{:<8} ", f.severity.as_str()), sev_style),
                    Span::raw(format!("[{st_label}] {loc}")),
                ]))
            })
            .collect()
    };

    let mut state = ListState::default();
    if !app.findings.is_empty() {
        state.select(Some(app.selected_finding));
    }
    let filter_label = if app.findings_open_only { "open-only" } else { "all" };
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(format!(
            " Adversarial Findings [{filter_label}] (`f` filter · `x` resolve · `W` wont-fix) "
        )))
        .highlight_style(Style::default().bg(Color::Rgb(35, 42, 54)));
    frame.render_stateful_widget(list, cols[0], &mut state);

    let detail_lines = if let Some(f) = app.selected_finding_ref() {
        let mut lines = vec![
            Line::from(format!("ID: {}   Severity: {}   Status: {}", f.id, f.severity, f.status)),
            Line::from(format!("Task: {}", f.task_id.as_deref().unwrap_or("-"))),
            Line::from(format!("Reviewer Model: {}", f.reviewer_model.as_deref().unwrap_or("-"))),
            Line::from(format!(
                "Location: {}{}",
                f.file,
                f.line.map(|l| format!(":{l}")).unwrap_or_default()
            )),
            Line::from(""),
            Line::from(Span::styled("Mechanism:", Style::default().fg(Color::Yellow))),
            Line::from(f.mechanism.clone()),
        ];
        if let Some(ref cmd) = f.repro_cmd {
            lines.push(Line::from(""));
            lines.push(Line::from(format!("Repro: {cmd}")));
        }
        if let Some(ref sha) = f.resolved_sha {
            lines.push(Line::from(format!("Resolved SHA: {sha}")));
        }
        if let Some(ref note) = f.resolution_note {
            lines.push(Line::from(format!("Resolution Note: {note}")));
        }
        lines
    } else {
        vec![Line::from("No finding selected.")]
    };

    let detail = Paragraph::new(detail_lines)
        .block(Block::default().borders(Borders::ALL).title(" Finding Detail "))
        .wrap(Wrap { trim: false });
    frame.render_widget(detail, cols[1]);
}

fn render_doctor_pr(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
        .split(area);

    let mut doc_lines = Vec::new();
    if let Some(ref d) = app.doctor_report {
        doc_lines.push(Line::from(vec![
            Span::raw("Status: "),
            if d.ok {
                Span::styled("HEALTHY", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))
            } else {
                Span::styled("ISSUES FOUND", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD))
            },
            Span::raw(format!("   Checks Passed: {}", d.checks_passed)),
        ]));
        doc_lines.push(Line::from(""));
        for err in &d.errors {
            doc_lines.push(Line::from(Span::styled(
                format!("[ERROR] {} ({}): {}", err.check, err.path, err.message),
                Style::default().fg(Color::Red),
            )));
        }
        for warn in &d.warnings {
            doc_lines.push(Line::from(Span::styled(
                format!("[WARN]  {} ({}): {}", warn.check, warn.path, warn.message),
                Style::default().fg(Color::Yellow),
            )));
        }
        if d.errors.is_empty() && d.warnings.is_empty() {
            doc_lines.push(Line::from(
                "All Antigravity rules, skills, symlinks, and mcp_config.json checks pass with 0 errors and 0 warnings.",
            ));
        }
    }

    let pr_text = app
        .pr_preview
        .as_ref()
        .map(|p| p.markdown.clone())
        .unwrap_or_else(|| "PR bundle unavailable (no git commits yet).".to_string());

    let left = Paragraph::new(doc_lines)
        .block(Block::default().borders(Borders::ALL).title(" Repo Hygiene Doctor (`anvil doctor`) "))
        .wrap(Wrap { trim: false });
    let right = Paragraph::new(pr_text)
        .block(Block::default().borders(Borders::ALL).title(" Transcript-Free PR Bundle (`j/k` scroll) "))
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));

    frame.render_widget(left, cols[0]);
    frame.render_widget(right, cols[1]);
}

fn render_footer(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let style = if app.banner_is_error {
        Style::default().fg(Color::Red)
    } else {
        Style::default().fg(Color::Green)
    };
    let text = vec![
        Line::from(Span::styled(&app.banner_message, style)),
        Line::from(Span::styled(
            "Keys: [1-5/Tab] Switch View  [j/k] Navigate  [n] New Task  [s] Status  [m] RO/RW  [w/X] Worktree  [v] Verify  [x] Resolve  [o] Override  [r] Refresh  [?] Help  [q] Quit",
            Style::default().fg(Color::DarkGray),
        )),
    ];
    let block = Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::DarkGray));
    let para = Paragraph::new(text).block(block);
    frame.render_widget(para, area);
}

fn render_help_modal(frame: &mut Frame<'_>) {
    let area = centered_rect(68, 70, frame.area());
    frame.render_widget(Clear, area);
    let lines = vec![
        Line::from(Span::styled("Anvil Command Center Keybindings", Style::default().add_modifier(Modifier::BOLD))),
        Line::from(""),
        Line::from("  1..5 / Tab / BackTab   Switch cockpit tabs"),
        Line::from("  j / k / ↑ / ↓          Navigate tasks, worktrees, findings, or scroll details"),
        Line::from("  n                      Open New Task modal"),
        Line::from("  s                      Cycle selected task status (open -> in_progress -> in_review -> done)"),
        Line::from("  m                      Toggle selected task mode (implement <-> read_only)"),
        Line::from("  w / X                  Open worktree for selected task / Close selected worktree"),
        Line::from("  v                      Run HEAD-stamped verify_run asynchronously"),
        Line::from("  f / x / W              Filter findings / Resolve with HEAD SHA / Mark wont_fix"),
        Line::from("  o                      Issue 120s ANVIL_GIT_OVERRIDE_TOKEN"),
        Line::from("  r                      Force refresh all SQLite, Git, and Doctor state"),
        Line::from("  Esc / ? / q            Close modal / Quit"),
    ];
    let modal = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(" Help (`Esc` to close) "))
        .wrap(Wrap { trim: false });
    frame.render_widget(modal, area);
}

fn render_confirm_close_modal(frame: &mut Frame<'_>, task_id: &str) {
    let area = centered_rect(54, 24, frame.area());
    frame.render_widget(Clear, area);
    let lines = vec![
        Line::from(format!("Close and prune worktree for task `{task_id}`?")),
        Line::from(""),
        Line::from("Press `y` to confirm or `n`/`Esc` to cancel."),
    ];
    let modal = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow))
                .title(" Confirm Close Worktree "),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(modal, area);
}

fn render_new_task_modal(frame: &mut Frame<'_>, form: &super::app::NewTaskForm) {
    let area = centered_rect(64, 48, frame.area());
    frame.render_widget(Clear, area);
    let marker = |target: FormField| if form.field == target { "▶ " } else { "  " };
    let lines = vec![
        Line::from("Tab between fields · Left/Right cycles Tier/Mode · Enter submits · Esc cancels"),
        Line::from(""),
        Line::from(format!("{}Title: {}", marker(FormField::Title), form.title)),
        Line::from(format!("{}Tier:  <{}>", marker(FormField::Tier), form.tier_label())),
        Line::from(format!("{}Mode:  <{}>", marker(FormField::Mode), form.mode_label())),
        Line::from(format!(
            "{}Owned Paths (comma-sep): {}",
            marker(FormField::OwnedPaths),
            form.owned_paths
        )),
    ];
    let modal = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan))
                .title(" Create New Task "),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(modal, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}
