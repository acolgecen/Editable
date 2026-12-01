use super::*;
use crate::selection::{Cell, Selection};
use crate::state::MAX_COPY_CELLS;
use objc2::ffi::{NSInteger, NSUInteger};
use objc2::runtime::Sel;
use objc2::{sel, ClassType, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSEvent, NSEventModifierFlags, NSPasteboard,
    NSPasteboardTypeString, NSPasteboardTypeTabularText, NSTextInputClient, NSTextView,
};
use objc2_foundation::{MainThreadMarker, NSRange, NSString};

const KEY_TAB: u16 = 48;
const KEY_ESCAPE: u16 = 53;

// Pointer and keyboard handling: translating table clicks/drags and key
// presses into selection changes, cell edits, and clipboard copies.

#[derive(Debug, Clone, Copy)]
pub(crate) enum DragSelection {
    Cells { anchor: Cell },
    Range { anchor: Cell, selected: bool },
    ToggleCells { selected: bool, last: Cell },
    Rows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableHit {
    RowNumber(usize),
    Data { cell: Cell, table_column: NSInteger },
}

impl Delegate {
    pub(crate) fn navigate_selection(&self, rows: isize, columns: isize, extending: bool) {
        self.ivars()
            .state
            .borrow_mut()
            .move_selection(rows, columns, extending);
        self.refresh_table();
    }

    pub(crate) fn tab_to_cell(&self, table: &EditableTableView, backward: bool) {
        let rows = self.ivars().state.borrow().grid_bounds().rows;
        let columns = table.numberOfColumns().saturating_sub(1).max(0) as usize;
        let mut state = self.ivars().state.borrow_mut();
        let Some(cell) = tab_destination(state.selection.active_cell(), rows, columns, backward)
        else {
            return;
        };
        state.select_cell(cell.row, cell.column);
        drop(state);
        table.reloadData();
        self.update_status();
        self.restore_selection();
    }

    pub(crate) fn table_editor_command(
        &self,
        table: &EditableTableView,
        editor: &NSTextView,
        command: Sel,
        replacing_cell: bool,
    ) -> bool {
        if editor.hasMarkedText() {
            return false;
        }
        let Some(window) = table.window() else {
            return false;
        };
        if command == sel!(cancelOperation:) {
            if table.abortEditing() {
                table.set_replacing_cell(false);
                window.makeFirstResponder(Some(table.as_super()));
                return true;
            }
            return false;
        }

        let backward = command == sel!(insertBacktab:);
        if command == sel!(insertTab:) || backward {
            if window.makeFirstResponder(Some(table.as_super())) {
                self.tab_to_cell(table, backward);
            }
            return true;
        }

        let Some((rows, columns)) = editor_navigation_delta(self.mtm(), command, replacing_cell)
        else {
            return false;
        };
        if window.makeFirstResponder(Some(table.as_super())) {
            self.navigate_selection(rows, columns, false);
        }
        true
    }

    pub(crate) fn copy_selection_to_pasteboard(&self) -> bool {
        if self.is_saving() {
            return false;
        }
        let cell_count = self.ivars().state.borrow().selection_cell_count();
        if let Some(count) = cell_count {
            if count > MAX_COPY_CELLS {
                let mtm = self.mtm();
                let alert = NSAlert::new(mtm);
                alert.setAlertStyle(NSAlertStyle::Warning);
                alert.setMessageText(&NSString::from_str("Selection Too Large to Copy"));
                alert.setInformativeText(&NSString::from_str(&format!(
                    "Your selection contains {} cells. Copying more than {} cells at once \
                     would use too much memory. Select a smaller range and try again.",
                    format_count(count),
                    format_count(MAX_COPY_CELLS),
                )));
                alert.addButtonWithTitle(&NSString::from_str("OK"));
                alert.runModal();
                return false;
            }
        }
        let Some((tabular, plain)) = self.ivars().state.borrow().clipboard_text() else {
            return false;
        };
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        let tabular = NSString::from_str(&tabular);
        let plain = plain.map(|text| NSString::from_str(&text));
        unsafe {
            pasteboard
                .setString_forType(plain.as_deref().unwrap_or(&tabular), NSPasteboardTypeString);
            pasteboard.setString_forType(&tabular, NSPasteboardTypeTabularText);
        }
        true
    }

    pub(crate) fn paste_selection_from_pasteboard(&self) {
        if self.is_saving() {
            return;
        }
        let pasteboard = NSPasteboard::generalPasteboard();
        let (text, tabular) = unsafe {
            match pasteboard.stringForType(NSPasteboardTypeTabularText) {
                Some(text) => (Some(text), true),
                None => (pasteboard.stringForType(NSPasteboardTypeString), false),
            }
        };
        let Some(text) = text else {
            return;
        };
        let (result, columns_changed) = {
            let mut state = self.ivars().state.borrow_mut();
            let columns = state.document.as_ref().map(|doc| doc.column_count());
            let result = state.paste_text(&text.to_string(), tabular);
            let columns_changed = columns != state.document.as_ref().map(|doc| doc.column_count());
            (result, columns_changed)
        };
        if let Err(error) = result {
            self.show_file_error("Couldn't paste cells", &error);
            return;
        }
        if columns_changed {
            self.rebuild_columns();
        } else {
            self.update_column_headers();
        }
        self.refresh_table();
    }

    pub(crate) fn edit_top_left_selected_cell(&self, initial_text: Option<&str>) -> bool {
        let Some(table) = self.ivars().table.get() else {
            return false;
        };
        let (active, offset) = {
            let state = self.ivars().state.borrow();
            (state.selection.top_left_cell(), state.header_row_count())
        };
        let Some(data_row) = active.row.checked_sub(offset) else {
            return self.edit_header(active.column, initial_text);
        };
        let table_column = active.column + 1;
        if table.numberOfRows() <= data_row as NSInteger
            || table.numberOfColumns() <= table_column as NSInteger
        {
            return false;
        }

        self.ivars()
            .state
            .borrow_mut()
            .select_cell(active.row, active.column);
        table.reloadData();
        table.editColumn_row_withEvent_select(
            table_column as NSInteger,
            data_row as NSInteger,
            None,
            true,
        );

        table.set_replacing_cell(initial_text.is_some());
        if let Some(initial_text) = initial_text {
            if let Some(editor) = table.currentEditor() {
                let value = NSString::from_str(initial_text);
                editor.setString(&value);
                editor.setSelectedRange(NSRange::new(value.length(), 0));
            }
        }
        true
    }

    pub(crate) fn table_mouse_down(&self, table: &EditableTableView, event: &NSEvent) {
        if self.is_saving() {
            return;
        }
        self.finish_header_edit();
        let Some(hit) = table_hit(table, event) else {
            return;
        };
        let modifiers = event.modifierFlags();
        if let Some(window) = table.window() {
            window.makeFirstResponder(Some(table.as_super()));
        }
        match hit {
            TableHit::RowNumber(row) => {
                let mut state = self.ivars().state.borrow_mut();
                if modifiers.contains(NSEventModifierFlags::Shift) {
                    state.select_row_range_to(row);
                } else {
                    state.select_row(row);
                }
                self.ivars()
                    .drag_selection
                    .replace(Some(DragSelection::Rows));
            }
            TableHit::Data { cell, table_column } => {
                if event.clickCount() >= 2 {
                    let offset = self.ivars().state.borrow().header_row_count();
                    self.ivars()
                        .state
                        .borrow_mut()
                        .select_cell(cell.row, cell.column);
                    if let Some(row) = cell.row.checked_sub(offset) {
                        table.reloadData();
                        table.editColumn_row_withEvent_select(
                            table_column,
                            row as NSInteger,
                            Some(event),
                            true,
                        );
                    } else {
                        self.edit_header(cell.column, None);
                    }
                    self.ivars().drag_selection.replace(None);
                    return;
                }

                self.select_pointer_cell(cell, modifiers);
            }
        }
        table.reloadData();
        if let Some(header) = table.headerView() {
            header.setNeedsDisplay(true);
        }
        self.update_status();
    }

    pub(crate) fn select_pointer_cell(&self, cell: Cell, modifiers: NSEventModifierFlags) {
        if modifiers.contains(NSEventModifierFlags::Command) {
            let selected = self
                .ivars()
                .state
                .borrow_mut()
                .toggle_cell_selection(cell.row, cell.column);
            self.ivars()
                .drag_selection
                .replace(Some(DragSelection::ToggleCells {
                    selected,
                    last: cell,
                }));
        } else if modifiers.contains(NSEventModifierFlags::Shift) {
            let anchor = self.ivars().state.borrow().selection.anchor_cell();
            let selected = !self
                .ivars()
                .state
                .borrow()
                .selection
                .contains_cell(cell.row, cell.column);
            self.ivars()
                .state
                .borrow_mut()
                .set_cell_range_selection_from(anchor, cell.row, cell.column, selected);
            self.ivars()
                .drag_selection
                .replace(Some(DragSelection::Range { anchor, selected }));
        } else {
            self.ivars()
                .state
                .borrow_mut()
                .select_cell(cell.row, cell.column);
            self.ivars()
                .drag_selection
                .replace(Some(DragSelection::Cells { anchor: cell }));
        }
    }

    pub(crate) fn table_mouse_dragged(&self, table: &EditableTableView, event: &NSEvent) {
        if self.is_saving() {
            return;
        }
        let Some(hit) = table_hit(table, event) else {
            return;
        };
        let Some(drag) = *self.ivars().drag_selection.borrow() else {
            return;
        };
        match (drag, hit) {
            (
                DragSelection::Rows,
                TableHit::RowNumber(row)
                | TableHit::Data {
                    cell: Cell { row, .. },
                    ..
                },
            ) if row >= self.ivars().state.borrow().header_row_count() => {
                self.ivars().state.borrow_mut().select_row_range_to(row);
            }
            (DragSelection::Cells { anchor }, TableHit::Data { cell, .. }) => {
                self.ivars().state.borrow_mut().select_cell_range_from(
                    anchor,
                    cell.row,
                    cell.column,
                );
            }
            (DragSelection::Range { anchor, selected }, TableHit::Data { cell, .. }) => {
                self.ivars()
                    .state
                    .borrow_mut()
                    .set_cell_range_selection_from(anchor, cell.row, cell.column, selected);
            }
            (DragSelection::ToggleCells { selected, last }, TableHit::Data { cell, .. }) => {
                if cell != last {
                    self.ivars().state.borrow_mut().set_cell_selection(
                        cell.row,
                        cell.column,
                        selected,
                    );
                    self.ivars()
                        .drag_selection
                        .replace(Some(DragSelection::ToggleCells {
                            selected,
                            last: cell,
                        }));
                }
            }
            _ => {}
        }
        table.reloadData();
        if let Some(header) = table.headerView() {
            header.setNeedsDisplay(true);
        }
        self.update_status();
    }

    pub(crate) fn table_mouse_up(&self) {
        self.ivars().drag_selection.replace(None);
    }

    pub(crate) fn table_key_down(&self, event: &NSEvent) -> bool {
        if self.is_saving() {
            return true;
        }
        let modifiers = event.modifierFlags();
        let characters = event
            .charactersIgnoringModifiers()
            .map(|value| value.to_string())
            .unwrap_or_default();

        if event.keyCode() == KEY_ESCAPE && self.dismiss_find_bar() {
            return true;
        }

        if modifiers.contains(NSEventModifierFlags::Command)
            && !modifiers.intersects(
                NSEventModifierFlags::Shift
                    | NSEventModifierFlags::Control
                    | NSEventModifierFlags::Option,
            )
            && characters.eq_ignore_ascii_case("a")
        {
            self.ivars().state.borrow_mut().selection = Selection::All;
            self.refresh_table();
            return true;
        }

        if modifiers.contains(NSEventModifierFlags::Command) && characters.eq_ignore_ascii_case("c")
        {
            self.copy_selection_to_pasteboard();
            return true;
        }

        if modifiers.contains(NSEventModifierFlags::Command) && characters.eq_ignore_ascii_case("v")
        {
            self.paste_selection_from_pasteboard();
            return true;
        }

        if modifiers.contains(NSEventModifierFlags::Command) && characters.eq_ignore_ascii_case("f")
        {
            self.present_find_panel();
            return true;
        }

        if modifiers.contains(NSEventModifierFlags::Command) && characters.eq_ignore_ascii_case("z")
        {
            if modifiers.contains(NSEventModifierFlags::Shift) {
                if self.ivars().state.borrow_mut().redo() {
                    self.rebuild_columns();
                    self.refresh_table();
                }
            } else if self.ivars().state.borrow_mut().undo() {
                self.rebuild_columns();
                self.refresh_table();
            }
            return true;
        }

        if matches!(event.keyCode(), KEY_BACKSPACE | KEY_FORWARD_DELETE)
            && !modifiers.intersects(
                NSEventModifierFlags::Command
                    | NSEventModifierFlags::Control
                    | NSEventModifierFlags::Option,
            )
        {
            let result = self.ivars().state.borrow_mut().clear_selection_content();
            self.handle_result(result);
            self.update_column_headers();
            self.refresh_table();
            return true;
        }

        if let Some((rows, columns)) = navigation_delta_for_key_code(event.keyCode()) {
            self.navigate_selection(
                rows,
                columns,
                modifiers.contains(NSEventModifierFlags::Shift),
            );
            return true;
        }

        if event.keyCode() == KEY_TAB
            && !modifiers.intersects(
                NSEventModifierFlags::Command
                    | NSEventModifierFlags::Control
                    | NSEventModifierFlags::Option,
            )
        {
            if let Some(table) = self.ivars().table.get() {
                self.tab_to_cell(table, modifiers.contains(NSEventModifierFlags::Shift));
                return true;
            }
        }

        if matches!(event.keyCode(), KEY_RETURN | KEY_KEYPAD_ENTER) {
            let rows = if modifiers.contains(NSEventModifierFlags::Shift) {
                -1
            } else {
                1
            };
            self.navigate_selection(rows, 0, false);
            return true;
        }

        if modifiers.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control) {
            return false;
        }

        let characters = event
            .characters()
            .map(|value| value.to_string())
            .unwrap_or_default();
        if is_cell_edit_start_text(&characters) {
            return self.edit_top_left_selected_cell(Some(&characters));
        }

        false
    }
}

pub(crate) fn editor_navigation_delta(
    mtm: MainThreadMarker,
    command: Sel,
    replacing_cell: bool,
) -> Option<(isize, isize)> {
    let event = NSApplication::sharedApplication(mtm).currentEvent();
    let modifiers = event
        .as_ref()
        .map_or(NSEventModifierFlags::empty(), |event| event.modifierFlags());
    let shifted = modifiers.contains(NSEventModifierFlags::Shift);
    if command == sel!(insertNewline:) || (shifted && command == sel!(insertLineBreak:)) {
        Some((if shifted { -1 } else { 1 }, 0))
    } else if !modifiers.intersects(
        NSEventModifierFlags::Command
            | NSEventModifierFlags::Control
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::Shift,
    ) {
        event
            .as_ref()
            .and_then(|event| navigation_delta_for_key_code(event.keyCode()))
            .filter(|&(rows, _)| rows != 0 || replacing_cell)
    } else {
        None
    }
}

pub(crate) fn navigation_delta_for_key_code(key_code: u16) -> Option<(isize, isize)> {
    match key_code {
        KEY_UP_ARROW => Some((-1, 0)),
        KEY_DOWN_ARROW => Some((1, 0)),
        KEY_LEFT_ARROW => Some((0, -1)),
        KEY_RIGHT_ARROW => Some((0, 1)),
        _ => None,
    }
}

pub(crate) fn is_cell_edit_start_text(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| !ch.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&ch))
}

fn tab_destination(active: Cell, rows: usize, columns: usize, backward: bool) -> Option<Cell> {
    if rows == 0 || columns == 0 {
        return None;
    }
    let row = active.row.min(rows - 1);
    let column = active.column.min(columns - 1);
    let index = row * columns + column;
    let next = if backward {
        index.saturating_sub(1)
    } else {
        (index + 1).min(rows * columns - 1)
    };
    Some(Cell {
        row: next / columns,
        column: next % columns,
    })
}

pub(crate) fn table_hit(table: &EditableTableView, event: &NSEvent) -> Option<TableHit> {
    let offset = table.owner()?.ivars().state.borrow().header_row_count();
    if offset > 0 {
        if let Some(header) = table.headerView() {
            let point = header.convertPoint_fromView(event.locationInWindow(), None);
            if objc2_foundation::NSPointInRect(point, header.bounds()) {
                let table_column = header.columnAtPoint(point);
                if table_column > 0 {
                    return Some(TableHit::Data {
                        cell: Cell {
                            row: 0,
                            column: table_column as usize - 1,
                        },
                        table_column,
                    });
                }
                return None;
            }
        }
    }

    let point = table.convertPoint_fromView(event.locationInWindow(), None);
    let row = table.rowAtPoint(point);
    let table_column = table.columnAtPoint(point);
    if row < 0 || table_column < 0 {
        return None;
    }
    let row = row as usize + offset;
    let column = table
        .tableColumns()
        .objectAtIndex(table_column as NSUInteger);
    match visible_column_from_table_column(&column)? {
        VisibleColumn::RowNumber => Some(TableHit::RowNumber(row)),
        VisibleColumn::Data(column) => Some(TableHit::Data {
            cell: Cell { row, column },
            table_column,
        }),
    }
}

pub(crate) fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut result = String::new();
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            result.push(',');
        }
        result.push(ch);
    }
    result.chars().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_text_can_start_editing() {
        for text in ["-", ".", " ", "€", "é", "👩‍💻"] {
            assert!(is_cell_edit_start_text(text), "{text:?}");
        }
        for text in ["", "\r", "\t", "\u{7f}", "\u{f702}"] {
            assert!(!is_cell_edit_start_text(text), "{text:?}");
        }
    }

    #[test]
    fn tab_crosses_rows_and_stops_at_grid_edges() {
        let last_in_row = Cell { row: 0, column: 1 };
        let first_in_next_row = Cell { row: 1, column: 0 };
        assert_eq!(
            tab_destination(last_in_row, 2, 2, false),
            Some(first_in_next_row)
        );
        assert_eq!(
            tab_destination(first_in_next_row, 2, 2, true),
            Some(last_in_row)
        );
        let last = Cell { row: 1, column: 1 };
        assert_eq!(tab_destination(last, 2, 2, false), Some(last));
        let first = Cell { row: 0, column: 0 };
        assert_eq!(tab_destination(first, 2, 2, true), Some(first));
        assert_eq!(tab_destination(first, 0, 2, false), None);
    }
}
