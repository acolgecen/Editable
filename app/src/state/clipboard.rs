use super::{
    grid_value, header_row_count, selection_bounds, set_grid_value, EditableState,
    MAX_VISIBLE_COLUMNS,
};
use crate::selection::{Cell, RectSelection, Selection};
use editable_csv_core::{decode_field, encode_field, parse_records, CsvDialect, CsvError, Result};

pub const MAX_COPY_CELLS: usize = 1_000_000;

const TABULAR_DIALECT: CsvDialect = CsvDialect {
    delimiter: b'\t',
    quote: b'"',
    escape: None,
    line_ending: editable_csv_core::LineEnding::Lf,
    encoding: editable_csv_core::Encoding::Utf8,
};

impl EditableState {
    /// Return TSV for spreadsheets and, for one cell, its original plain text.
    pub fn clipboard_text(&self) -> Option<(String, Option<String>)> {
        let doc = self.document.as_ref()?;
        let (top, left, bottom, right) = selection_bounds(
            &self.selection,
            doc.row_count() + header_row_count(doc),
            doc.column_count(),
        )?;
        let single_cell = top == bottom && left == right;
        let mut plain = None;
        let mut tabular = String::new();
        for row in top..=bottom {
            if row != top {
                tabular.push('\n');
            }
            for column in left..=right {
                if column != left {
                    tabular.push('\t');
                }
                let value = if self.selection.contains_cell(row, column) {
                    grid_value(doc, row, column).unwrap_or_default()
                } else {
                    String::new()
                };
                // A final empty record would otherwise look like a trailing newline.
                if value.is_empty() && left == right {
                    tabular.push_str("\"\"");
                } else {
                    tabular.push_str(&encode_field(&value, TABULAR_DIALECT));
                }
                if single_cell {
                    plain = Some(value);
                }
            }
        }
        Some((tabular, plain))
    }

    pub fn paste_text(&mut self, text: &str, tabular: bool) -> Result<()> {
        let anchor = self.selection.top_left_cell();
        if !self.grid_bounds().contains(anchor) {
            return Ok(());
        }
        let records = if tabular || text.contains(['\t', '\r', '\n']) {
            parse_records(text.as_bytes(), TABULAR_DIALECT)?
        } else {
            Vec::new()
        };
        let width = records
            .iter()
            .map(|row| row.fields.len())
            .max()
            .unwrap_or(1);
        let height = records.len().max(1);
        let row_end = anchor.row + height;
        let column_end = anchor.column + width;
        if width.saturating_mul(height) > MAX_COPY_CELLS || column_end > MAX_VISIBLE_COLUMNS {
            return Err(CsvError::Parse(format!(
                "The pasted range must fit within {MAX_VISIBLE_COLUMNS} columns and contain at most {MAX_COPY_CELLS} cells."
            )));
        }

        self.record_undoable(|state| {
            let doc = state.document.as_mut().unwrap();
            while doc.column_count() < column_end {
                doc.insert_column(doc.column_count())?;
            }
            while doc.row_count() + header_row_count(doc) < row_end {
                doc.insert_row(doc.row_count())?;
            }
            if records.is_empty() {
                if grid_value(doc, anchor.row, anchor.column).as_deref() != Some(text) {
                    set_grid_value(doc, anchor.row, anchor.column, text.to_owned())?;
                }
            } else {
                for (row, record) in records.into_iter().enumerate() {
                    for (column, field) in record.fields.into_iter().enumerate() {
                        let value = if field.quoted {
                            decode_field(text.as_bytes(), field, TABULAR_DIALECT)
                        } else {
                            text[field.start..field.end].to_owned()
                        };
                        let row = anchor.row + row;
                        let column = anchor.column + column;
                        if grid_value(doc, row, column).as_deref() != Some(value.as_str()) {
                            set_grid_value(doc, row, column, value)?;
                        }
                    }
                }
            }
            Ok(())
        })?;
        self.selection = Selection::Cell(RectSelection {
            anchor,
            focus: Cell {
                row: row_end - 1,
                column: column_end - 1,
            },
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_preserves_tabs_newlines_quotes_and_blank_records() {
        let mut state = EditableState::default();
        state.open_blank().unwrap();
        let value = "a\tb\nc \"quoted\"";
        state.set_cell(value).unwrap();
        let (tabular, plain) = state.clipboard_text().unwrap();
        assert_eq!(plain.as_deref(), Some(value));

        state.select_cell(0, 1);
        state.paste_text(&tabular, true).unwrap();
        assert_eq!(
            state.document.as_ref().unwrap().cell(0, 1).as_deref(),
            Some(value)
        );

        state.select_cell_range_from(Cell { row: 0, column: 0 }, 1, 0);
        let (tabular, plain) = state.clipboard_text().unwrap();
        assert!(plain.is_none());
        state.select_cell(0, 1);
        state.paste_text(&tabular, true).unwrap();
        let doc = state.document.as_ref().unwrap();
        assert_eq!(doc.cell(0, 1).as_deref(), Some(value));
        assert_eq!(doc.cell(1, 1).as_deref(), Some(""));
        assert_eq!(state.selection.active_cell(), Cell { row: 1, column: 1 });
    }

    #[test]
    fn paste_expands_the_grid_and_undoes_as_one_edit() {
        let mut state = EditableState::default();
        state.open_blank().unwrap();
        let doc = state.document.as_ref().unwrap();
        let (rows, columns) = (doc.row_count(), doc.column_count());
        state.select_cell(rows - 1, columns - 1);
        state.paste_text("1\t2\r\n3\t\r\n", false).unwrap();

        let doc = state.document.as_ref().unwrap();
        assert_eq!(
            (doc.row_count(), doc.column_count()),
            (rows + 1, columns + 1)
        );
        assert_eq!(doc.cell(rows - 1, columns).as_deref(), Some("2"));
        assert_eq!(doc.cell(rows, columns - 1).as_deref(), Some("3"));
        assert_eq!(doc.cell(rows, columns).as_deref(), Some(""));
        assert!(state.undo());
        let doc = state.document.as_ref().unwrap();
        assert_eq!((doc.row_count(), doc.column_count()), (rows, columns));
        assert!(!state.can_undo());
        assert!(state.redo());
        assert_eq!(
            state
                .document
                .as_ref()
                .unwrap()
                .cell(rows, columns - 1)
                .as_deref(),
            Some("3")
        );
    }

    #[test]
    fn paste_starts_at_a1_in_a_zero_byte_file() {
        let path =
            std::env::temp_dir().join(format!("editable-empty-paste-{}.csv", std::process::id()));
        std::fs::write(&path, []).unwrap();
        let mut state = EditableState::default();
        state.open_path(&path).unwrap();
        std::fs::remove_file(path).unwrap();

        assert_eq!(state.selection.active_cell(), Cell { row: 0, column: 0 });
        state.paste_text("one\ttwo", false).unwrap();
        let doc = state.document.as_ref().unwrap();
        assert_eq!(doc.cell(0, 0).as_deref(), Some("one"));
        assert_eq!(doc.cell(0, 1).as_deref(), Some("two"));
    }

    #[test]
    fn paste_appends_after_remaining_columns_when_a_column_was_deleted() {
        let mut state = EditableState::default();
        state.open_blank().unwrap();
        state.set_cell("first").unwrap();
        state.select_cell(0, 1);
        state.set_cell("second").unwrap();
        let doc = state.document.as_mut().unwrap();
        doc.delete_column(0).unwrap();
        let last_column = doc.column_count() - 1;
        state.select_cell(0, last_column);
        state.paste_text("last\tnew", false).unwrap();

        let doc = state.document.as_ref().unwrap();
        assert_eq!(doc.cell(0, 0).as_deref(), Some("second"));
        assert_eq!(doc.cell(0, last_column).as_deref(), Some("last"));
        assert_eq!(doc.cell(0, last_column + 1).as_deref(), Some("new"));
    }
}
