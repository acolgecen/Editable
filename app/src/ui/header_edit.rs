use super::*;
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{sel, ClassType, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSTextField, NSTextInputClient, NSTextView};
use objc2_foundation::{NSRange, NSString};

pub(super) struct HeaderEdit {
    column: usize,
    field: Retained<NSTextField>,
    replacing: bool,
}

impl Delegate {
    pub(crate) fn edit_header(&self, column: usize, initial_text: Option<&str>) -> bool {
        if self.is_saving() {
            return false;
        }
        let Some(value) = self
            .ivars()
            .state
            .borrow()
            .editable_header(column)
            .map(|value| NSString::from_str(initial_text.unwrap_or(value)))
        else {
            return false;
        };
        let Some(table) = self.ivars().table.get() else {
            return false;
        };
        let (Some(header), Some(window)) = (table.headerView(), table.window()) else {
            return false;
        };
        self.finish_header_edit();
        self.ivars().state.borrow_mut().select_cell(0, column);
        table.scrollColumnToVisible((column + 1) as isize);
        let field = NSTextField::textFieldWithString(&value, self.mtm());
        field.setFrame(header.headerRectOfColumn((column + 1) as isize));
        field.setFont(Some(&table_data_font()));
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(self))) };
        header.addSubview(&field);
        self.ivars().header_edit.replace(Some(HeaderEdit {
            column,
            field: field.clone(),
            replacing: initial_text.is_some(),
        }));
        unsafe { field.selectText(None) };
        if let Some(editor) = field.currentEditor() {
            if initial_text.is_some() {
                editor.setSelectedRange(NSRange::new(value.length(), 0));
            }
            true
        } else {
            self.ivars().header_edit.take();
            field.removeFromSuperview();
            window.makeFirstResponder(Some(table.as_super()));
            false
        }
    }

    pub(crate) fn finish_header_edit(&self) {
        if self.ivars().header_edit.borrow().is_none() {
            return;
        }
        if let Some(table) = self.ivars().table.get() {
            if let Some(window) = table.window() {
                window.makeFirstResponder(Some(table.as_super()));
            }
        }
    }

    pub(crate) fn header_edit_did_end(&self, field: &NSTextField) {
        let Some((column, _)) = self.header_editor_info(field) else {
            return;
        };
        self.ivars().header_edit.take();
        let value = field.stringValue().to_string();
        field.removeFromSuperview();
        let (result, columns_changed) = {
            let mut state = self.ivars().state.borrow_mut();
            let data_columns = state.document.as_ref().map(|doc| doc.column_count());
            state.select_cell(0, column);
            let result = state.set_cell(value);
            (
                result,
                data_columns != state.document.as_ref().map(|doc| doc.column_count()),
            )
        };
        self.handle_result(result);
        if columns_changed {
            self.rebuild_columns();
        } else {
            self.update_column_headers();
        }
        self.refresh_table();
    }

    pub(crate) fn header_editor_command(
        &self,
        field: &NSTextField,
        editor: &NSTextView,
        command: Sel,
    ) -> bool {
        let Some((_, replacing)) = self.header_editor_info(field) else {
            return false;
        };
        if editor.hasMarkedText() {
            return false;
        }
        if command == sel!(cancelOperation:) {
            self.ivars().header_edit.take();
            let window = field.window();
            field.abortEditing();
            field.removeFromSuperview();
            if let (Some(table), Some(window)) = (self.ivars().table.get(), window) {
                window.makeFirstResponder(Some(table.as_super()));
            }
            return true;
        }

        if command == sel!(insertTab:) || command == sel!(insertBacktab:) {
            self.finish_header_edit();
            if let Some(table) = self.ivars().table.get() {
                self.tab_to_cell(table, command == sel!(insertBacktab:));
            }
        } else if let Some((rows, columns)) =
            editor_navigation_delta(self.mtm(), command, replacing)
        {
            self.finish_header_edit();
            self.navigate_selection(rows, columns, false);
        } else {
            return false;
        }
        true
    }

    fn header_editor_info(&self, field: &NSTextField) -> Option<(usize, bool)> {
        self.ivars()
            .header_edit
            .borrow()
            .as_ref()
            .filter(|edit| std::ptr::eq(&*edit.field, field))
            .map(|edit| (edit.column, edit.replacing))
    }
}
