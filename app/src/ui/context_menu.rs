use super::*;
use crate::selection::Selection;
use objc2::{sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSAlert, NSEvent, NSEventModifierFlags, NSMenu, NSTextView};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

impl Delegate {
    pub(crate) fn table_context_menu(
        &self,
        table: &EditableTableView,
        event: &NSEvent,
    ) -> Option<Retained<NSMenu>> {
        if self.is_saving() {
            return None;
        }
        self.finish_header_edit();
        let hit = table_hit(table, event)?;
        {
            let mut state = self.ivars().state.borrow_mut();
            match hit {
                TableHit::RowNumber(row)
                    if !matches!(state.selection, Selection::Row { .. })
                        || !state.selection.contains_row(row) =>
                {
                    state.select_row(row);
                }
                TableHit::Data { cell, .. }
                    if !state.selection.contains_cell(cell.row, cell.column) =>
                {
                    state.select_cell(cell.row, cell.column);
                }
                _ => {}
            }
        }

        table.reloadData();
        self.update_status();
        let menu = self.selection_menu();
        if matches!(hit, TableHit::RowNumber(_)) {
            add_separator(&menu, self.mtm());
            self.add_context_item(&menu, "Add Row Below", sel!(addRow:));
            self.add_context_item(&menu, "Move Row Up", sel!(rowUp:));
            self.add_context_item(&menu, "Move Row Down", sel!(rowDown:));
        }
        Some(menu)
    }

    pub(crate) fn header_context_menu(&self, column: usize) -> Option<Retained<NSMenu>> {
        if self.is_saving() {
            return None;
        }
        self.finish_header_edit();
        {
            let mut state = self.ivars().state.borrow_mut();
            if state.editable_header(column).is_some() {
                state.select_cell(0, column);
            } else {
                state.select_column(column);
            }
        }
        self.refresh_table();
        let menu = self.selection_menu();
        add_separator(&menu, self.mtm());
        if self
            .ivars()
            .state
            .borrow()
            .editable_header(column)
            .is_some()
        {
            self.add_context_item(&menu, "Edit Header…", sel!(editHeader:));
            add_separator(&menu, self.mtm());
        }
        self.add_context_item(&menu, "Sort Ascending", sel!(sortAscending:));
        self.add_context_item(&menu, "Sort Descending", sel!(sortDescending:));
        self.add_context_item(&menu, "Sort and Filter…", sel!(openSortFilter:));
        add_separator(&menu, self.mtm());
        self.add_context_item(&menu, "Add Column After", sel!(addColumn:));
        self.add_context_item(&menu, "Move Column Left", sel!(columnLeft:));
        self.add_context_item(&menu, "Move Column Right", sel!(columnRight:));
        Some(menu)
    }

    pub(crate) fn delete_selection_title(&self) -> &'static str {
        match self.ivars().state.borrow().selection {
            Selection::Row { anchor, focus } if anchor == focus => "Delete Row",
            Selection::Row { .. } => "Delete Rows",
            Selection::Column { anchor, focus } if anchor == focus => "Delete Column",
            Selection::Column { .. } => "Delete Columns",
            _ => "Clear Cells",
        }
    }

    pub(crate) fn preview_selected_cell(&self) {
        let (title, value) = {
            let state = self.ivars().state.borrow();
            let cell = state.selection.active_cell();
            let Some(value) = state.grid_value(cell.row, cell.column) else {
                return;
            };
            let title = state.column_title(cell.column);
            let title = match cell.row.checked_sub(state.header_row_count()) {
                Some(row) => format!("{title} · Row {}", row + 1),
                None => title,
            };
            (title, value)
        };

        let mtm = self.mtm();
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(440.0, 190.0));
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll.setHasVerticalScroller(true);
        let text = NSTextView::initWithFrame(NSTextView::alloc(mtm), frame);
        text.setEditable(false);
        text.setSelectable(true);
        text.setVerticallyResizable(true);
        text.setString(&NSString::from_str(&value));
        scroll.setDocumentView(Some(&text));

        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(&title));
        alert.setAccessoryView(Some(&scroll));
        alert.addButtonWithTitle(&NSString::from_str("Done"));
        alert.runModal();
    }

    fn selection_menu(&self) -> Retained<NSMenu> {
        let menu = NSMenu::new(self.mtm());
        self.add_context_item(&menu, "Copy", sel!(copySelection:));
        self.add_context_item(&menu, "Paste", sel!(pasteSelection:));
        if self.ivars().state.borrow().selection_cell_count() == Some(1) {
            self.add_context_item(&menu, "Preview Cell…", sel!(previewCell:));
        }
        self.add_context_item(&menu, self.delete_selection_title(), sel!(deleteSelection:));
        menu
    }

    fn add_context_item(&self, menu: &NSMenu, title: &str, action: objc2::runtime::Sel) {
        menu.addItem(&menu_item(
            title,
            unsafe { any_ref(self) },
            Some(action),
            "",
            NSEventModifierFlags::empty(),
            self.mtm(),
        ));
    }
}
