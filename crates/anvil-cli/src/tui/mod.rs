pub mod app;
pub mod modals;
pub mod toggles;
pub mod ui;
pub mod ui_modals;

use std::path::Path;
use std::time::Duration;

use anvil_intent::FindingStatus;
use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use self::app::{App, ReviewTabView, Tab, scroll_by};
use self::modals::{FormFieldKind, InteractiveForm, ModalState, NewTaskForm};

/// Launches the interactive `anvil ui` central human supervision command center.
pub fn run_tui(workspace_root: &Path) -> Result<()> {
    let mut app = App::new(workspace_root.to_path_buf())?;
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let mut last_refresh = std::time::Instant::now();
    while !app.should_quit {
        app.poll_background();
        if last_refresh.elapsed() >= Duration::from_secs(2) {
            let _ = app.refresh_fast();
            last_refresh = std::time::Instant::now();
        }

        terminal.draw(|frame| ui::render(frame, app))?;

        if event::poll(Duration::from_millis(120))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            handle_key_event(app, key);
        }
    }
    Ok(())
}

/// Processes a single key press against `App` state (also invoked directly by tests).
pub fn handle_key_event(app: &mut App, key: KeyEvent) {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.should_quit = true;
        return;
    }

    if !matches!(app.modal, ModalState::None) {
        handle_modal_key_event(app, key);
        return;
    }

    match key.code {
        KeyCode::Char('q') => app.should_quit = true,
        KeyCode::Char('?') => app.modal = ModalState::Help,
        KeyCode::Char('T') => app.open_toggles_modal(),
        KeyCode::Char('1') => switch_tab(app, Tab::Overview),
        KeyCode::Char('2') => switch_tab(app, Tab::Worktrees),
        KeyCode::Char('3') => switch_tab(app, Tab::Verify),
        KeyCode::Char('4') => switch_tab(app, Tab::Findings),
        KeyCode::Char('5') => switch_tab(app, Tab::DoctorPr),
        KeyCode::Tab => switch_tab(app, app.tab.next()),
        KeyCode::BackTab => switch_tab(app, app.tab.prev()),
        KeyCode::Char('j') | KeyCode::Down => app.move_selection(1),
        KeyCode::Char('k') | KeyCode::Up => app.move_selection(-1),
        KeyCode::PageDown | KeyCode::Char('J') => scroll_by(&mut app.detail_scroll, 5),
        KeyCode::PageUp | KeyCode::Char('K') => scroll_by(&mut app.detail_scroll, -5),
        KeyCode::Char('r') => {
            if let Err(e) = app.refresh() {
                app.set_error(format!("Refresh failed: {e}"));
            } else {
                if app.doctor_garden {
                    app.refresh_doctor_async();
                }
                app.set_info("Refreshed workspace state.");
            }
        }
        KeyCode::Char('A') => app.approve_selected_task(),
        KeyCode::Char('R') => app.open_request_changes_modal(),
        KeyCode::Char('v') => app.trigger_verify_async(),
        KeyCode::Char('w') => app.open_worktree_for_selected_task(),
        KeyCode::Char('X') => app.prompt_close_selected_worktree(),
        KeyCode::Char('I') => app.init_workspace_in_tui(),
        _ => handle_tab_key_event(app, key.code),
    }
}

fn handle_tab_key_event(app: &mut App, code: KeyCode) {
    match app.tab {
        Tab::Overview => match code {
            KeyCode::Char('n') => app.modal = ModalState::NewTask(NewTaskForm::default()),
            KeyCode::Char('e') => app.open_edit_task_modal(),
            KeyCode::Char('y') => app.open_claim_task_modal(),
            KeyCode::Char('p') => app.open_ctx_pack_modal(),
            KeyCode::Char('s') => app.cycle_selected_task_status(),
            KeyCode::Char('m') => app.toggle_selected_task_mode(),
            _ => {}
        },
        Tab::Worktrees => match code {
            KeyCode::Char('o') => app.issue_git_override(),
            KeyCode::Char('P') => app.prompt_prune_worktrees(),
            KeyCode::Char('h') => app.open_hooks_modal(),
            _ => {}
        },
        Tab::Verify => match code {
            KeyCode::Char('p') => app.cycle_verify_profile(),
            KeyCode::Char('O') => app.open_verify_options_modal(),
            KeyCode::Char('H') => app.cycle_stop_hook_mode(),
            _ => {}
        },
        Tab::Findings => match code {
            KeyCode::Char('g') => app.open_run_review_modal(),
            KeyCode::Char('F') => app.open_refine_modal(),
            KeyCode::Char('N') => app.open_finding_modal(),
            KeyCode::Char('C') => app.compact_open_findings(),
            KeyCode::Char('L') => app.toggle_findings_walkthrough_view(),
            KeyCode::Char('i') => app.toggle_findings_insights_view(),
            _ if app.review_view == ReviewTabView::Issues => match code {
                KeyCode::Char('f') => app.toggle_findings_filter(),
                KeyCode::Char('t') => app.toggle_findings_task_scope(),
                KeyCode::Char('a') => app.apply_selected_finding_patch(),
                KeyCode::Char('c') => app.open_comment_modal(),
                KeyCode::Char('l') => app.promote_selected_finding_to_learning(),
                KeyCode::Char('x') => app.resolve_selected_finding(FindingStatus::Resolved),
                KeyCode::Char('W') => app.resolve_selected_finding(FindingStatus::WontFix),
                _ => {}
            },
            _ if app.review_view == ReviewTabView::Insights => match code {
                KeyCode::Char('a') => app.open_add_learning_modal(),
                KeyCode::Char('d') => app.deactivate_selected_learning(),
                _ => {}
            },
            _ => {}
        },
        Tab::DoctorPr => match code {
            KeyCode::Char('g') => app.toggle_doctor_garden(),
            KeyCode::Char('p') => app.toggle_pr_walkthrough(),
            KeyCode::Char('e') => app.export_pr_bundle(),
            _ => {}
        },
    }
}

enum FormDecision {
    Keep,
    Cancel,
    Submit,
}

fn handle_form_key(form: &mut dyn InteractiveForm, key: KeyEvent) -> FormDecision {
    let count = form.field_count().max(1);
    let active = form.active_field();
    match key.code {
        KeyCode::Esc => FormDecision::Cancel,
        KeyCode::Enter => FormDecision::Submit,
        KeyCode::Tab | KeyCode::Down => {
            form.set_active_field((active + 1) % count);
            FormDecision::Keep
        }
        KeyCode::BackTab | KeyCode::Up => {
            form.set_active_field((active + count - 1) % count);
            FormDecision::Keep
        }
        KeyCode::Left => {
            form.cycle_field(active, false);
            FormDecision::Keep
        }
        KeyCode::Right => {
            form.cycle_field(active, true);
            FormDecision::Keep
        }
        KeyCode::Backspace => {
            if let Some(buf) = form.active_text_mut() {
                buf.pop();
            }
            FormDecision::Keep
        }
        KeyCode::Char(' ') if form.field_kind(active) == FormFieldKind::Option => {
            form.cycle_field(active, true);
            FormDecision::Keep
        }
        KeyCode::Char(c) => {
            if let Some(buf) = form.active_text_mut() {
                buf.push(c);
            }
            FormDecision::Keep
        }
        _ => FormDecision::Keep,
    }
}

fn handle_modal_key_event(app: &mut App, key: KeyEvent) {
    match &mut app.modal {
        ModalState::None => {}
        ModalState::Help => {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter
            ) {
                app.modal = ModalState::None;
            }
        }
        ModalState::ConfirmCloseWorktree { task_id } => {
            let tid = task_id.clone();
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => app.confirm_close_worktree(&tid),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.modal = ModalState::None;
                    app.set_info("Cancelled workspace removal.");
                }
                _ => {}
            }
        }
        ModalState::ConfirmPrune { .. } => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                app.confirm_prune_worktrees();
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                app.modal = ModalState::None;
                app.set_info("Cancelled workspace prune.");
            }
            _ => {}
        },
        ModalState::Hooks(state) => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => app.modal = ModalState::None,
            KeyCode::Char('j') | KeyCode::Down => state.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => state.move_selection(-1),
            KeyCode::Char(' ') | KeyCode::Enter => app.toggle_selected_hook(),
            _ => {}
        },
        ModalState::Toggles(state) => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => app.modal = ModalState::None,
            KeyCode::Char('j') | KeyCode::Down => state.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => state.move_selection(-1),
            KeyCode::PageDown | KeyCode::Char('J') => state.move_selection(5),
            KeyCode::PageUp | KeyCode::Char('K') => state.move_selection(-5),
            KeyCode::Char(' ') | KeyCode::Enter => app.toggle_selected_setting(),
            _ => {}
        },
        ModalState::PromptPreview(prev) => match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => app.modal = ModalState::None,
            KeyCode::Char('j') | KeyCode::Down => scroll_by(&mut prev.scroll, 1),
            KeyCode::Char('k') | KeyCode::Up => scroll_by(&mut prev.scroll, -1),
            KeyCode::PageDown | KeyCode::Char('J') => scroll_by(&mut prev.scroll, 8),
            KeyCode::PageUp | KeyCode::Char('K') => scroll_by(&mut prev.scroll, -8),
            KeyCode::Char('y') => app.copy_preview_to_clipboard(),
            _ => {}
        },
        ModalState::FindingComment { .. } | ModalState::RequestChanges { .. } => {
            let is_comment = matches!(app.modal, ModalState::FindingComment { .. });
            match key.code {
                KeyCode::Esc => app.modal = ModalState::None,
                KeyCode::Enter => {
                    if is_comment {
                        app.submit_finding_comment();
                    } else {
                        app.submit_request_changes();
                    }
                }
                KeyCode::Backspace => {
                    if let ModalState::FindingComment { body: buf, .. }
                    | ModalState::RequestChanges { note: buf, .. } = &mut app.modal
                    {
                        buf.pop();
                    }
                }
                KeyCode::Char(c) => {
                    if let ModalState::FindingComment { body: buf, .. }
                    | ModalState::RequestChanges { note: buf, .. } = &mut app.modal
                    {
                        buf.push(c);
                    }
                }
                _ => {}
            }
        }
        ModalState::NewTask(form) => match handle_form_key(form, key) {
            FormDecision::Cancel => app.modal = ModalState::None,
            FormDecision::Submit => app.submit_new_task_form(),
            FormDecision::Keep => {}
        },
        ModalState::EditTask(form) => match handle_form_key(form, key) {
            FormDecision::Cancel => app.modal = ModalState::None,
            FormDecision::Submit => app.submit_edit_task_form(),
            FormDecision::Keep => {}
        },
        ModalState::ClaimTask(form) => match handle_form_key(form, key) {
            FormDecision::Cancel => app.modal = ModalState::None,
            FormDecision::Submit => app.submit_claim_task_form(),
            FormDecision::Keep => {}
        },
        ModalState::CtxPack(form) => match handle_form_key(form, key) {
            FormDecision::Cancel => app.modal = ModalState::None,
            FormDecision::Submit => app.submit_ctx_pack_form(),
            FormDecision::Keep => {}
        },
        ModalState::VerifyOptions(form) => match handle_form_key(form, key) {
            FormDecision::Cancel => app.modal = ModalState::None,
            FormDecision::Submit => app.submit_verify_options_form(),
            FormDecision::Keep => {}
        },
        ModalState::RunReview(form) => match handle_form_key(form, key) {
            FormDecision::Cancel => app.modal = ModalState::None,
            FormDecision::Submit => app.submit_run_review_form(),
            FormDecision::Keep => {}
        },
        ModalState::Refine(form) => match handle_form_key(form, key) {
            FormDecision::Cancel => app.modal = ModalState::None,
            FormDecision::Submit => app.submit_refine_form(),
            FormDecision::Keep => {}
        },
        ModalState::OpenFinding(form) => match handle_form_key(form, key) {
            FormDecision::Cancel => app.modal = ModalState::None,
            FormDecision::Submit => app.submit_open_finding_form(),
            FormDecision::Keep => {}
        },
        ModalState::AddLearning(form) => match handle_form_key(form, key) {
            FormDecision::Cancel => app.modal = ModalState::None,
            FormDecision::Submit => app.submit_add_learning_form(),
            FormDecision::Keep => {}
        },
    }
}

fn switch_tab(app: &mut App, tab: Tab) {
    app.tab = tab;
    app.detail_scroll = 0;
    if tab == Tab::DoctorPr {
        let tid = app.selected_task_ref().map(|t| t.id.clone());
        app.refresh_heavy(tid.as_deref());
    }
}
