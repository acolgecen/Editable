//! The editor's document state: the open [`CsvDocument`], the current
//! [`Selection`], formatting options, and the editing operations the UI drives.
//!
//! Submodules keep the larger concerns separate:
//! - [`history`] — undo/redo machinery (`record_undoable`, `undo`, `redo`).
//! - [`stats`] — selection statistics shown in the status bar.

mod clipboard;
mod history;
mod stats;

use crate::selection::{Cell, Selection};
use editable_csv_core::{
    ColumnFilter, CsvDocument, FilterRule, OpenOptions, Result, SortDirection, SortKey,
};
use history::HistoryEntry;
use std::path::{Path, PathBuf};

pub use clipboard::MAX_COPY_CELLS;
pub use stats::SelectionMetric;

const BLANK_DOCUMENT_ROWS: usize = 25;
const BLANK_DOCUMENT_COLUMNS: usize = 10;
pub const MAX_VISIBLE_COLUMNS: usize = 1_024;

#[derive(Default)]
pub(crate) struct GridBounds {
    pub rows: usize,
    pub columns: usize,
}

impl GridBounds {
    fn contains(&self, cell: Cell) -> bool {
        cell.row < self.rows && cell.column < self.columns
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ImportSettings {
    pub(crate) first_row_is_header: bool,
    pub(crate) skip_rows: usize,
    pub(crate) delimiter: u8,
}

impl Default for ImportSettings {
    fn default() -> Self {
        Self {
            first_row_is_header: true,
            skip_rows: 0,
            delimiter: b',',
        }
    }
}

impl ImportSettings {
    fn open_options(self, delimiter: Option<u8>) -> OpenOptions {
        OpenOptions {
            first_row_is_header: self.first_row_is_header,
            skip_rows: self.skip_rows,
            delimiter,
        }
    }
}

pub struct EditableState {
    pub document: Option<CsvDocument>,
    pub selection: Selection,
    import_settings: ImportSettings,
    pub filter_text: String,
    pub last_error: Option<String>,
    document_revision: u64,
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
}

impl Default for EditableState {
    fn default() -> Self {
        Self {
            document: None,
            selection: Selection::default(),
            import_settings: ImportSettings::default(),
            filter_text: String::new(),
            last_error: None,
            document_revision: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }
}

/// Document lifecycle: opening, reopening with new options, and saving.
#[allow(dead_code)]
impl EditableState {
    pub fn open_path(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let document = CsvDocument::open(path, self.import_settings.open_options(None))?;
        self.import_settings.delimiter = document.dialect().delimiter;
        self.document = Some(document);
        self.select_cell(self.header_row_count(), 0);
        self.last_error = None;
        self.clear_history();
        Ok(())
    }

    pub(crate) fn import_settings(&self) -> ImportSettings {
        self.import_settings
    }

    pub(crate) fn document_revision(&self) -> u64 {
        self.document_revision
    }

    pub(crate) fn apply_import_settings(
        &mut self,
        settings: ImportSettings,
    ) -> std::result::Result<bool, String> {
        if settings == self.import_settings {
            return Ok(false);
        }
        let Some(doc) = &self.document else {
            return Ok(false);
        };
        let options = settings.open_options(Some(settings.delimiter));
        let document = if let Some(path) = doc.path() {
            if doc.is_dirty() {
                return Err(
                    "Cancel and save your edits before changing the import settings.".into(),
                );
            }
            CsvDocument::open(path, options).map_err(|err| err.to_string())?
        } else {
            let bytes = doc.to_csv_bytes_with_delimiter_untrimmed(settings.delimiter);
            let mut document =
                CsvDocument::from_bytes(bytes, options).map_err(|err| err.to_string())?;
            document.set_dirty(doc.is_dirty());
            document
        };
        self.import_settings = settings;
        self.document = Some(document);
        self.select_cell(self.header_row_count(), 0);
        self.filter_text.clear();
        self.last_error = None;
        self.clear_history();
        Ok(true)
    }

    pub fn open_blank(&mut self) -> Result<()> {
        let settings = ImportSettings {
            first_row_is_header: false,
            ..ImportSettings::default()
        };
        let document = CsvDocument::from_bytes(
            blank_csv_bytes(
                BLANK_DOCUMENT_ROWS,
                BLANK_DOCUMENT_COLUMNS,
                settings.delimiter,
            ),
            settings.open_options(Some(settings.delimiter)),
        )?;
        self.import_settings = settings;
        self.document = Some(document);
        self.select_cell(self.header_row_count(), 0);
        self.filter_text.clear();
        self.last_error = None;
        self.clear_history();
        Ok(())
    }

    pub fn open_sample(&mut self) -> Result<()> {
        let sample = include_bytes!("../../../assets/samples/basic.csv").to_vec();
        let document = CsvDocument::from_bytes(sample, OpenOptions::default())?;
        self.import_settings.delimiter = document.dialect().delimiter;
        self.document = Some(document);
        self.select_cell(self.header_row_count(), 0);
        self.clear_history();
        Ok(())
    }

    pub fn save(&mut self, target: Option<PathBuf>) -> Result<()> {
        let Some(doc) = &mut self.document else {
            return Ok(());
        };
        let path = target
            .or_else(|| doc.path().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("Editable.csv"));
        doc.save_to(path)?;
        let active = self.selection.active_cell();
        let bounds = self.grid_bounds();
        if !bounds.contains(active) || !bounds.contains(self.selection.top_left_cell()) {
            self.select_cell(
                active.row.min(bounds.rows.saturating_sub(1)),
                active.column.min(bounds.columns.saturating_sub(1)),
            );
        }
        self.clear_history();
        Ok(())
    }
}

/// Read-only views over the document used to render the UI.
#[allow(dead_code)]
impl EditableState {
    pub(crate) fn grid_bounds(&self) -> GridBounds {
        let Some(doc) = &self.document else {
            return GridBounds::default();
        };
        let rows = doc.row_count();
        GridBounds {
            rows: header_row_count(doc)
                + rows
                + usize::from(rows != 0 || doc.total_row_count() == 0),
            columns: (doc.column_count() + 1).min(MAX_VISIBLE_COLUMNS),
        }
    }

    pub(crate) fn header_row_count(&self) -> usize {
        // Grid rows include the header. Document and AppKit body rows count only data.
        self.document.as_ref().map_or(0, header_row_count)
    }

    pub(crate) fn grid_value(&self, row: usize, column: usize) -> Option<String> {
        grid_value(self.document.as_ref()?, row, column)
    }

    pub fn title(&self) -> String {
        self.document
            .as_ref()
            .and_then(|doc| doc.path())
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| "Untitled.csv".to_string())
    }

    pub fn preview_grid_text(&self, max_rows: usize, max_columns: usize) -> String {
        let Some(doc) = &self.document else {
            return "Open a CSV file to start editing.".to_string();
        };
        let mut out = String::new();
        if let Some(headers) = doc.headers() {
            out.push_str(
                &headers
                    .iter()
                    .take(max_columns)
                    .map(|value| fit(value, 18))
                    .collect::<Vec<_>>()
                    .join(" | "),
            );
            out.push('\n');
            out.push_str(&"-".repeat(max_columns.min(headers.len()) * 21));
            out.push('\n');
        }
        for row in 0..doc.row_count().min(max_rows) {
            let cells = (0..doc.column_count().min(max_columns))
                .map(|column| {
                    let value = doc.cell(row, column).unwrap_or_default();
                    fit(&value.replace('\n', " "), 18)
                })
                .collect::<Vec<_>>();
            out.push_str(&cells.join(" | "));
            out.push('\n');
        }
        out.push_str(&format!(
            "\n{} rows x {} columns{}",
            doc.row_count(),
            doc.column_count(),
            if doc.is_dirty() { " - edited" } else { "" }
        ));
        out
    }

    pub fn status_text(&self) -> String {
        let Some(doc) = &self.document else {
            return "Open a CSV file to start editing.".to_string();
        };
        let edited = edit_stats_text(doc.edit_stats(), doc.is_dirty());
        if self.active_filter_count() > 0 {
            return format!(
                "{} of {} rows · {} columns{}",
                doc.row_count(),
                doc.total_row_count(),
                doc.column_count(),
                edited
            );
        }
        format!(
            "{} rows x {} columns{}",
            doc.row_count(),
            doc.column_count(),
            edited
        )
    }

    pub(crate) fn active_filter_count(&self) -> usize {
        self.filter_rules().len()
    }

    pub(crate) fn is_column_filtered(&self, column: usize) -> bool {
        self.filter_rules().iter().any(|rule| rule.column == column)
    }

    pub fn selection_cell_count(&self) -> Option<usize> {
        let doc = self.document.as_ref()?;
        let (top, left, bottom, right) = selection_bounds(
            &self.selection,
            doc.row_count() + header_row_count(doc),
            doc.column_count(),
        )?;
        Some((bottom - top + 1).saturating_mul(right - left + 1))
    }

    pub fn column_title(&self, column: usize) -> String {
        let Some(doc) = &self.document else {
            return spreadsheet_column_name(column);
        };
        if let Some(title) = doc.header(column).filter(|title| !title.is_empty()) {
            return title.to_string();
        }
        spreadsheet_column_name(column)
    }

    pub(crate) fn editable_header(&self, column: usize) -> Option<&str> {
        let doc = self.document.as_ref()?;
        (doc.headers().is_some() && column < self.grid_bounds().columns)
            .then(|| doc.header(column).unwrap_or_default())
    }

    pub fn find_matches(&self, query: &str) -> Vec<Cell> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let Some(doc) = self.document.as_ref() else {
            return Vec::new();
        };

        let mut matches = Vec::new();
        for row in 0..doc.row_count() {
            for column in 0..doc.column_count() {
                let value = doc.cell(row, column).unwrap_or_default();
                if value.to_lowercase().contains(&query) {
                    matches.push(Cell { row, column });
                }
            }
        }
        matches
    }

    pub fn sort_keys(&self) -> Vec<SortKey> {
        self.document
            .as_ref()
            .map(CsvDocument::sort_keys)
            .unwrap_or_default()
    }

    pub fn filter_rules(&self) -> Vec<FilterRule> {
        self.document
            .as_ref()
            .map(CsvDocument::filter_rules)
            .unwrap_or_default()
    }
}

/// Mutating operations. Each one is wrapped in [`Self::record_undoable`] so it
/// participates in undo/redo and rolls back cleanly on error.
#[allow(dead_code)]
impl EditableState {
    pub fn set_cell(&mut self, value: impl Into<String>) -> Result<()> {
        let value = value.into();
        let active = self.selection.active_cell();
        if !self.grid_bounds().contains(active) {
            return Ok(());
        }
        let Some(doc) = &self.document else {
            return Ok(());
        };
        let append_column = active.column == doc.column_count();
        let append_row = active.row.checked_sub(header_row_count(doc)) == Some(doc.row_count());
        if (append_column || append_row) && value.is_empty() {
            return Ok(());
        }
        self.record_undoable(move |state| {
            if let Some(doc) = &mut state.document {
                if append_column {
                    doc.insert_column(active.column)?;
                }
                if append_row {
                    doc.insert_row(doc.row_count())?;
                }
                set_grid_value(doc, active.row, active.column, value)?;
            }
            Ok(())
        })
    }

    pub fn insert_row(&mut self) -> Result<()> {
        self.record_undoable(|state| {
            if let Some(doc) = &mut state.document {
                let row = state
                    .selection
                    .top_left_cell()
                    .row
                    .saturating_add(1)
                    .saturating_sub(header_row_count(doc))
                    .min(doc.row_count());
                doc.insert_row(row)?;
            }
            Ok(())
        })
    }

    pub fn insert_column(&mut self) -> Result<()> {
        self.record_undoable(|state| {
            if let Some(doc) = &mut state.document {
                let column = state
                    .selection
                    .top_left_cell()
                    .column
                    .saturating_add(1)
                    .min(doc.column_count());
                doc.insert_column(column)?;
            }
            Ok(())
        })
    }

    pub fn clear_selection_content(&mut self) -> Result<()> {
        self.record_undoable(|state| {
            let selection = state.selection.clone();
            if let Some(doc) = &mut state.document {
                if let Selection::Cells { cells, .. } = &selection {
                    let row_count = doc.row_count() + header_row_count(doc);
                    let column_count = doc.column_count();
                    for cell in cells {
                        if cell.row < row_count && cell.column < column_count {
                            set_grid_value(doc, cell.row, cell.column, String::new())?;
                        }
                    }
                    return Ok(());
                }

                let Some((top, left, bottom, right)) = selection_bounds(
                    &selection,
                    doc.row_count() + header_row_count(doc),
                    doc.column_count(),
                ) else {
                    return Ok(());
                };
                for row in top..=bottom {
                    for column in left..=right {
                        set_grid_value(doc, row, column, String::new())?;
                    }
                }
            }
            Ok(())
        })
    }

    pub fn delete_selection(&mut self) -> Result<()> {
        if !matches!(
            self.selection,
            Selection::Row { .. } | Selection::Column { .. }
        ) {
            return self.clear_selection_content();
        }
        self.record_undoable(|state| {
            if let Some(doc) = &mut state.document {
                match state.selection.clone() {
                    Selection::Row { anchor, focus } => {
                        let offset = header_row_count(doc);
                        let start = anchor.min(focus).saturating_sub(offset);
                        let end = (anchor.max(focus) + 1)
                            .saturating_sub(offset)
                            .min(doc.row_count());
                        for row in (start..end).rev() {
                            doc.delete_row(row)?;
                        }
                    }
                    Selection::Column { anchor, focus } => {
                        let end = anchor.max(focus).saturating_add(1).min(doc.column_count());
                        for column in (anchor.min(focus)..end).rev() {
                            doc.delete_column(column)?;
                        }
                    }
                    _ => unreachable!(),
                }
            }
            Ok(())
        })
    }

    pub fn sort_active_column(&mut self, direction: SortDirection) -> Result<()> {
        self.record_undoable(|state| {
            let column = state.selection.active_cell().column;
            if let Some(doc) = &mut state.document {
                if column < doc.column_count() {
                    doc.sort_by(vec![SortKey { column, direction }])?;
                }
            }
            Ok(())
        })
    }

    pub fn apply_sort_filter_rules(
        &mut self,
        sort_keys: Vec<SortKey>,
        filter_rules: Vec<FilterRule>,
    ) -> Result<()> {
        self.record_undoable(move |state| {
            if let Some(doc) = &mut state.document {
                doc.set_filter_rules(filter_rules)?;
                doc.sort_by(sort_keys)?;
            }
            state.filter_text.clear();
            Ok(())
        })
    }

    pub fn filter_active_column_contains(&mut self, needle: String) -> Result<()> {
        self.record_undoable(move |state| {
            let column = state.selection.active_cell().column;
            state.filter_text = needle.clone();
            if let Some(doc) = &mut state.document {
                let filter = if needle.is_empty() {
                    None
                } else {
                    Some(ColumnFilter::Contains(needle))
                };
                doc.set_filter(column, filter)?;
            }
            Ok(())
        })
    }

    pub(crate) fn clear_filters(&mut self) -> Result<()> {
        self.record_undoable(|state| {
            if let Some(doc) = &mut state.document {
                doc.set_filter_rules(Vec::new())?;
            }
            state.filter_text.clear();
            Ok(())
        })
    }

    pub fn move_active_row(&mut self, delta: isize) -> Result<()> {
        self.record_undoable(|state| {
            let active = state.selection.active_cell();
            if let Some(doc) = &mut state.document {
                let offset = header_row_count(doc);
                let Some(row) = active.row.checked_sub(offset) else {
                    return Ok(());
                };
                let to = row
                    .saturating_add_signed(delta)
                    .min(doc.row_count().saturating_sub(1));
                if row < doc.row_count() && to != row {
                    doc.reorder_row(row, to)?;
                    state.select_cell(to + offset, active.column);
                }
            }
            Ok(())
        })
    }

    pub fn move_active_column(&mut self, delta: isize) -> Result<()> {
        self.record_undoable(|state| {
            let active = state.selection.active_cell();
            if let Some(doc) = &mut state.document {
                let to = active
                    .column
                    .saturating_add_signed(delta)
                    .min(doc.column_count().saturating_sub(1));
                if active.column < doc.column_count() && to != active.column {
                    doc.reorder_column(active.column, to)?;
                    state.select_cell(active.row, to);
                }
            }
            Ok(())
        })
    }

    pub fn reorder_column(&mut self, from: usize, to: usize) -> Result<()> {
        self.record_undoable(|state| {
            if let Some(doc) = &mut state.document {
                doc.reorder_column(from, to)?;
            }
            Ok(())
        })
    }
}

/// Selection updates. These never touch the document, so they are not undoable.
#[allow(dead_code)]
impl EditableState {
    pub fn move_selection(&mut self, rows: isize, columns: isize, extending: bool) {
        let GridBounds {
            rows: row_limit,
            columns: column_limit,
        } = self.grid_bounds();
        if extending {
            self.selection
                .extend_by(rows, columns, row_limit, column_limit);
        } else {
            self.selection
                .move_by(rows, columns, row_limit, column_limit);
        }
    }

    pub fn select_cell(&mut self, row: usize, column: usize) {
        self.selection = Selection::single_cell(Cell { row, column });
    }

    pub fn toggle_cell_selection(&mut self, row: usize, column: usize) -> bool {
        self.selection.toggle_cell(Cell { row, column })
    }

    pub fn set_cell_selection(&mut self, row: usize, column: usize, selected: bool) {
        self.selection
            .set_cell_selected(Cell { row, column }, selected);
    }

    pub fn select_cell_range_to(&mut self, row: usize, column: usize) {
        self.selection.select_rect_to(Cell { row, column });
    }

    pub fn select_cell_range_from(&mut self, anchor: Cell, row: usize, column: usize) {
        self.selection = Selection::single_cell(anchor);
        self.selection.select_rect_to(Cell { row, column });
    }

    pub fn set_cell_range_selection(&mut self, row: usize, column: usize, selected: bool) {
        let anchor = self.selection.anchor_cell();
        self.selection
            .set_rect_selected(anchor, Cell { row, column }, selected);
    }

    pub fn set_cell_range_selection_from(
        &mut self,
        anchor: Cell,
        row: usize,
        column: usize,
        selected: bool,
    ) {
        self.selection
            .set_rect_selected(anchor, Cell { row, column }, selected);
    }

    pub fn select_row(&mut self, row: usize) {
        self.selection = Selection::Row {
            anchor: row,
            focus: row,
        };
    }

    pub fn select_row_range_to(&mut self, row: usize) {
        match &mut self.selection {
            Selection::Row { focus, .. } => *focus = row,
            _ => self.select_row(row),
        }
    }

    pub fn select_column(&mut self, column: usize) {
        self.selection = Selection::Column {
            anchor: column,
            focus: column,
        };
    }
}

fn blank_csv_bytes(records: usize, columns: usize, delimiter: u8) -> Vec<u8> {
    let delimiter = delimiter as char;
    let record = delimiter.to_string().repeat(columns.saturating_sub(1));
    (0..records)
        .map(|_| record.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes()
}

fn header_row_count(doc: &CsvDocument) -> usize {
    usize::from(doc.headers().is_some())
}

fn grid_value(doc: &CsvDocument, row: usize, column: usize) -> Option<String> {
    if let Some(row) = row.checked_sub(header_row_count(doc)) {
        doc.cell(row, column)
    } else {
        (column < doc.column_count()).then(|| doc.header(column).unwrap_or_default().to_owned())
    }
}

fn set_grid_value(doc: &mut CsvDocument, row: usize, column: usize, value: String) -> Result<()> {
    if let Some(row) = row.checked_sub(header_row_count(doc)) {
        doc.set_cell(row, column, value)
    } else {
        doc.set_header(column, value)
    }
}

/// The inclusive `(top, left, bottom, right)` bounding box of `selection`,
/// clamped to the document, or `None` when the document is empty.
fn selection_bounds(
    selection: &Selection,
    row_count: usize,
    column_count: usize,
) -> Option<(usize, usize, usize, usize)> {
    if row_count == 0 || column_count == 0 {
        return None;
    }

    match selection {
        Selection::Cells { active, cells, .. } => {
            let mut iter = cells
                .iter()
                .copied()
                .filter(|cell| cell.row < row_count && cell.column < column_count);
            let first = iter.next().or_else(|| {
                (active.row < row_count && active.column < column_count).then_some(*active)
            })?;
            let mut top = first.row;
            let mut bottom = first.row;
            let mut left = first.column;
            let mut right = first.column;
            for cell in iter {
                top = top.min(cell.row);
                bottom = bottom.max(cell.row);
                left = left.min(cell.column);
                right = right.max(cell.column);
            }
            Some((top, left, bottom, right))
        }
        Selection::Cell(rect) => {
            let (top, left, bottom, right) = rect.bounds();
            (top < row_count && left < column_count).then_some((
                top,
                left,
                bottom.min(row_count - 1),
                right.min(column_count - 1),
            ))
        }
        Selection::Row { anchor, focus } => {
            let top = (*anchor).min(*focus);
            (top < row_count).then_some((
                top,
                0,
                (*anchor).max(*focus).min(row_count - 1),
                column_count - 1,
            ))
        }
        Selection::Column { anchor, focus } => {
            let left = (*anchor).min(*focus);
            (left < column_count).then_some((
                0,
                left,
                row_count - 1,
                (*anchor).max(*focus).min(column_count - 1),
            ))
        }
        Selection::All => Some((0, 0, row_count - 1, column_count - 1)),
    }
}

/// Truncate `value` to `width` display characters, adding an ellipsis and
/// left-padding the result to exactly `width`.
fn fit(value: &str, width: usize) -> String {
    let mut chars = value.chars();
    let mut out = String::new();
    for _ in 0..width {
        match chars.next() {
            Some(ch) => out.push(ch),
            None => break,
        }
    }
    if chars.next().is_some() && width > 1 {
        out.pop();
        out.push_str("...");
    }
    format!("{out:width$}")
}

fn edit_stats_text(stats: editable_csv_core::EditStats, dirty: bool) -> String {
    if !dirty {
        return String::new();
    }

    let mut changes = Vec::new();
    if stats.edited_cells > 0 {
        changes.push(format!(
            "{} {}",
            stats.edited_cells,
            plural("cell", stats.edited_cells)
        ));
    }
    if stats.inserted_rows > 0 {
        changes.push(format!(
            "+{} {}",
            stats.inserted_rows,
            plural("row", stats.inserted_rows)
        ));
    }
    if stats.deleted_rows > 0 {
        changes.push(format!(
            "-{} {}",
            stats.deleted_rows,
            plural("row", stats.deleted_rows)
        ));
    }
    if stats.inserted_columns > 0 {
        changes.push(format!(
            "+{} {}",
            stats.inserted_columns,
            plural("column", stats.inserted_columns)
        ));
    }
    if stats.deleted_columns > 0 {
        changes.push(format!(
            "-{} {}",
            stats.deleted_columns,
            plural("column", stats.deleted_columns)
        ));
    }

    if changes.is_empty() {
        " - edited".to_string()
    } else {
        format!(" - edited: {}", changes.join(", "))
    }
}

fn plural(word: &str, count: usize) -> &'static str {
    match (word, count == 1) {
        ("cell", true) => "cell",
        ("cell", false) => "cells",
        ("row", true) => "row",
        ("row", false) => "rows",
        ("column", true) => "column",
        ("column", false) => "columns",
        _ => "items",
    }
}

/// Spreadsheet-style column name for a zero-based index (0 -> A, 26 -> AA).
fn spreadsheet_column_name(mut column: usize) -> String {
    let mut name = String::new();
    loop {
        let rem = column % 26;
        name.insert(0, (b'A' + rem as u8) as char);
        if column < 26 {
            break;
        }
        column = column / 26 - 1;
    }
    name
}

#[cfg(test)]
mod tests {
    use super::stats::SelectionStat;
    use super::*;
    use editable_csv_core::OpenOptions;

    fn state_with_sample() -> EditableState {
        let mut state = EditableState::default();
        state.document = Some(
            CsvDocument::from_bytes(
                b"name,age\nAda,36\nGrace,85\nAlan,41\n".to_vec(),
                OpenOptions::default(),
            )
            .unwrap(),
        );
        state.select_cell(1, 0);
        state
    }

    #[test]
    fn open_path_detects_separator_and_save_round_trips_it() {
        let path = std::env::temp_dir().join(format!(
            "editable-semicolon-roundtrip-{}.csv",
            std::process::id()
        ));
        std::fs::write(&path, "name;amount\nAda;1,23\nGrace;4,56").unwrap();

        let mut state = EditableState::default();
        state.open_path(&path).unwrap();
        assert_eq!(
            state.selection,
            Selection::single_cell(Cell { row: 1, column: 0 })
        );
        assert_eq!(state.import_settings().delimiter, b';');
        assert_eq!(state.document.as_ref().unwrap().column_count(), 2);
        assert_eq!(state.document.as_ref().unwrap().cell(0, 1).unwrap(), "1,23");

        state.select_cell(1, 0);
        state.set_cell("Augusta").unwrap();
        state.save(None).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "name;amount\nAugusta;1,23\nGrace;4,56"
        );

        let mut reopened = EditableState::default();
        reopened.open_path(&path).unwrap();
        assert_eq!(reopened.import_settings().delimiter, b';');
        assert_eq!(
            reopened.document.as_ref().unwrap().cell(0, 0).unwrap(),
            "Augusta"
        );
        assert_eq!(
            reopened.document.as_ref().unwrap().cell(0, 1).unwrap(),
            "1,23"
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn undo_and_redo_cell_edit() {
        let mut state = state_with_sample();
        state.select_cell(1, 0);

        state.set_cell("Augusta").unwrap();
        assert_eq!(
            state.document.as_ref().unwrap().cell(0, 0).unwrap(),
            "Augusta"
        );
        assert!(state.can_undo());
        assert!(!state.can_redo());

        assert!(state.undo());
        assert_eq!(state.document.as_ref().unwrap().cell(0, 0).unwrap(), "Ada");
        assert!(state.can_redo());

        assert!(state.redo());
        assert_eq!(
            state.document.as_ref().unwrap().cell(0, 0).unwrap(),
            "Augusta"
        );
    }

    #[test]
    fn undo_history_is_capped_at_ten_entries() {
        let mut state = state_with_sample();
        state.select_cell(1, 0);

        for idx in 0..12 {
            state.set_cell(format!("name-{idx}")).unwrap();
        }

        let mut undos = 0;
        while state.undo() {
            undos += 1;
        }

        assert_eq!(undos, 10);
        assert_eq!(
            state.document.as_ref().unwrap().cell(0, 0).unwrap(),
            "name-1"
        );
    }

    #[test]
    fn new_edit_after_undo_clears_redo() {
        let mut state = state_with_sample();
        state.select_cell(1, 0);

        state.set_cell("first").unwrap();
        state.set_cell("second").unwrap();
        assert!(state.undo());
        assert!(state.can_redo());

        state.set_cell("third").unwrap();
        assert!(!state.can_redo());
        assert_eq!(
            state.document.as_ref().unwrap().cell(0, 0).unwrap(),
            "third"
        );
    }

    #[test]
    fn opens_blank_untitled_document_for_direct_launch() {
        let mut state = EditableState::default();
        state.open_blank().unwrap();

        let doc = state.document.as_ref().unwrap();
        assert!(!state.import_settings().first_row_is_header);
        assert_eq!(state.title(), "Untitled.csv");
        assert_eq!(
            state.selection,
            Selection::single_cell(Cell { row: 0, column: 0 })
        );
        assert_eq!(doc.row_count(), BLANK_DOCUMENT_ROWS);
        assert_eq!(doc.column_count(), BLANK_DOCUMENT_COLUMNS);
        assert_eq!(doc.cell(0, 0).unwrap(), "");
    }

    #[test]
    fn typing_at_an_existing_tables_edge_adds_a_row_and_column_in_one_edit() {
        let mut state = state_with_sample();
        state.select_cell(3, 1);
        state.move_selection(1, 0, false);
        state.move_selection(0, 1, false);
        assert_eq!(state.selection.active_cell(), Cell { row: 4, column: 2 });

        state.set_cell("").unwrap();
        assert!(!state.document.as_ref().unwrap().is_dirty());
        assert!(!state.can_undo());

        state.set_cell("new").unwrap();
        let doc = state.document.as_ref().unwrap();
        assert_eq!((doc.row_count(), doc.column_count()), (4, 3));
        assert_eq!(doc.cell(3, 2).as_deref(), Some("new"));
        assert_eq!(doc.cell(2, 1).as_deref(), Some("41"));
        assert!(state.undo());
        let doc = state.document.as_ref().unwrap();
        assert_eq!((doc.row_count(), doc.column_count()), (3, 2));
        assert!(!doc.is_dirty());
        assert!(!state.can_undo());
        assert!(state.redo());
        assert_eq!(
            state.document.as_ref().unwrap().cell(3, 2).as_deref(),
            Some("new")
        );
    }

    #[test]
    fn virtual_cells_do_not_copy_clear_or_delete_adjacent_data() {
        let mut state = state_with_sample();
        state.select_cell(3, 1);
        state.move_selection(0, 1, false);
        assert!(state.clipboard_text().is_none());
        state.clear_selection_content().unwrap();
        state.delete_selection().unwrap();

        state.select_row(4);
        assert!(state.clipboard_text().is_none());
        assert!(state.selection_stats().is_empty());
        state.delete_selection().unwrap();

        state.select_column(2);
        assert!(state.clipboard_text().is_none());
        assert!(state.selection_stats().is_empty());
        state.delete_selection().unwrap();

        let doc = state.document.as_ref().unwrap();
        assert_eq!((doc.row_count(), doc.column_count()), (3, 2));
        assert_eq!(doc.cell(2, 1).as_deref(), Some("41"));
        assert!(!doc.is_dirty());
    }

    #[test]
    fn blank_document_can_grow_past_its_initial_grid() {
        let mut state = EditableState::default();
        state.open_blank().unwrap();
        state.move_selection(25, 10, false);
        state.set_cell("first value").unwrap();
        state.move_selection(1, 0, false);
        state.set_cell("next row").unwrap();

        let doc = state.document.as_ref().unwrap();
        assert_eq!(doc.cell(25, 10).as_deref(), Some("first value"));
        assert_eq!(doc.cell(26, 10).as_deref(), Some("next row"));
    }

    #[test]
    fn blank_document_starts_fresh_after_opening_with_skipped_rows() {
        let mut state = EditableState {
            import_settings: ImportSettings {
                skip_rows: usize::MAX,
                ..ImportSettings::default()
            },
            ..EditableState::default()
        };
        state.open_blank().unwrap();

        let doc = state.document.as_ref().unwrap();
        assert_eq!(state.import_settings().skip_rows, 0);
        assert_eq!(doc.row_count(), BLANK_DOCUMENT_ROWS);
        assert_eq!(doc.column_count(), BLANK_DOCUMENT_COLUMNS);
    }

    #[test]
    fn unchanged_formatting_preserves_disk_backed_edits_selection_and_history() {
        let mut state = EditableState::default();
        state
            .open_path(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../assets/samples/basic.csv"
            ))
            .unwrap();
        state.filter_active_column_contains("Visi".into()).unwrap();
        state.select_cell(1, 1);
        state.set_cell("kept").unwrap();
        let selection = state.selection.clone();

        assert!(!state
            .apply_import_settings(state.import_settings())
            .unwrap());

        let doc = state.document.as_ref().unwrap();
        assert!(doc.is_dirty());
        assert_eq!(doc.cell(0, 1).as_deref(), Some("kept"));
        assert_eq!(doc.filter_rules().len(), 1);
        assert_eq!(state.selection, selection);
        assert!(state.undo());
        assert_eq!(
            state.document.as_ref().unwrap().cell(0, 1).as_deref(),
            Some("Apple II")
        );
    }

    #[test]
    fn changed_formatting_waits_for_disk_backed_edits_to_be_saved() {
        let mut state = EditableState::default();
        state
            .open_path(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../assets/samples/basic.csv"
            ))
            .unwrap();
        state.set_cell("kept").unwrap();
        let current = state.import_settings();
        let draft = ImportSettings {
            first_row_is_header: false,
            ..current
        };

        let error = state.apply_import_settings(draft).unwrap_err();

        assert!(error.contains("save your edits"));
        assert_eq!(state.import_settings(), current);
        let doc = state.document.as_ref().unwrap();
        assert!(doc.is_dirty());
        assert_eq!(doc.header(0), Some("name"));
        assert_eq!(doc.cell(0, 0).as_deref(), Some("kept"));
        assert!(state.undo());

        assert!(state.apply_import_settings(draft).unwrap());
        let doc = state.document.as_ref().unwrap();
        assert_eq!(doc.header(0), None);
        assert_eq!(doc.cell(0, 0).as_deref(), Some("name"));
    }

    #[test]
    fn header_toggle_preserves_edited_untitled_rows() {
        let mut state = EditableState::default();
        state.open_blank().unwrap();
        state.select_cell(0, 0);
        state.set_cell("kept").unwrap();

        state
            .apply_import_settings(ImportSettings {
                first_row_is_header: true,
                ..state.import_settings()
            })
            .unwrap();

        let doc = state.document.as_ref().unwrap();
        assert!(doc.is_dirty());
        assert_eq!(doc.header(0), Some("kept"));
        assert_eq!(doc.cell(0, 0).unwrap(), "");

        state
            .apply_import_settings(ImportSettings {
                first_row_is_header: false,
                ..state.import_settings()
            })
            .unwrap();

        let doc = state.document.as_ref().unwrap();
        assert!(doc.is_dirty());
        assert_eq!(doc.cell(0, 0).unwrap(), "kept");
    }

    #[test]
    fn status_text_only_shows_nonzero_edit_counts() {
        let mut state = state_with_sample();
        state.select_cell(1, 0);
        state.set_cell("Augusta").unwrap();

        assert_eq!(state.status_text(), "3 rows x 2 columns - edited: 1 cell");
    }

    #[test]
    fn numeric_selection_stats_include_summary_values() {
        let mut state = EditableState::default();
        state.document = Some(
            CsvDocument::from_bytes(b"a,b,c\n1,2,\n3,4,5\n".to_vec(), OpenOptions::default())
                .unwrap(),
        );
        state.selection = Selection::single_cell(Cell { row: 1, column: 0 });
        state.selection.select_rect_to(Cell { row: 2, column: 2 });

        assert_eq!(
            state
                .selection_stats()
                .iter()
                .map(SelectionStat::display_text)
                .collect::<Vec<_>>(),
            [
                "Values: 5",
                "Blanks: 1",
                "Distinct: 5",
                "Total: 6",
                "Minimum: 1",
                "Average: 3",
                "Median: 3",
                "Maximum: 5",
                "Summary: 15",
            ]
            .map(String::from)
            .to_vec()
        );
    }

    #[test]
    fn mixed_selection_stats_use_blank_counts() {
        let mut state = state_with_sample();
        state.selection = Selection::single_cell(Cell { row: 1, column: 0 });
        state.selection.select_rect_to(Cell { row: 2, column: 1 });

        assert_eq!(
            state
                .selection_stats()
                .iter()
                .map(SelectionStat::display_text)
                .collect::<Vec<_>>(),
            ["Values: 4", "Blanks: 0", "Distinct: 4", "Total: 4"]
                .map(String::from)
                .to_vec()
        );
    }

    #[test]
    fn selected_text_is_tabular_text_from_selection_bounds() {
        let mut state = state_with_sample();
        state.selection = Selection::single_cell(Cell { row: 1, column: 0 });
        state.selection.select_rect_to(Cell { row: 2, column: 1 });

        assert_eq!(state.clipboard_text().unwrap().0, "Ada\t36\nGrace\t85");
    }

    #[test]
    fn clear_selection_content_keeps_rows_and_columns() {
        let mut state = state_with_sample();
        state.select_column(0);

        state.clear_selection_content().unwrap();

        let doc = state.document.as_ref().unwrap();
        assert_eq!(doc.row_count(), 3);
        assert_eq!(doc.column_count(), 2);
        assert_eq!(doc.cell(0, 0).unwrap(), "");
        assert_eq!(doc.cell(1, 0).unwrap(), "");
        assert_eq!(doc.cell(2, 0).unwrap(), "");
        assert_eq!(doc.cell(0, 1).unwrap(), "36");
    }

    #[test]
    fn insert_column_uses_top_left_selected_cell() {
        let mut state = state_with_sample();
        state.select_cell_range_from(Cell { row: 3, column: 1 }, 2, 0);

        state.insert_column().unwrap();

        let doc = state.document.as_ref().unwrap();
        assert_eq!(doc.column_count(), 3);
        assert_eq!(doc.cell(0, 0).unwrap(), "Ada");
        assert_eq!(doc.cell(0, 1).unwrap(), "");
        assert_eq!(doc.cell(0, 2).unwrap(), "36");
    }

    #[test]
    fn insert_row_uses_top_left_selected_cell() {
        let mut state = state_with_sample();
        state.select_cell_range_from(Cell { row: 3, column: 1 }, 2, 0);

        state.insert_row().unwrap();

        let doc = state.document.as_ref().unwrap();
        assert_eq!(doc.row_count(), 4);
        assert_eq!(doc.cell(0, 0).unwrap(), "Ada");
        assert_eq!(doc.cell(1, 0).unwrap(), "Grace");
        assert_eq!(doc.cell(2, 0).unwrap(), "");
        assert_eq!(doc.cell(3, 0).unwrap(), "Alan");
    }

    #[test]
    fn find_matches_searches_visible_cells_case_insensitively() {
        let state = state_with_sample();

        assert_eq!(
            state.find_matches("a"),
            vec![
                Cell { row: 0, column: 0 },
                Cell { row: 1, column: 0 },
                Cell { row: 2, column: 0 },
            ]
        );
        assert_eq!(state.find_matches("85"), vec![Cell { row: 1, column: 1 }]);
        assert!(state.find_matches("").is_empty());
    }

    #[test]
    fn header_edit_is_undoable_and_saves_in_column_order() {
        let path =
            std::env::temp_dir().join(format!("editable-headers-{}.csv", std::process::id()));
        std::fs::write(&path, "name,amount\nAda,1").unwrap();
        let mut state = EditableState::default();
        state.open_path(&path).unwrap();

        state.reorder_column(0, 1).unwrap();
        state.select_cell(0, 1);
        state.set_cell("Last, First").unwrap();
        assert_eq!(state.editable_header(1), Some("Last, First"));
        assert!(state.undo());
        assert_eq!(state.editable_header(1), Some("name"));
        assert!(state.redo());
        state.save(None).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "amount,\"Last, First\"\n1,Ada"
        );
        assert_eq!(state.editable_header(1), Some("Last, First"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn header_and_body_use_the_same_range_and_clipboard_operations() {
        let mut state = state_with_sample();
        state.move_selection(-1, 0, false);
        state.move_selection(1, 1, true);
        assert_eq!(state.clipboard_text().unwrap().0, "name\tage\nAda\t36");

        state.clear_selection_content().unwrap();
        assert_eq!(state.grid_value(0, 0).as_deref(), Some(""));
        assert_eq!(state.grid_value(1, 1).as_deref(), Some(""));
        assert_eq!(state.grid_value(2, 1).as_deref(), Some("85"));
        assert!(state.undo());

        state
            .paste_text("person\tyears\nAugusta\t37", true)
            .unwrap();
        assert_eq!(state.grid_value(0, 0).as_deref(), Some("person"));
        assert_eq!(state.grid_value(0, 1).as_deref(), Some("years"));
        assert_eq!(state.grid_value(1, 0).as_deref(), Some("Augusta"));
        assert_eq!(state.grid_value(1, 1).as_deref(), Some("37"));
        assert_eq!(state.grid_value(2, 1).as_deref(), Some("85"));
    }

    #[test]
    fn typing_in_the_blank_header_adds_only_a_column() {
        let mut state = state_with_sample();
        state.select_cell(0, 2);
        state.set_cell("City").unwrap();
        let doc = state.document.as_ref().unwrap();
        assert_eq!((doc.row_count(), doc.column_count()), (3, 3));
        assert_eq!(doc.header(2), Some("City"));
        assert!(state.undo());
        assert_eq!(state.document.as_ref().unwrap().column_count(), 2);
    }
}
