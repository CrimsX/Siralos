//! Pre-run Workspace Read permission picker (Windows; `--permissions`).
//!
//! The picker runs before the TUI worker exists: it lists the eligible regular
//! files directly in the launch folder, lets the user uncheck files that should
//! be denied for this run, and returns one session-lifetime `ReadPolicy`.
//! Nothing here composes a session, so cancelling starts no provider.

use std::io;
use std::path::Path;
use std::time::Duration;

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};

use siralos_adapters::workspace::list::{
    EntryKind, ListOutcome, list_directory,
};
use siralos_core::tool::permission::{
    PermissionRule, ReadPolicy, ReadRule, ReadRuleScope,
};
use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
use siralos_core::workspace::path::WorkspaceRelativePath;

use super::InteractiveError;
use crate::sanitize::sanitize_for_display;
use crate::tui::TerminalGuard;
use crate::tui::truncate_to_width;
use crate::tui::wrap_line_to_width;

/// One selectable top-level entry and its one-run Read choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionEntry {
    /// Workspace-relative entry name (a top-level path, no trailing slash).
    pub name: String,
    /// Whether Read is allowed for this run.
    pub read: bool,
    /// Whether this entry is a directory (a folder-scoped rule).
    pub is_dir: bool,
}

impl PermissionEntry {
    /// The label shown in the picker; folders carry a trailing slash.
    #[must_use]
    pub fn display_name(&self) -> String {
        if self.is_dir { format!("{}/", self.name) } else { self.name.clone() }
    }
}

/// The pre-run picker state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionsPicker {
    entries: Vec<PermissionEntry>,
    selected: usize,
    truncated: bool,
}

impl PermissionsPicker {
    /// List the eligible regular files and directories directly in `root`.
    pub fn from_workspace(root: &Path) -> Result<Self, String> {
        let outcome = list_directory(
            root,
            ".",
            &WORKSPACE_LIMITS,
            &ReadPolicy::allow_all(),
        );
        let (entries, truncated) = match outcome {
            ListOutcome::Success { entries, truncated, .. } => {
                (entries, truncated)
            }
            ListOutcome::Denied { message }
            | ListOutcome::Failed { message } => return Err(message),
        };
        let mut entries: Vec<PermissionEntry> = entries
            .into_iter()
            .filter_map(|entry| match entry.kind {
                EntryKind::File { .. } => Some(PermissionEntry {
                    name: entry.path,
                    read: true,
                    is_dir: false,
                }),
                EntryKind::Directory => Some(PermissionEntry {
                    name: entry.path,
                    read: true,
                    is_dir: true,
                }),
                EntryKind::Symlink | EntryKind::Other => None,
            })
            .collect();
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(Self { entries, selected: 0, truncated })
    }

    /// The listed entries.
    #[must_use]
    pub fn entries(&self) -> &[PermissionEntry] {
        &self.entries
    }

    /// The selected row.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Whether the listing was truncated.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Move the selection up, clamped at the first row.
    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Move the selection down, clamped at the last row.
    pub fn move_down(&mut self) {
        if self.selected + 1 < self.entries.len() {
            self.selected += 1;
        }
    }

    /// Toggle the selected entry's Read checkbox.
    pub fn toggle(&mut self) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.read = !entry.read;
        }
    }

    /// The number of entries unchecked for denial. One folder counts once.
    #[must_use]
    pub fn denied_count(&self) -> usize {
        self.entries.iter().filter(|entry| !entry.read).count()
    }

    /// Build the one-run policy: root Allow plus one exact File Deny per
    /// unchecked file and one Folder Deny per unchecked folder.
    pub fn policy(&self) -> Result<ReadPolicy, String> {
        let mut rules = Vec::new();
        for entry in &self.entries {
            if entry.read {
                continue;
            }
            let path =
                WorkspaceRelativePath::parse(&entry.name).map_err(|_| {
                    "a listed entry is not a valid workspace-relative path"
                        .to_owned()
                })?;
            rules.push(ReadRule {
                path,
                scope: if entry.is_dir {
                    ReadRuleScope::Folder
                } else {
                    ReadRuleScope::File
                },
                rule: PermissionRule::Deny,
            });
        }
        Ok(ReadPolicy::new(PermissionRule::Allow, rules))
    }
}

/// What one key did to the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerAction {
    /// Stay in the picker.
    Continue,
    /// Apply the choices and start the scoped session.
    Apply,
    /// Exit without starting a session.
    Cancel,
}

/// Handle one key. Non-press events are ignored.
pub fn handle_key(
    picker: &mut PermissionsPicker,
    key: KeyEvent,
) -> PickerAction {
    if key.kind != KeyEventKind::Press {
        return PickerAction::Continue;
    }
    match key.code {
        KeyCode::Up => {
            picker.move_up();
            PickerAction::Continue
        }
        KeyCode::Down => {
            picker.move_down();
            PickerAction::Continue
        }
        KeyCode::Char(' ') => {
            picker.toggle();
            PickerAction::Continue
        }
        KeyCode::Enter => PickerAction::Apply,
        KeyCode::Esc => PickerAction::Cancel,
        KeyCode::Char('c')
            if key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            PickerAction::Cancel
        }
        _ => PickerAction::Continue,
    }
}

/// The picker's rounded frame.
fn picker_block() -> Block<'static> {
    Block::default()
        .title(" Workspace Read permissions ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
}

/// One layout decision shared by drawing and input.
struct PickerLayout {
    inner: Rect,
    header_rows: Vec<String>,
    footer_rows: Vec<String>,
    header_area: Rect,
    file_area: Rect,
    footer_area: Rect,
    window_start: usize,
    window_end: usize,
    needs_scroll: bool,
    visible_capacity: usize,
    selected_visible: bool,
}

fn picker_layout(area: Rect, picker: &PermissionsPicker) -> PickerLayout {
    let inner = picker_block().inner(area);
    let inner_width = usize::from(inner.width);
    let mut header_rows: Vec<String> = Vec::new();
    for text in [
        "Select files and folders to allow.",
        "Unchecked items are denied for this run.",
        "Folder checkboxes cover their contents; unchecking denies them.",
        "Only immediate entries are listed.",
        "Edit: off for this run.",
    ] {
        header_rows.extend(wrap_line_to_width(text, inner_width));
    }
    let mut warning_rows: Vec<String> = Vec::new();
    if picker.truncated {
        warning_rows.extend(wrap_line_to_width(
            "Truncated; omitted top-level entries stay Read-allowed.",
            inner_width,
        ));
    }
    let control_rows = wrap_line_to_width(
        "Up/Down select  Space toggle  Enter start  Esc cancel",
        inner_width,
    );
    // Keep at least one physical row for the selected file (or the empty-list
    // message) before allocating optional blank separators.
    let mut free_rows = usize::from(inner.height).saturating_sub(
        header_rows.len() + warning_rows.len() + control_rows.len(),
    );
    if free_rows > 1 {
        header_rows.push(String::new());
        free_rows -= 1;
    }
    let mut footer_rows: Vec<String> = Vec::new();
    if picker.truncated && free_rows > 1 {
        footer_rows.push(String::new());
        free_rows -= 1;
    }
    footer_rows.extend(warning_rows);
    if free_rows > 1 {
        footer_rows.push(String::new());
        free_rows -= 1;
    }
    footer_rows.extend(control_rows);
    let header_height = u16::try_from(header_rows.len()).unwrap_or(u16::MAX);
    let footer_height = u16::try_from(footer_rows.len()).unwrap_or(u16::MAX);
    let file_height = u16::try_from(free_rows).unwrap_or(u16::MAX);
    let header_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: header_height.min(inner.height),
    };
    let file_area = Rect {
        x: inner.x,
        y: inner.y.saturating_add(header_height),
        width: inner.width,
        height: file_height,
    };
    let footer_area = Rect {
        x: inner.x,
        y: inner.y.saturating_add(inner.height.saturating_sub(footer_height)),
        width: inner.width,
        height: footer_height.min(inner.height),
    };

    let total = picker.entries.len();
    let file_capacity = usize::from(file_area.height);
    let needs_scroll = total > file_capacity;
    let visible_capacity = if needs_scroll {
        file_capacity.saturating_sub(1).max(1)
    } else {
        file_capacity
    };
    let mut window_start = 0usize;
    if total > 0
        && picker.selected < total
        && picker.selected >= visible_capacity
    {
        window_start = picker.selected.saturating_sub(visible_capacity - 1);
        if window_start + visible_capacity > total {
            window_start = total.saturating_sub(visible_capacity);
        }
    }
    let window_end = (window_start + visible_capacity).min(total);
    let selected_visible = picker.entries.is_empty()
        || (file_capacity > 0
            && picker.selected >= window_start
            && picker.selected < window_end);

    PickerLayout {
        inner,
        header_rows,
        footer_rows,
        header_area,
        file_area,
        footer_area,
        window_start,
        window_end,
        needs_scroll,
        visible_capacity,
        selected_visible,
    }
}

fn draw_resize_hint(frame: &mut Frame, layout: &PickerLayout) {
    let hint_rows = wrap_line_to_width(
        "Resize to show the selected entry; Esc cancels.",
        usize::from(layout.inner.width),
    );
    let hint_height = u16::try_from(hint_rows.len())
        .unwrap_or(u16::MAX)
        .min(layout.inner.height);
    let header_height = layout.inner.height.saturating_sub(hint_height);
    let header_area = Rect {
        x: layout.inner.x,
        y: layout.inner.y,
        width: layout.inner.width,
        height: header_height,
    };
    let hint_area = Rect {
        x: layout.inner.x,
        y: layout.inner.y.saturating_add(header_height),
        width: layout.inner.width,
        height: hint_height,
    };
    frame.render_widget(
        Paragraph::new(Text::from(
            layout
                .header_rows
                .iter()
                .cloned()
                .map(Line::from)
                .collect::<Vec<_>>(),
        )),
        header_area,
    );
    frame.render_widget(
        Paragraph::new(Text::from(
            hint_rows.into_iter().map(Line::from).collect::<Vec<_>>(),
        )),
        hint_area,
    );
}

/// Handle one key with the picker's current visibility decision.
///
/// When entries exist but the selected row cannot be rendered, only resize
/// (handled by the caller) and cancellation are accepted. Space, Enter, and
/// navigation leave the picker state untouched until the pane grows.
fn handle_key_with_visibility(
    picker: &mut PermissionsPicker,
    key: KeyEvent,
    selection_visible: bool,
) -> PickerAction {
    if !selection_visible && !picker.entries.is_empty() {
        if key.kind != KeyEventKind::Press {
            return PickerAction::Continue;
        }
        return match key.code {
            KeyCode::Esc => PickerAction::Cancel,
            KeyCode::Char('c')
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                PickerAction::Cancel
            }
            _ => PickerAction::Continue,
        };
    }
    handle_key(picker, key)
}

/// Draw the picker over the alternate screen and return whether the selected
/// entry was visible in the rendered file area.
pub fn draw_picker(frame: &mut Frame, picker: &PermissionsPicker) -> bool {
    let area = frame.area();
    frame.render_widget(Clear, area);
    frame.render_widget(picker_block(), area);
    let layout = picker_layout(area, picker);

    if !picker.entries.is_empty() && !layout.selected_visible {
        draw_resize_hint(frame, &layout);
        return false;
    }

    frame.render_widget(
        Paragraph::new(Text::from(
            layout
                .header_rows
                .iter()
                .cloned()
                .map(Line::from)
                .collect::<Vec<_>>(),
        )),
        layout.header_area,
    );

    // One terminal row per file. The displayed label is sanitized and clipped
    // to the file area; the policy still uses the full workspace-relative
    // entry name.
    let total = picker.entries.len();
    let mut file_lines: Vec<Line<'_>> = Vec::new();
    if picker.entries.is_empty() {
        file_lines
            .push(Line::from("No eligible files or folders in this folder."));
    } else {
        for (offset, entry) in picker.entries
            [layout.window_start..layout.window_end]
            .iter()
            .enumerate()
        {
            let index = layout.window_start + offset;
            let mark = if entry.read { "[x] " } else { "[ ] " };
            let name = sanitize_for_display(&entry.name);
            let name_width =
                usize::from(layout.file_area.width).saturating_sub(mark.len());
            let label = if entry.is_dir {
                // Reserve the final display cell for the folder marker so a
                // clipped folder never renders like a same-prefix file.
                let clipped =
                    truncate_to_width(&name, name_width.saturating_sub(1));
                format!("{mark}{clipped}/")
            } else {
                format!("{mark}{}", truncate_to_width(&name, name_width))
            };
            let line = if index == picker.selected {
                Line::from(Span::styled(
                    label,
                    Style::default().add_modifier(Modifier::REVERSED),
                ))
            } else {
                Line::from(label)
            };
            file_lines.push(line);
        }
    }
    if layout.needs_scroll {
        let remaining = total.saturating_sub(layout.visible_capacity);
        let indicator = if layout.window_start > 0 && layout.window_end < total
        {
            format!(
                "↑ {} more · ↓ {} more",
                layout.window_start,
                total - layout.window_end
            )
        } else if layout.window_end < total {
            format!("+{remaining} more ↓")
        } else {
            format!("↑ {} more", layout.window_start)
        };
        file_lines.push(
            Line::from(indicator)
                .style(Style::default().fg(ratatui::style::Color::DarkGray)),
        );
    }
    frame.render_widget(
        Paragraph::new(Text::from(file_lines)),
        layout.file_area,
    );

    let footer_lines: Vec<Line<'_>> =
        layout.footer_rows.iter().cloned().map(Line::from).collect();
    frame.render_widget(
        Paragraph::new(Text::from(footer_lines)),
        layout.footer_area,
    );
    layout.selected_visible
}

/// Run the interactive picker. `None` means the user cancelled.
pub fn run_permissions_picker(
    root: &Path,
) -> Result<Option<ReadPolicy>, InteractiveError> {
    let mut picker = PermissionsPicker::from_workspace(root)
        .map_err(InteractiveError::Permissions)?;
    let guard = TerminalGuard::enter().map_err(InteractiveError::Io)?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).map_err(InteractiveError::Io)?;
    let _ = terminal.hide_cursor();
    loop {
        let mut selection_visible = false;
        terminal
            .draw(|frame| {
                selection_visible = draw_picker(frame, &picker);
            })
            .map_err(InteractiveError::Io)?;
        if !event::poll(Duration::from_millis(100))
            .map_err(InteractiveError::Io)?
        {
            continue;
        }
        let event = event::read().map_err(InteractiveError::Io)?;
        let Event::Key(key) = event else {
            continue;
        };
        match handle_key_with_visibility(&mut picker, key, selection_visible) {
            PickerAction::Continue => {}
            PickerAction::Apply => {
                let policy =
                    picker.policy().map_err(InteractiveError::Permissions)?;
                let _ = terminal.show_cursor();
                drop(terminal);
                drop(guard);
                return Ok(Some(policy));
            }
            PickerAction::Cancel => {
                let _ = terminal.show_cursor();
                drop(terminal);
                drop(guard);
                return Ok(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PermissionsPicker, PickerAction, draw_picker, handle_key,
        handle_key_with_visibility, picker_layout,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use std::fs;
    use std::path::PathBuf;

    use siralos_core::tool::permission::{
        PermissionRule, ReadPolicy, ReadRuleScope,
    };
    use siralos_core::workspace::path::WorkspaceRelativePath;

    fn fixture() -> PathBuf {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-picker"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        fs::write(root.join("private.txt"), b"private\n").expect("private");
        fs::write(root.join("public.txt"), b"public\n").expect("public");
        root
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn frame_rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let width = usize::from(terminal.backend().buffer().area.width).max(1);
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn normalized_content(rows: &[String]) -> String {
        let joined = rows
            .iter()
            .map(|row| row.replace('│', " "))
            .collect::<Vec<_>>()
            .join(" ");
        joined.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn draw_picker_test(
        terminal: &mut Terminal<TestBackend>,
        picker: &PermissionsPicker,
    ) -> bool {
        let mut visible = false;
        terminal
            .draw(|frame| {
                visible = draw_picker(frame, picker);
            })
            .expect("draw");
        visible
    }

    #[test]
    fn picker_lists_eligible_entries_and_applies_exact_file_denies() {
        let root = fixture();
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert_eq!(
            picker
                .entries()
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["private.txt", "public.txt"]
        );
        assert!(picker.entries().iter().all(|entry| !entry.is_dir));
        assert!(picker.entries().iter().all(|entry| entry.read));
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Enter)),
            PickerAction::Apply
        );
        let policy = picker.policy().expect("policy");
        let expected_path =
            WorkspaceRelativePath::parse("public.txt").expect("path");
        let denied = policy.decide(&expected_path, false);
        assert!(matches!(
            denied,
            siralos_core::tool::permission::PermissionDecision::Allow
        ));
        let private_path =
            WorkspaceRelativePath::parse("private.txt").expect("path");
        let private = policy.decide(&private_path, false);
        assert!(matches!(
            private,
            siralos_core::tool::permission::PermissionDecision::Deny { .. }
        ));
        assert_eq!(policy.root_rule(), PermissionRule::Allow);
        assert_eq!(policy.rules().len(), 1);
        assert_eq!(policy.rules()[0].scope, ReadRuleScope::File);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn escape_cancels_without_a_policy() {
        let root = fixture();
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Esc)),
            PickerAction::Cancel
        );
        assert_eq!(picker.denied_count(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn picker_lists_top_level_folders_and_hides_their_children() {
        let root = fixture();
        fs::create_dir(root.join("nested")).expect("nested directory");
        fs::write(root.join("nested").join("inner.txt"), b"inner")
            .expect("nested file");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        let names: Vec<&str> =
            picker.entries().iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["nested", "private.txt", "public.txt"],
            "one level of files and folders is selectable"
        );
        assert!(
            !names.iter().any(|name| name.contains("inner.txt")),
            "the folder's child must not be listed"
        );
        let folder = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "nested")
            .expect("folder entry");
        assert!(picker.entries()[folder].is_dir);
        assert_eq!(picker.entries()[folder].display_name(), "nested/");

        while picker.selected() != folder {
            picker.move_down();
        }
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert!(!picker.entries()[folder].read);
        assert_eq!(picker.denied_count(), 1);
        let policy = picker.policy().expect("policy");
        assert_eq!(policy.rules().len(), 1);
        assert_eq!(policy.rules()[0].scope, ReadRuleScope::Folder);
        assert_eq!(
            policy.rules()[0].path,
            WorkspaceRelativePath::parse("nested").expect("path")
        );

        // The folder rule covers a child created after the policy was built.
        fs::write(root.join("nested").join("late.txt"), b"late")
            .expect("late nested file");
        let late = WorkspaceRelativePath::parse("nested/late.txt")
            .expect("late path");
        assert!(matches!(
            policy.decide(&late, false),
            siralos_core::tool::permission::PermissionDecision::Deny { .. }
        ));

        // Rechecking restores inheritance from the root Allow.
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert!(picker.entries()[folder].read);
        assert_eq!(picker.denied_count(), 0);
        let restored = picker.policy().expect("restored policy");
        assert!(restored.rules().is_empty());
        assert_eq!(restored.root_rule(), PermissionRule::Allow);
        assert!(matches!(
            restored.decide(&late, false),
            siralos_core::tool::permission::PermissionDecision::Allow
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn arrow_keys_move_and_space_toggles_the_selected_row() {
        let root = fixture();
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Down)),
            PickerAction::Continue
        );
        assert_eq!(picker.selected(), 1);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert_eq!(picker.denied_count(), 1);
        assert!(!picker.entries()[1].read);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Up)),
            PickerAction::Continue
        );
        assert_eq!(picker.selected(), 0);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert_eq!(picker.denied_count(), 2);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Enter)),
            PickerAction::Apply
        );
        assert_eq!(picker.policy().expect("policy").rules().len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn viewport_keeps_the_last_selected_file_and_controls_visible() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-viewport"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        for index in 0..40 {
            let name = if (33..=37).contains(&index) {
                format!(
                    "file-{index}-weekly-product-requirements-and-implementation-notes-for-workspace-permissions.md"
                )
            } else {
                format!("file-{index:02}.txt")
            };
            fs::write(root.join(name), b"x").expect("file");
        }
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert_eq!(picker.entries().len(), 40);
        assert_eq!(picker.entries()[39].name, "file-39.txt");
        for _ in 0..39 {
            assert_eq!(
                handle_key(&mut picker, key(KeyCode::Down)),
                PickerAction::Continue
            );
        }
        assert_eq!(picker.selected(), 39);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert!(!picker.entries()[39].read);

        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[ ] file-39.txt")),
            "the selected unchecked row must stay visible: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains(
                "Up/Down select  Space toggle  Enter start  Esc cancel"
            )),
            "the complete controls must stay visible: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains(
                "Folder checkboxes cover their contents; unchecking denies them."
            )),
            "the folder explanation must be visible: {rows:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn narrow_picker_wraps_copy_and_keeps_the_footer_readable() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-narrow"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        fs::write(root.join("only.txt"), b"x").expect("file");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        picker.truncated = true;
        assert_eq!(picker.entries().len(), 1);

        let backend = TestBackend::new(46, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        let content = normalized_content(&rows);
        assert!(
            rows.iter().any(|row| row.contains("[x] only.txt")),
            "the file row must be visible: {rows:?}"
        );
        assert!(
            content.contains(
                "Folder checkboxes cover their contents; unchecking denies them."
            ),
            "the full folder explanation must be visible: {content:?}"
        );
        assert!(
            content.contains(
                "Up/Down select Space toggle Enter start Esc cancel"
            ),
            "all four controls must be visible: {content:?}"
        );
        assert!(
            content.contains(
                "Truncated; omitted top-level entries stay Read-allowed."
            ),
            "the full truncation warning must be visible: {content:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reserved_file_row_stays_visible_at_narrow_heights() {
        for (width, height, truncated) in
            [(46u16, 13u16, false), (46u16, 16u16, true), (80u16, 9u16, false)]
        {
            let root = std::env::temp_dir().join(
                super::super::unique_scratch_name(&format!(
                    "permissions-reserved-{width}-{height}-{truncated}"
                )),
            );
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("workspace");
            fs::write(root.join("only.txt"), b"x").expect("file");
            let mut picker =
                PermissionsPicker::from_workspace(&root).expect("picker");
            picker.truncated = truncated;
            assert_eq!(picker.entries().len(), 1);

            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).expect("terminal");
            draw_picker_test(&mut terminal, &picker);
            let rows = frame_rows(&terminal);
            let content = normalized_content(&rows);
            assert!(
                rows.iter().any(|row| row.contains("[x] only.txt")),
                "case {width}x{height} truncated={truncated}: the checked \
                 file row must be visible before Space: {rows:?}"
            );
            assert!(
                content.contains(
                    "Folder checkboxes cover their contents; unchecking denies them."
                ),
                "case {width}x{height} truncated={truncated}: the full deny \
                 explanation must be visible: {content:?}"
            );
            assert!(
                content.contains(
                    "Up/Down select Space toggle Enter start Esc cancel"
                ),
                "case {width}x{height} truncated={truncated}: the complete \
                 controls must be visible: {content:?}"
            );
            if truncated {
                assert!(
                    content.contains(
                        "Truncated; omitted top-level entries stay Read-allowed."
                    ),
                    "case {width}x{height}: the full Read-allowed warning \
                     must be visible: {content:?}"
                );
            }

            assert_eq!(
                handle_key(&mut picker, key(KeyCode::Char(' '))),
                PickerAction::Continue
            );
            assert!(!picker.entries()[0].read);
            draw_picker_test(&mut terminal, &picker);
            let rows = frame_rows(&terminal);
            let content = normalized_content(&rows);
            assert!(
                rows.iter().any(|row| row.contains("[ ] only.txt")),
                "case {width}x{height} truncated={truncated}: the unchecked \
                 file row must be visible immediately after Space: {rows:?}"
            );
            assert!(
                content.contains(
                    "Up/Down select Space toggle Enter start Esc cancel"
                ),
                "case {width}x{height} truncated={truncated}: the controls \
                 must remain visible after Space: {content:?}"
            );
            if truncated {
                assert!(
                    content.contains(
                        "Truncated; omitted top-level entries stay Read-allowed."
                    ),
                    "case {width}x{height}: the Read-allowed warning must \
                     remain visible after Space: {content:?}"
                );
            }
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn long_file_and_folder_labels_remain_distinct_at_46_columns() {
        for (case, tail) in [("heart", "❤️"), ("katakana", "ｶﾞ")] {
            let root =
                std::env::temp_dir().join(super::super::unique_scratch_name(
                    &format!("permissions-long-labels-{case}"),
                ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("workspace");
            let shared = format!("{}{tail}", "p".repeat(38));
            let file = format!("{shared}-file.txt");
            let folder = format!("{shared}-folder");
            fs::write(root.join(&file), b"x").expect("file");
            fs::create_dir(root.join(&folder)).expect("folder");
            let mut picker =
                PermissionsPicker::from_workspace(&root).expect("picker");
            assert_eq!(picker.entries().len(), 2);

            let backend = TestBackend::new(46, 24);
            let mut terminal = Terminal::new(backend).expect("terminal");
            draw_picker_test(&mut terminal, &picker);
            let rows = frame_rows(&terminal);
            let entry_rows: Vec<&String> =
                rows.iter().filter(|row| row.contains("[x] ")).collect();
            assert_eq!(
                entry_rows.len(),
                2,
                "both rows must be visible: {rows:?}"
            );
            assert_ne!(
                entry_rows[0], entry_rows[1],
                "a long file and folder sharing a prefix must render differently"
            );
            for row in &entry_rows {
                assert!(
                    row.trim_start_matches('│').starts_with("[x] "),
                    "the checkbox must stay intact: {row:?}"
                );
            }
            let folder_rows = entry_rows
                .iter()
                .filter(|row| row.trim_matches('│').trim_end().ends_with('/'))
                .count();
            assert_eq!(
                folder_rows, 1,
                "only the folder row must end in '/': {entry_rows:?}"
            );

            // Toggle the known folder and confirm its unchecked row keeps the
            // slash while the checked file row does not gain one.
            let folder_index = picker
                .entries()
                .iter()
                .position(|entry| entry.name == folder)
                .expect("folder entry");
            while picker.selected() < folder_index {
                picker.move_down();
            }
            picker.toggle();
            draw_picker_test(&mut terminal, &picker);
            let rows = frame_rows(&terminal);
            let unchecked_folder = rows
                .iter()
                .find(|row| row.contains("[ ] ") && row.ends_with('│'))
                .expect("unchecked folder row");
            assert!(
                unchecked_folder.trim_matches('│').trim_end().ends_with('/'),
                "the unchecked folder row must end in '/': {unchecked_folder:?}"
            );
            let checked_file = rows
                .iter()
                .find(|row| row.contains("[x] ") && row.ends_with('│'))
                .expect("checked file row");
            assert!(
                !checked_file.trim_matches('│').trim_end().ends_with('/'),
                "the checked file row must not end in '/': {checked_file:?}"
            );

            // The rule targets the original relative path, not the clipped label.
            let policy = picker.policy().expect("policy");
            assert_eq!(policy.rules().len(), 1);
            assert_eq!(policy.rules()[0].scope, ReadRuleScope::Folder);
            assert_eq!(
                policy.rules()[0].path,
                WorkspaceRelativePath::parse(&folder).expect("folder path")
            );
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn sixty_by_eleven_truncated_shows_the_selected_entry() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-60x11"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        fs::write(root.join("only.txt"), b"x").expect("file");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        picker.truncated = true;
        let area = Rect::new(0, 0, 60, 11);
        let layout = picker_layout(area, &picker);
        assert!(layout.selected_visible);

        let backend = TestBackend::new(60, 11);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        let content = normalized_content(&rows);
        assert!(
            rows.iter().any(|row| row.contains("[x] only.txt")),
            "the selected entry must be visible at 60x11: {rows:?}"
        );
        assert!(
            content.contains(
                "Truncated; omitted top-level entries stay Read-allowed."
            ),
            "the shortened warning must be visible: {content:?}"
        );
        assert!(
            content.contains(
                "Up/Down select Space toggle Enter start Esc cancel"
            ),
            "the controls must be visible: {content:?}"
        );

        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Char(' ')),
                layout.selected_visible,
            ),
            PickerAction::Continue
        );
        assert!(!picker.entries()[0].read);
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[ ] only.txt")),
            "Space must visibly uncheck the entry at 60x11: {rows:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hidden_selection_requires_resize_and_keeps_space_enter_inert() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-hidden"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        fs::write(root.join("only.txt"), b"x").expect("file");
        fs::write(root.join("second.txt"), b"y").expect("second file");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        picker.truncated = true;
        assert_eq!(picker.entries().len(), 2);

        let backend = TestBackend::new(60, 9);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let visible = draw_picker_test(&mut terminal, &picker);
        assert!(!visible, "60x9 cannot show the selected entry");
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row
                .contains("Resize to show the selected entry; Esc cancels.")),
            "the resize hint must be visible: {rows:?}"
        );
        assert!(
            !rows.iter().any(|row| row.contains("[x] only.txt")),
            "the hidden entry must not be rendered: {rows:?}"
        );

        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Char(' ')),
                visible,
            ),
            PickerAction::Continue
        );
        assert!(picker.entries()[0].read);
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Enter),
                visible,
            ),
            PickerAction::Continue
        );
        assert!(picker.entries()[0].read);
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Down),
                visible,
            ),
            PickerAction::Continue
        );
        assert_eq!(
            picker.selected(),
            0,
            "Down must not move the selection while hidden"
        );
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Esc),
                visible,
            ),
            PickerAction::Cancel
        );

        // Enlarging restores the same selection and its input path.
        let backend = TestBackend::new(60, 11);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let visible = draw_picker_test(&mut terminal, &picker);
        assert!(visible);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[x] only.txt")),
            "the previous selection must be visible after resizing: {rows:?}"
        );
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Char(' ')),
                visible,
            ),
            PickerAction::Continue
        );
        assert!(!picker.entries()[0].read);
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[ ] only.txt")),
            "Space must be usable after resizing: {rows:?}"
        );
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Enter),
                visible,
            ),
            PickerAction::Apply
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn picker_screen_shows_the_title_choices_and_edit_off() {
        let root = fixture();
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        picker.move_down();
        picker.toggle();
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let content: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(content.contains("Workspace Read permissions"));
        assert!(content.contains("[x] private.txt"));
        assert!(content.contains("[ ] public.txt"));
        assert!(content.contains("Edit: off for this run."));
        assert!(content.contains("Enter start"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_picker_with_no_files_still_returns_an_allow_policy() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-empty"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert!(picker.entries().is_empty());
        let policy = picker.policy().expect("policy");
        assert_eq!(policy.root_rule(), PermissionRule::Allow);
        assert!(policy.rules().is_empty());
        let layout = picker_layout(Rect::new(0, 0, 60, 9), &picker);
        assert!(layout.selected_visible);
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Enter),
                layout.selected_visible,
            ),
            PickerAction::Apply
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn picker_read_policy_keeps_unchecked_files_as_exact_denies() {
        // The policy is the shared value the scoped session consumes; this
        // direct check pins the root Allow + exact Deny shape without the TUI.
        let policy = ReadPolicy::new(
            PermissionRule::Allow,
            [siralos_core::tool::permission::ReadRule {
                path: WorkspaceRelativePath::parse("private.txt")
                    .expect("path"),
                scope: ReadRuleScope::File,
                rule: PermissionRule::Deny,
            }],
        );
        assert_eq!(policy.root_rule(), PermissionRule::Allow);
        assert_eq!(policy.rules().len(), 1);
    }
}
