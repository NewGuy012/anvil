use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, List, ListItem, ListState, Paragraph, Wrap},
};

use super::app::{task_mode_label, task_tier_label};
use super::modals::{
    AddLearningForm, ClaimTaskForm, CtxPackForm, EditTaskForm, ModalState, NewTaskForm,
    OpenFindingForm, PromptPreviewModal, RefineForm, RunReviewForm, VerifyOptionsForm,
};
use super::toggles::{HooksState, TogglesState};
use super::ui::{
    ACCENT, INFO_FG, OK_FG, SURFACE, TEXT_MUTED, TEXT_SOFT, WARN_FG, action_hints_line, card_block,
    centered_rect, styled_line,
};

pub(super) fn render_active_modal(frame: &mut Frame<'_>, modal: &ModalState) {
    match modal {
        ModalState::None => {}
        ModalState::Help => render_help_modal(frame),
        ModalState::ConfirmCloseWorktree { task_id } => render_confirm_close_modal(frame, task_id),
        ModalState::ConfirmPrune { items } => render_confirm_prune_modal(frame, items),
        ModalState::NewTask(form) => render_new_task_modal(frame, form),
        ModalState::EditTask(form) => render_edit_task_modal(frame, form),
        ModalState::ClaimTask(form) => render_claim_task_modal(frame, form),
        ModalState::CtxPack(form) => render_ctx_pack_modal(frame, form),
        ModalState::VerifyOptions(form) => render_verify_options_modal(frame, form),
        ModalState::RunReview(form) => render_run_review_modal(frame, form),
        ModalState::Refine(form) => render_refine_modal(frame, form),
        ModalState::OpenFinding(form) => render_open_finding_modal(frame, form),
        ModalState::AddLearning(form) => render_add_learning_modal(frame, form),
        ModalState::Hooks(state) => render_hooks_modal(frame, state),
        ModalState::Toggles(state) => render_toggles_modal(frame, state),
        ModalState::PromptPreview(prev) => render_prompt_preview_modal(frame, prev),
        ModalState::FindingComment { finding_id, body } => render_text_input_modal(
            frame,
            "Add Comment",
            &format!("Comment on {finding_id} (Enter sends · Esc cancels)"),
            body,
        ),
        ModalState::RequestChanges { task_id, note } => render_text_input_modal(
            frame,
            "Request Changes",
            &format!("Tell the AI what to change for {task_id} (Enter sends · Esc cancels)"),
            note,
        ),
    }
}

pub(super) fn render_modal_box(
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

fn field_line(active: usize, idx: usize, label: &str, value: impl Into<String>) -> Line<'static> {
    let is_active = active == idx;
    let marker = if is_active { "▸ " } else { "  " };
    let val_style = if is_active {
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(TEXT_SOFT)
    };
    Line::from(vec![
        Span::styled(
            marker,
            Style::default().fg(if is_active { ACCENT } else { TEXT_MUTED }),
        ),
        Span::styled(format!("{label:<16}"), Style::default().fg(TEXT_MUTED)),
        Span::styled(value.into(), val_style),
    ])
}

fn form_hint_line() -> Line<'static> {
    styled_line(
        "Tab/↑↓ field · ←/→/Space option · Enter run/save · Esc cancel",
        TEXT_MUTED,
    )
}

fn render_help_modal(frame: &mut Frame<'_>) {
    let lines = vec![
        Line::from(Span::styled(
            "Workflow: [n] Task → [w] Workspace → [v] Checks → [g] Review → [A] Approve",
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        section("Global"),
        Line::from("  1..5 / Tab       Switch tabs (J / K fast-scroll details)"),
        Line::from("  j / k / ↑ / ↓    Select item or scroll details"),
        Line::from("  T / r / ? / q    Feature toggles / Refresh / Help / Quit"),
        Line::from("  A / R / v / I    Approve / Request changes / Run checks / Init repo"),
        Line::from(""),
        section("Tab 1 (Tasks) & Tab 2 (Workspaces)"),
        Line::from("  n / e / y / p    New task / Edit task / Claim|Sweep / AST ctx pack"),
        Line::from("  s / m / w / X    Status / Read-only / Open workspace / Remove workspace"),
        Line::from("  o / P / h        Unlock Git (2m) / Prune stale / Git hooks manager"),
        Line::from(""),
        section("Tab 3 (Checks) & Tab 5 (Ship & PR)"),
        Line::from("  p / O / H        [Tab 3] Profile / Options / Cycle stop_hook mode"),
        Line::from("  g / p / e        [Tab 5] Toggle --garden / PR walkthrough / Export PR"),
        Line::from(""),
        section("Tab 4 (Review, Findings, Insights & Learnings)"),
        Line::from("  g / F / N        Run|Pack code review / Refine loop / Open finding"),
        Line::from("  a / x / W / c    Apply fix / Mark fixed / Ignore / Add comment"),
        Line::from("  l / C / f / t    Mute rule / Clean up fixed / Open|All / Task|All"),
        Line::from("  L / i            Toggle Walkthrough summary / Insights & Learnings"),
        Line::from("  a / d (Insights) Add learning rule / Remove selected learning"),
    ];
    render_modal_box(
        frame,
        82,
        84,
        "Shortcuts & Workflow (Esc to close)",
        INFO_FG,
        lines,
    );
}

fn section(title: &str) -> Line<'static> {
    Line::from(Span::styled(
        title.to_string(),
        Style::default().fg(INFO_FG).add_modifier(Modifier::BOLD),
    ))
}

fn render_confirm_close_modal(frame: &mut Frame<'_>, task_id: &str) {
    let lines = vec![
        Line::from(format!("Remove isolated workspace for `{task_id}`?")),
        styled_line("Main repo files stay untouched.", TEXT_MUTED),
        Line::from(""),
        action_hints_line(&[("y", "Remove"), ("n / Esc", "Cancel")]),
    ];
    render_modal_box(frame, 56, 28, "Remove Workspace?", WARN_FG, lines);
}

fn render_confirm_prune_modal(frame: &mut Frame<'_>, items: &[String]) {
    let mut lines = vec![
        Line::from(format!(
            "Prune {} stale worktree/lease item(s)?",
            items.len()
        )),
        Line::from(""),
    ];
    for item in items.iter().take(6) {
        lines.push(styled_line(format!("  • {item}"), TEXT_SOFT));
    }
    if items.len() > 6 {
        lines.push(styled_line(
            format!("  … and {} more", items.len() - 6),
            TEXT_MUTED,
        ));
    }
    lines.push(Line::from(""));
    lines.push(action_hints_line(&[
        ("y / Enter", "Prune"),
        ("n / Esc", "Cancel"),
    ]));
    render_modal_box(frame, 64, 44, "Prune Stale Workspaces?", WARN_FG, lines);
}

fn render_new_task_modal(frame: &mut Frame<'_>, form: &NewTaskForm) {
    let lines = vec![
        form_hint_line(),
        Line::from(""),
        field_line(form.active, 0, "Title", &form.title),
        field_line(
            form.active,
            1,
            "Size / Risk",
            format!("<{}>", form.tier_label()),
        ),
        field_line(
            form.active,
            2,
            "Edit Access",
            format!("<{}>", form.mode_label()),
        ),
        field_line(form.active, 3, "Allowed Files", &form.owned_paths),
        styled_line(
            "  Optional comma-separated paths, e.g. src/**, tests/** (blank = any file)",
            TEXT_MUTED,
        ),
    ];
    render_modal_box(frame, 72, 46, "Create New Task", INFO_FG, lines);
}

fn render_edit_task_modal(frame: &mut Frame<'_>, form: &EditTaskForm) {
    let lines = vec![
        form_hint_line(),
        Line::from(""),
        field_line(form.active, 0, "Title", &form.title),
        field_line(
            form.active,
            1,
            "Size / Risk",
            format!("<{}>", task_tier_label(form.selected_tier())),
        ),
        field_line(
            form.active,
            2,
            "Edit Access",
            format!("<{}>", task_mode_label(form.selected_mode())),
        ),
        field_line(form.active, 3, "Allowed Files", &form.owned_paths),
    ];
    render_modal_box(
        frame,
        72,
        46,
        &format!("Edit Task: {}", form.task_id),
        INFO_FG,
        lines,
    );
}

fn render_claim_task_modal(frame: &mut Frame<'_>, form: &ClaimTaskForm) {
    let mode_label = if form.sweep_only || form.task_id.is_none() {
        "Sweep all expired claims"
    } else {
        "Claim selected task"
    };
    let title = match form.task_id.as_deref() {
        Some(tid) => format!("Claim / Sweep Claims ({tid})"),
        None => "Sweep Expired Claims".to_string(),
    };
    let lines = vec![
        form_hint_line(),
        Line::from(""),
        field_line(form.active, 0, "Action", format!("<{mode_label}>")),
        field_line(form.active, 1, "Actor", &form.actor),
        field_line(
            form.active,
            2,
            "Lease TTL",
            format!("<{}s>", form.ttl_secs()),
        ),
    ];
    render_modal_box(frame, 66, 40, &title, INFO_FG, lines);
}

fn render_ctx_pack_modal(frame: &mut Frame<'_>, form: &CtxPackForm) {
    let lines = vec![
        form_hint_line(),
        Line::from(""),
        field_line(
            form.active,
            0,
            "Scope Source",
            format!("<{}>", form.scope_label()),
        ),
        field_line(form.active, 1, "Custom Globs", &form.custom_scope),
        field_line(
            form.active,
            2,
            "Include Private",
            format!("<{}>", if form.include_private { "Yes" } else { "No" }),
        ),
        Line::from(""),
        styled_line(
            "  Packs Rust AST signatures and saves XML to .anvil/ctx-pack-latest.xml",
            TEXT_MUTED,
        ),
    ];
    render_modal_box(
        frame,
        74,
        44,
        "Preview AST Context (ctx pack)",
        INFO_FG,
        lines,
    );
}

fn render_verify_options_modal(frame: &mut Frame<'_>, form: &VerifyOptionsForm) {
    let yes_no = |b: bool| if b { "<ON>" } else { "<OFF>" };
    let lines = vec![
        form_hint_line(),
        Line::from(""),
        field_line(form.active, 0, "Profile", format!("<{}>", form.profile)),
        field_line(
            form.active,
            1,
            "Language",
            format!("<{}>", form.lang_label()),
        ),
        field_line(
            form.active,
            2,
            "Scan All Tests",
            yes_no(form.scan_all_tests),
        ),
        field_line(
            form.active,
            3,
            "Scan All Policy",
            yes_no(form.scan_all_policy),
        ),
        field_line(
            form.active,
            4,
            "Update Baselines",
            yes_no(form.update_baselines),
        ),
        field_line(
            form.active,
            5,
            "Package Filter",
            if form.package.is_empty() {
                "(all)".to_string()
            } else {
                form.package.clone()
            },
        ),
    ];
    render_modal_box(
        frame,
        68,
        52,
        "Verify Options (Enter runs checks)",
        INFO_FG,
        lines,
    );
}

fn render_run_review_modal(frame: &mut Frame<'_>, form: &RunReviewForm) {
    let scope = if form.include_workdir {
        "<Include working tree (--workdir)>"
    } else {
        "<HEAD commit only>"
    };
    let lines = vec![
        form_hint_line(),
        Line::from(""),
        field_line(
            form.active,
            0,
            "Runner",
            format!("<{}>", form.runner().label()),
        ),
        field_line(form.active, 1, "Diff Scope", scope),
        field_line(
            form.active,
            2,
            "Review Type",
            format!("<{}>", form.review_type()),
        ),
        Line::from(""),
        styled_line(
            "  Queue + Pack saves .anvil/review-pack-latest.md for Antigravity /code-review.",
            TEXT_MUTED,
        ),
    ];
    render_modal_box(frame, 74, 44, "Run or Pack Code Review", INFO_FG, lines);
}

fn render_refine_modal(frame: &mut Frame<'_>, form: &RefineForm) {
    let lines = vec![
        form_hint_line(),
        Line::from(""),
        field_line(
            form.active,
            0,
            "Max Iterations",
            format!("<{}>", form.max_iters),
        ),
        field_line(
            form.active,
            1,
            "Reviewer",
            format!("<{}>", form.backend_label()),
        ),
        field_line(form.active, 2, "Fixer Command", &form.fixer_cmd),
        styled_line(
            "  Example: claude -p --dangerously-skip-permissions (reads prompt via stdin)",
            TEXT_MUTED,
        ),
    ];
    render_modal_box(
        frame,
        74,
        44,
        &format!("Run Refine Loop ({})", form.task_id),
        INFO_FG,
        lines,
    );
}

fn render_open_finding_modal(frame: &mut Frame<'_>, form: &OpenFindingForm) {
    let lines = vec![
        form_hint_line(),
        Line::from(""),
        field_line(form.active, 0, "Severity", format!("<{}>", form.severity())),
        field_line(form.active, 1, "Category", format!("<{}>", form.category())),
        field_line(form.active, 2, "File", &form.file),
        field_line(form.active, 3, "Line (opt)", &form.line),
        field_line(form.active, 4, "Title (opt)", &form.title),
        field_line(form.active, 5, "Mechanism", &form.mechanism),
        field_line(form.active, 6, "Patch (opt)", &form.patch),
    ];
    render_modal_box(frame, 74, 56, "Open Finding Manually", INFO_FG, lines);
}

fn render_add_learning_modal(frame: &mut Frame<'_>, form: &AddLearningForm) {
    let lines = vec![
        form_hint_line(),
        Line::from(""),
        field_line(form.active, 0, "Path Glob", &form.path_glob),
        field_line(form.active, 1, "Pattern", &form.pattern),
        field_line(form.active, 2, "Rationale", &form.rationale),
    ];
    render_modal_box(frame, 72, 42, "Add Reviewer Learning Rule", INFO_FG, lines);
}

fn render_hooks_modal(frame: &mut Frame<'_>, state: &HooksState) {
    let area = centered_rect(66, 38, frame.area());
    frame.render_widget(Clear, area);
    let block = card_block("Git Hooks Manager (.git/hooks/)", INFO_FG);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .split(inner);

    frame.render_widget(
        Paragraph::new(styled_line(
            "Up/Down select · Space/Enter toggle · Esc close (preserves user scripts)",
            TEXT_MUTED,
        )),
        rows[0],
    );

    let hook_row = |label: &str, on: bool| {
        let (badge, color) = if on {
            ("INSTALLED", OK_FG)
        } else {
            ("OFF", TEXT_MUTED)
        };
        ListItem::new(Line::from(vec![
            Span::styled(format!("{label:<38}"), Style::default().fg(Color::White)),
            Span::styled(
                badge,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
        ]))
    };

    let items = vec![
        hook_row(
            "pre-commit + post-commit (lease + log)",
            state.status.core_installed(),
        ),
        hook_row("pre-push (HEAD verification gate)", state.status.pre_push),
    ];
    let mut ls = ListState::default();
    ls.select(Some(state.selected));
    let list = List::new(items)
        .highlight_symbol("▸ ")
        .highlight_style(Style::default().bg(SURFACE).add_modifier(Modifier::BOLD));
    frame.render_stateful_widget(list, rows[1], &mut ls);

    frame.render_widget(
        Paragraph::new(action_hints_line(&[
            ("Space/Enter", "Toggle"),
            ("Esc", "Close"),
        ])),
        rows[2],
    );
}

fn render_toggles_modal(frame: &mut Frame<'_>, state: &TogglesState) {
    let area = centered_rect(86, 82, frame.area());
    frame.render_widget(Clear, area);
    let block = card_block("Automation & Inactive Feature Toggles", INFO_FG);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .split(inner);

    frame.render_widget(
        Paragraph::new(styled_line(
            "j/k navigate · Space/Enter toggle/cycle · Esc close",
            TEXT_MUTED,
        )),
        rows[0],
    );

    let items: Vec<ListItem<'_>> = state
        .rows
        .iter()
        .map(|r| {
            let val_fg = if r.enabled_style { OK_FG } else { WARN_FG };
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{:<42}", r.label),
                    Style::default().fg(Color::White),
                ),
                Span::styled(format!("{:<24}", r.source), Style::default().fg(TEXT_MUTED)),
                Span::styled(
                    r.value.clone(),
                    Style::default().fg(val_fg).add_modifier(Modifier::BOLD),
                ),
            ]))
        })
        .collect();

    let mut ls = ListState::default();
    if !state.rows.is_empty() {
        ls.select(Some(state.selected));
    }
    let list = List::new(items)
        .highlight_symbol("▸ ")
        .highlight_style(Style::default().bg(SURFACE).add_modifier(Modifier::BOLD));
    frame.render_stateful_widget(list, rows[1], &mut ls);

    frame.render_widget(
        Paragraph::new(action_hints_line(&[
            ("j/k", "Select"),
            ("Space/Enter", "Toggle"),
            ("Esc", "Close"),
        ])),
        rows[2],
    );
}

fn render_prompt_preview_modal(frame: &mut Frame<'_>, prev: &PromptPreviewModal) {
    let area = centered_rect(86, 84, frame.area());
    frame.render_widget(Clear, area);
    let block = card_block(&prev.title, INFO_FG);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .split(inner);

    frame.render_widget(Paragraph::new(styled_line(&prev.subtitle, OK_FG)), rows[0]);
    let body_lines: Vec<Line<'static>> = prev
        .content
        .lines()
        .map(|l| styled_line(l, TEXT_SOFT))
        .collect();
    frame.render_widget(
        Paragraph::new(body_lines)
            .wrap(Wrap { trim: false })
            .scroll((prev.scroll, 0)),
        rows[1],
    );
    frame.render_widget(
        Paragraph::new(action_hints_line(&[
            ("j/k", "Scroll"),
            ("y", "Copy"),
            ("Esc/Enter", "Close"),
        ])),
        rows[2],
    );
}

fn render_text_input_modal(frame: &mut Frame<'_>, title: &str, prompt: &str, value: &str) {
    let lines = vec![
        styled_line(prompt, TEXT_SOFT),
        Line::from(""),
        Line::from(vec![
            Span::styled("▸ ", Style::default().fg(ACCENT)),
            Span::styled(value.to_string(), Style::default().fg(Color::White)),
        ]),
    ];
    render_modal_box(frame, 64, 28, title, INFO_FG, lines);
}
