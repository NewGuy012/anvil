pub mod app;
pub mod ui;

use std::path::Path;
use std::time::Duration;

use anvil_intent::FindingStatus;
use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use self::app::{App, FormField, ModalState, NewTaskForm, Tab};

/// Launches the interactive `anvil ui` central human command center.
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

    match &mut app.modal {
        ModalState::Help => {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter
            ) {
                app.modal = ModalState::None;
            }
            return;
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
            return;
        }
        ModalState::NewTask(form) => {
            match key.code {
                KeyCode::Esc => app.modal = ModalState::None,
                KeyCode::Enter => app.submit_new_task_form(),
                KeyCode::Tab | KeyCode::Down => {
                    form.field = match form.field {
                        FormField::Title => FormField::Tier,
                        FormField::Tier => FormField::Mode,
                        FormField::Mode => FormField::OwnedPaths,
                        FormField::OwnedPaths => FormField::Title,
                    };
                }
                KeyCode::BackTab | KeyCode::Up => {
                    form.field = match form.field {
                        FormField::Title => FormField::OwnedPaths,
                        FormField::Tier => FormField::Title,
                        FormField::Mode => FormField::Tier,
                        FormField::OwnedPaths => FormField::Mode,
                    };
                }
                KeyCode::Left => match form.field {
                    FormField::Tier => form.tier_idx = (form.tier_idx + 3) % 4,
                    FormField::Mode => form.mode_idx = (form.mode_idx + 1) % 2,
                    _ => {}
                },
                KeyCode::Right => match form.field {
                    FormField::Tier => form.tier_idx = (form.tier_idx + 1) % 4,
                    FormField::Mode => form.mode_idx = (form.mode_idx + 1) % 2,
                    _ => {}
                },
                KeyCode::Backspace => match form.field {
                    FormField::Title => {
                        form.title.pop();
                    }
                    FormField::OwnedPaths => {
                        form.owned_paths.pop();
                    }
                    _ => {}
                },
                KeyCode::Char(c) => match form.field {
                    FormField::Title => form.title.push(c),
                    FormField::OwnedPaths => form.owned_paths.push(c),
                    FormField::Tier if c == ' ' => form.tier_idx = (form.tier_idx + 1) % 4,
                    FormField::Mode if c == ' ' => form.mode_idx = (form.mode_idx + 1) % 2,
                    _ => {}
                },
                _ => {}
            }
            return;
        }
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
            return;
        }
        ModalState::None => {}
    }

    match key.code {
        KeyCode::Char('q') => app.should_quit = true,
        KeyCode::Char('?') => app.modal = ModalState::Help,
        KeyCode::Char('1') => switch_tab(app, Tab::Overview),
        KeyCode::Char('2') => switch_tab(app, Tab::Worktrees),
        KeyCode::Char('3') => switch_tab(app, Tab::Verify),
        KeyCode::Char('4') => switch_tab(app, Tab::Findings),
        KeyCode::Char('5') => switch_tab(app, Tab::DoctorPr),
        KeyCode::Tab => switch_tab(app, app.tab.next()),
        KeyCode::BackTab => switch_tab(app, app.tab.prev()),
        KeyCode::Char('j') | KeyCode::Down => app.move_selection(1),
        KeyCode::Char('k') | KeyCode::Up => app.move_selection(-1),
        KeyCode::PageDown | KeyCode::Char('J') => {
            app.detail_scroll = app.detail_scroll.saturating_add(5);
        }
        KeyCode::PageUp | KeyCode::Char('K') => {
            app.detail_scroll = app.detail_scroll.saturating_sub(5);
        }
        KeyCode::Char('r') => {
            if let Err(e) = app.refresh() {
                app.set_error(format!("Refresh failed: {e}"));
            } else {
                app.set_info("Refreshed workspace state.");
            }
        }
        KeyCode::Char('n') => app.modal = ModalState::NewTask(NewTaskForm::default()),
        KeyCode::Char('A') => app.approve_selected_task(),
        KeyCode::Char('R') => app.open_request_changes_modal(),
        KeyCode::Char('s') => app.cycle_selected_task_status(),
        KeyCode::Char('m') => app.toggle_selected_task_mode(),
        KeyCode::Char('w') => app.open_worktree_for_selected_task(),
        KeyCode::Char('X') => app.prompt_close_selected_worktree(),
        KeyCode::Char('v') => app.trigger_verify_async(),
        KeyCode::Char('f') => app.toggle_findings_filter(),
        KeyCode::Char('t') => app.toggle_findings_task_scope(),
        KeyCode::Char('L') => app.toggle_findings_walkthrough_view(),
        KeyCode::Char('a') => app.apply_selected_finding_patch(),
        KeyCode::Char('c') => app.open_comment_modal(),
        KeyCode::Char('l') => app.promote_selected_finding_to_learning(),
        KeyCode::Char('C') => app.compact_open_findings(),
        KeyCode::Char('x') => app.resolve_selected_finding(FindingStatus::Resolved),
        KeyCode::Char('W') => app.resolve_selected_finding(FindingStatus::WontFix),
        KeyCode::Char('o') => app.issue_git_override(),
        KeyCode::Char('I') => app.init_workspace_in_tui(),
        _ => {}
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
