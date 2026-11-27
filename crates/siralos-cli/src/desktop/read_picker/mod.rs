//! Startup window for choosing the Host's existing Read scope.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use native_windows_gui as nwg;
use siralos_core::tool::permission::ReadPolicy;

use crate::interactive::PermissionsPicker;
use crate::sanitize::sanitize_for_display;

const PAGE_SIZE: usize = 12;

/// Escape the one character Win32 treats as a native caption accelerator.
///
/// A single `&` in a checkbox caption marks the next character as an access
/// key and is not painted, so `R&D.txt` would render as `RD.txt`. Doubling the
/// ampersand preserves the visible name. This applies only to the native
/// caption: the picker entry, its full path, and the resulting ReadPolicy keep
/// the literal name.
fn native_caption(text: &str) -> String {
    text.replace('&', "&&")
}

struct Row {
    read: nwg::CheckBox,
    open: nwg::Button,
}

struct ReadPicker {
    window: nwg::Window,
    folder: nwg::Label,
    notice: nwg::Label,
    rows: Vec<Row>,
    up: nwg::Button,
    previous: nwg::Button,
    next: nwg::Button,
    apply: nwg::Button,
    cancel: nwg::Button,
    picker: RefCell<PermissionsPicker>,
    offset: Cell<usize>,
    result: RefCell<Option<ReadPolicy>>,
}

impl ReadPicker {
    fn build(picker: PermissionsPicker) -> Result<Self, String> {
        let mut window = nwg::Window::default();
        nwg::Window::builder()
            .title("Siralos Read permissions")
            .size((720, 510))
            .position((140, 100))
            .flags(nwg::WindowFlags::WINDOW)
            .build(&mut window)
            .map_err(|error| error.to_string())?;

        let mut folder = nwg::Label::default();
        nwg::Label::builder()
            .parent(&window)
            .position((12, 14))
            .size((686, 24))
            .build(&mut folder)
            .map_err(|error| error.to_string())?;

        let mut rows = Vec::with_capacity(PAGE_SIZE);
        for slot in 0..PAGE_SIZE {
            let y = 44 + 30 * i32::try_from(slot).expect("fixed page size");
            let mut read = nwg::CheckBox::default();
            nwg::CheckBox::builder()
                .parent(&window)
                .position((12, y))
                .size((580, 26))
                .flags(
                    nwg::CheckBoxFlags::TRISTATE
                        | nwg::CheckBoxFlags::TAB_STOP,
                )
                .build(&mut read)
                .map_err(|error| error.to_string())?;
            let open = button(&window, "Open", 610, y)?;
            rows.push(Row { read, open });
        }

        let mut notice = nwg::Label::default();
        nwg::Label::builder()
            .parent(&window)
            .position((12, 409))
            .size((686, 23))
            .build(&mut notice)
            .map_err(|error| error.to_string())?;

        Ok(Self {
            up: button(&window, "Up", 12, 439)?,
            previous: button(&window, "Previous", 104, 439)?,
            next: button(&window, "Next", 196, 439)?,
            apply: button(&window, "Apply", 518, 439)?,
            cancel: button(&window, "Cancel", 610, 439)?,
            window,
            folder,
            notice,
            rows,
            picker: RefCell::new(picker),
            offset: Cell::new(0),
            result: RefCell::new(None),
        })
    }

    fn refresh(&self) {
        let picker = self.picker.borrow();
        let directory = picker.current_directory();
        let folder = if directory == "." {
            "Workspace root".to_owned()
        } else {
            format!("{}/", sanitize_for_display(directory))
        };
        self.folder.set_text(&folder);
        self.up.set_enabled(directory != ".");

        let offset = self.offset.get();
        let entries = picker.entries();
        for (slot, row) in self.rows.iter().enumerate() {
            let entry = entries.get(offset + slot);
            row.read.set_visible(entry.is_some());
            row.open.set_visible(entry.is_some_and(|entry| entry.is_dir));
            if let Some(entry) = entry {
                row.read.set_text(&native_caption(&sanitize_for_display(
                    &entry.display_name(),
                )));
                let state = if entry.mixed {
                    nwg::CheckBoxState::Indeterminate
                } else if entry.read {
                    nwg::CheckBoxState::Checked
                } else {
                    nwg::CheckBoxState::Unchecked
                };
                row.read.set_check_state(state);
                row.open.set_enabled(entry.read || entry.mixed);
            }
        }
        self.previous.set_enabled(offset > 0);
        self.next.set_enabled(offset + PAGE_SIZE < entries.len());
        self.notice.set_text(if picker.truncated() {
            "Listing limit reached. Other entries keep their current Read policy."
        } else {
            ""
        });
    }

    fn click(&self, handle: nwg::ControlHandle) {
        if handle == self.cancel.handle {
            nwg::stop_thread_dispatch();
            return;
        }
        if handle == self.apply.handle {
            match self.picker.borrow().policy() {
                Ok(policy) => {
                    *self.result.borrow_mut() = Some(policy);
                    nwg::stop_thread_dispatch();
                }
                Err(error) => {
                    self.notice.set_text(&sanitize_for_display(&error));
                }
            }
            return;
        }
        if handle == self.up.handle {
            let mut picker = self.picker.borrow_mut();
            if picker.go_parent() {
                self.offset.set(picker.selected() / PAGE_SIZE * PAGE_SIZE);
            } else {
                self.notice.set_text("Cannot load the parent folder.");
                return;
            }
        } else if handle == self.previous.handle {
            self.offset.set(self.offset.get().saturating_sub(PAGE_SIZE));
        } else if handle == self.next.handle {
            let next = self.offset.get() + PAGE_SIZE;
            if next < self.picker.borrow().entries().len() {
                self.offset.set(next);
            }
        } else if let Some((slot, row)) =
            self.rows.iter().enumerate().find(|(_, row)| {
                handle == row.read.handle || handle == row.open.handle
            })
        {
            let mut picker = self.picker.borrow_mut();
            if !picker.select(self.offset.get() + slot) {
                return;
            }
            if handle == row.read.handle {
                picker.toggle();
            } else if picker.open_selected() {
                self.offset.set(0);
            } else {
                self.notice.set_text("Cannot open that folder.");
                return;
            }
        }
        self.refresh();
    }
}

fn button(
    window: &nwg::Window,
    text: &str,
    x: i32,
    y: i32,
) -> Result<nwg::Button, String> {
    let mut button = nwg::Button::default();
    nwg::Button::builder()
        .parent(window)
        .text(text)
        .position((x, y))
        .size((86, 28))
        .build(&mut button)
        .map_err(|error| error.to_string())?;
    Ok(button)
}

pub(super) fn choose(root: &Path) -> Result<Option<ReadPolicy>, String> {
    let picker = PermissionsPicker::from_workspace(root)?;
    let dialog = Rc::new(ReadPicker::build(picker)?);
    dialog.refresh();

    let weak = Rc::downgrade(&dialog);
    let handler = nwg::full_bind_event_handler(
        &dialog.window.handle,
        move |event, _, handle| {
            if let Some(dialog) = weak.upgrade() {
                match event {
                    nwg::Event::OnButtonClick => dialog.click(handle),
                    nwg::Event::OnWindowClose
                        if handle == dialog.window.handle =>
                    {
                        nwg::stop_thread_dispatch();
                    }
                    _ => {}
                }
            }
        },
    );
    dialog.window.set_visible(true);
    nwg::dispatch_thread_events();
    nwg::unbind_event_handler(&handler);
    let result = dialog.result.borrow_mut().take();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::native_caption;

    #[test]
    fn native_caption_keeps_ampersands_visible_without_changing_other_text() {
        assert_eq!(native_caption("R&D.txt"), "R&&D.txt");
        assert_eq!(native_caption("RD.txt"), "RD.txt");
        assert_ne!(native_caption("R&D.txt"), native_caption("RD.txt"));
        assert_eq!(
            native_caption("notes & drafts.txt"),
            "notes && drafts.txt"
        );
    }
}
