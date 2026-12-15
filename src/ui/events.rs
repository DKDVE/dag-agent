//! Keybindings.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// Something the user asked for by pressing a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Leave the UI, abandoning any run in progress.
    Quit,
    /// Run the pipeline with live LLM calls.
    Run,
    /// Run the pipeline from cached responses only.
    Replay,
    /// Show the execution plan.
    ShowPlan,
    /// Compare the last two successful runs.
    Diff,
    /// Open the pipeline file in `$EDITOR`.
    Edit,
    /// Close the plan, message or comparison being shown.
    Back,
    /// Select the next node.
    SelectNext,
    /// Select the previous node.
    SelectPrevious,
    /// Scroll the output panel down one line.
    LineDown,
    /// Scroll the output panel up one line.
    LineUp,
    /// Scroll the output panel down one page.
    PageDown,
    /// Scroll the output panel up one page.
    PageUp,
}

/// Returns the action bound to `event`, if any.
pub fn action_for(event: &Event) -> Option<Action> {
    match event {
        // Some terminals also report key releases.
        Event::Key(key) if key.kind != KeyEventKind::Release => action_for_key(key),
        _ => None,
    }
}

fn action_for_key(key: &KeyEvent) -> Option<Action> {
    // Raw mode delivers Ctrl-C as a key instead of a signal.
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        let ctrl_c = key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL;
        return ctrl_c.then_some(Action::Quit);
    }
    Some(match key.code {
        KeyCode::Char('q') => Action::Quit,
        KeyCode::Char('r') => Action::Run,
        KeyCode::Char('R') => Action::Replay,
        KeyCode::Char('v') => Action::ShowPlan,
        KeyCode::Char('d') => Action::Diff,
        KeyCode::Char('e') => Action::Edit,
        KeyCode::Esc => Action::Back,
        KeyCode::Down | KeyCode::Tab => Action::SelectNext,
        KeyCode::Up | KeyCode::BackTab => Action::SelectPrevious,
        KeyCode::Char('j') => Action::LineDown,
        KeyCode::Char('k') => Action::LineUp,
        KeyCode::PageDown => Action::PageDown,
        KeyCode::PageUp => Action::PageUp,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Option<Action> {
        action_for(&Event::Key(KeyEvent::new(code, modifiers)))
    }

    #[test]
    fn keys_map_to_actions() {
        for (code, action) in [
            (KeyCode::Char('q'), Action::Quit),
            (KeyCode::Char('r'), Action::Run),
            (KeyCode::Char('v'), Action::ShowPlan),
            (KeyCode::Char('d'), Action::Diff),
            (KeyCode::Char('e'), Action::Edit),
            (KeyCode::Esc, Action::Back),
            (KeyCode::Down, Action::SelectNext),
            (KeyCode::Up, Action::SelectPrevious),
            (KeyCode::Char('j'), Action::LineDown),
            (KeyCode::Char('k'), Action::LineUp),
            (KeyCode::PageDown, Action::PageDown),
            (KeyCode::PageUp, Action::PageUp),
        ] {
            assert_eq!(press(code, KeyModifiers::NONE), Some(action), "{code}");
        }
        assert_eq!(
            press(KeyCode::Char('R'), KeyModifiers::SHIFT),
            Some(Action::Replay)
        );
    }

    #[test]
    fn only_ctrl_c_is_bound_with_ctrl() {
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(press(KeyCode::Char('c'), ctrl), Some(Action::Quit));
        assert_eq!(press(KeyCode::Char('r'), ctrl), None);
    }

    #[test]
    fn other_events_are_ignored() {
        assert_eq!(press(KeyCode::Char('x'), KeyModifiers::NONE), None);
        assert_eq!(action_for(&Event::Resize(80, 24)), None);
        let release = KeyEvent::new_with_kind(
            KeyCode::Char('r'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert_eq!(action_for(&Event::Key(release)), None);
    }
}
