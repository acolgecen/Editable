use crate::dialect::detect_dialect;
use crate::parser::{decode_field, encode_field, parse_records};
use crate::{CsvDialect, CsvError, RecordIndex, Result};
use memmap2::Mmap;
use rayon::prelude::*;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellCoord {
    pub row: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenOptions {
    pub first_row_is_header: bool,
    pub skip_rows: usize,
    pub delimiter: Option<u8>,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            first_row_is_header: true,
            skip_rows: 0,
            delimiter: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortKey {
    pub column: usize,
    pub direction: SortDirection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnFilter {
    Contains(String),
    Equals(String),
    Empty,
    NotEmpty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterOperator {
    Contains,
    DoesNotContain,
    Equals,
    DoesNotEqual,
    StartsWith,
    EndsWith,
    GreaterThan,
    GreaterThanOrEqual,
    LessThan,
    LessThanOrEqual,
    IsEmpty,
    IsNotEmpty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterRule {
    pub column: usize,
    pub operator: FilterOperator,
    pub value: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EditStats {
    pub edited_cells: usize,
    pub inserted_rows: usize,
    pub deleted_rows: usize,
    pub inserted_columns: usize,
    pub deleted_columns: usize,
}

enum Source {
    Mmap(Mmap),
    Bytes(Vec<u8>),
}

impl Source {
    fn bytes(&self) -> &[u8] {
        match self {
            Source::Mmap(map) => map,
            Source::Bytes(bytes) => bytes,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct HeaderRow {
    values: Vec<String>,
    explicit_blanks: HashSet<usize>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct CsvDocumentSnapshot {
    row_order: Arc<Vec<usize>>,
    filtered_rows: Option<Arc<Vec<usize>>>,
    headers: Option<Arc<HeaderRow>>,
    column_order: Vec<usize>,
    inserted_rows: usize,
    inserted_columns: usize,
    deleted_rows: HashSet<usize>,
    deleted_columns: HashSet<usize>,
    edits: HashMap<CellCoord, String>,
    filters: Vec<FilterRule>,
    sort_keys: Vec<SortKey>,
    dirty: bool,
}

#[derive(Clone)]
pub struct CsvDocument {
    path: Option<PathBuf>,
    source: Arc<Source>,
    dialect: CsvDialect,
    records: Arc<[RecordIndex]>,
    skipped_rows: Vec<Vec<String>>,
    data_rows: Arc<[usize]>,
    row_order: Arc<Vec<usize>>,
    filtered_rows: Option<Arc<Vec<usize>>>,
    headers: Option<Arc<HeaderRow>>,
    column_order: Vec<usize>,
    inserted_rows: usize,
    inserted_columns: usize,
    deleted_rows: HashSet<usize>,
    deleted_columns: HashSet<usize>,
    edits: HashMap<CellCoord, String>,
    filters: Vec<FilterRule>,
    sort_keys: Vec<SortKey>,
    dirty: bool,
}

impl CsvDocument {
    pub fn open(path: impl AsRef<Path>, options: OpenOptions) -> Result<Self> {
        let path = path.as_ref();
        let file = File::open(path)?;
        let mmap = unsafe { Mmap::map(&file)? };
        Self::from_source(Some(path.to_path_buf()), Source::Mmap(mmap), options)
    }

    pub fn from_bytes(bytes: Vec<u8>, options: OpenOptions) -> Result<Self> {
        Self::from_source(None, Source::Bytes(bytes), options)
    }

    fn from_source(path: Option<PathBuf>, source: Source, options: OpenOptions) -> Result<Self> {
        let mut dialect = detect_dialect(source.bytes());
        if let Some(delimiter) = options.delimiter {
            dialect.delimiter = delimiter;
        }
        let records = parse_records(source.bytes(), dialect)?;
        let first_data_record = options
            .skip_rows
            .saturating_add(usize::from(options.first_row_is_header));
        let skipped_rows = records
            .iter()
            .take(options.skip_rows)
            .map(|record| read_record(source.bytes(), record, dialect))
            .collect::<Vec<_>>();
        let data_rows = (first_data_record..records.len()).collect::<Vec<_>>();
        let row_order = (0..data_rows.len()).collect();
        let headers = if options.first_row_is_header && options.skip_rows < records.len() {
            let record = &records[options.skip_rows];
            let values = read_record(source.bytes(), record, dialect);
            let explicit_blanks = record
                .fields
                .iter()
                .zip(&values)
                .enumerate()
                .filter_map(|(column, (field, value))| {
                    (field.quoted && value.is_empty()).then_some(column)
                })
                .collect();
            Some(Arc::new(HeaderRow {
                values,
                explicit_blanks,
            }))
        } else {
            None
        };
        let column_count = records
            .iter()
            .skip(options.skip_rows)
            .map(|record| record.fields.len())
            .max()
            .unwrap_or(0);

        Ok(Self {
            path,
            source: Arc::new(source),
            dialect,
            records: records.into(),
            skipped_rows,
            data_rows: data_rows.into(),
            row_order: Arc::new(row_order),
            filtered_rows: None,
            headers,
            column_order: (0..column_count).collect(),
            inserted_rows: 0,
            inserted_columns: 0,
            deleted_rows: HashSet::new(),
            deleted_columns: HashSet::new(),
            edits: HashMap::new(),
            filters: Vec::new(),
            sort_keys: Vec::new(),
            dirty: false,
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn dialect(&self) -> CsvDialect {
        self.dialect
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn set_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
    }

    pub fn headers(&self) -> Option<&[String]> {
        self.headers
            .as_ref()
            .map(|headers| headers.values.as_slice())
    }

    pub fn header(&self, column: usize) -> Option<&str> {
        let real_column = self.real_column(column)?;
        self.headers()
            .and_then(|headers| headers.get(real_column))
            .map(String::as_str)
    }

    pub fn set_header(&mut self, column: usize, value: String) -> Result<()> {
        let real_column = self
            .real_column(column)
            .ok_or(CsvError::InvalidColumn { column })?;
        let headers = self.headers.as_mut().ok_or(CsvError::MissingHeader)?;
        if headers.values.get(real_column).map_or("", String::as_str) == value {
            return Ok(());
        }
        let headers = Arc::make_mut(headers);
        if real_column >= headers.values.len() {
            headers.values.resize(real_column + 1, String::new());
        }
        if value.is_empty() {
            headers.explicit_blanks.insert(real_column);
        } else {
            headers.explicit_blanks.remove(&real_column);
        }
        headers.values[real_column] = value;
        self.dirty = true;
        Ok(())
    }

    pub fn row_count(&self) -> usize {
        self.visible_rows().len()
    }

    pub fn total_row_count(&self) -> usize {
        self.row_order.len()
    }

    pub fn column_count(&self) -> usize {
        if self.deleted_columns.is_empty() {
            return self.column_order.len();
        }
        self.column_order
            .iter()
            .filter(|column| !self.deleted_columns.contains(column))
            .count()
    }

    pub fn edit_stats(&self) -> EditStats {
        EditStats {
            edited_cells: self.edits.len(),
            inserted_rows: self.inserted_rows,
            deleted_rows: self.deleted_rows.len(),
            inserted_columns: self.inserted_columns,
            deleted_columns: self.deleted_columns.len(),
        }
    }

    pub fn snapshot(&self) -> CsvDocumentSnapshot {
        CsvDocumentSnapshot {
            row_order: self.row_order.clone(),
            filtered_rows: self.filtered_rows.clone(),
            headers: self.headers.clone(),
            column_order: self.column_order.clone(),
            inserted_rows: self.inserted_rows,
            inserted_columns: self.inserted_columns,
            deleted_rows: self.deleted_rows.clone(),
            deleted_columns: self.deleted_columns.clone(),
            edits: self.edits.clone(),
            filters: self.filters.clone(),
            sort_keys: self.sort_keys.clone(),
            dirty: self.dirty,
        }
    }

    pub fn restore_snapshot(&mut self, snapshot: CsvDocumentSnapshot) {
        self.row_order = snapshot.row_order;
        self.filtered_rows = snapshot.filtered_rows;
        self.headers = snapshot.headers;
        self.column_order = snapshot.column_order;
        self.inserted_rows = snapshot.inserted_rows;
        self.inserted_columns = snapshot.inserted_columns;
        self.deleted_rows = snapshot.deleted_rows;
        self.deleted_columns = snapshot.deleted_columns;
        self.edits = snapshot.edits;
        self.filters = snapshot.filters;
        self.sort_keys = snapshot.sort_keys;
        self.dirty = snapshot.dirty;
    }

    pub fn cell(&self, row: usize, column: usize) -> Option<String> {
        let real_column = self.real_column(column)?;
        let storage_row = self.storage_row(row)?;
        Some(self.cell_from_storage_row(storage_row, real_column))
    }

    pub fn row_cells(&self, row: usize) -> impl Iterator<Item = String> + '_ {
        self.storage_row(row)
            .into_iter()
            .flat_map(move |storage_row| {
                self.column_order
                    .iter()
                    .copied()
                    .filter(|column| !self.deleted_columns.contains(column))
                    .map(move |column| self.cell_from_storage_row(storage_row, column))
            })
    }

    fn cell_from_storage_row(&self, storage_row: usize, real_column: usize) -> String {
        if let Some(value) = self.edits.get(&CellCoord {
            row: storage_row,
            column: real_column,
        }) {
            return value.clone();
        }

        self.cell_from_data_row(storage_row, real_column)
    }

    pub fn set_cell(&mut self, row: usize, column: usize, value: impl Into<String>) -> Result<()> {
        let real_column = self
            .real_column(column)
            .ok_or(CsvError::InvalidColumn { column })?;
        let storage_row = self.storage_row(row).ok_or(CsvError::InvalidRow { row })?;
        self.edits.insert(
            CellCoord {
                row: storage_row,
                column: real_column,
            },
            value.into(),
        );
        self.dirty = true;
        Ok(())
    }

    pub fn insert_row(&mut self, at: usize) -> Result<()> {
        if at > self.row_count() {
            return Err(CsvError::InvalidRow { row: at });
        }
        let storage_row = self.data_rows.len() + self.inserted_rows;
        self.inserted_rows += 1;
        let order_index = self.row_order_index(at).unwrap_or(self.row_order.len());
        Arc::make_mut(&mut self.row_order).insert(order_index, storage_row);
        if let Some(rows) = &mut self.filtered_rows {
            Arc::make_mut(rows).insert(at, storage_row);
        }
        self.dirty = true;
        Ok(())
    }

    pub fn delete_row(&mut self, row: usize) -> Result<()> {
        let index = self
            .row_order_index(row)
            .ok_or(CsvError::InvalidRow { row })?;
        let row_order = Arc::make_mut(&mut self.row_order);
        let storage_row = row_order.remove(index);
        let filtered_rows = self.filtered_rows.as_mut().map(Arc::make_mut);
        if let Some(rows) = filtered_rows {
            rows.remove(row);
        }
        if self.inserted_row_index(storage_row).is_some() {
            self.inserted_rows -= 1;
            let filtered_row_ids = self.filtered_rows.as_mut().map(Arc::make_mut);
            for row in Arc::make_mut(&mut self.row_order)
                .iter_mut()
                .chain(filtered_row_ids.into_iter().flatten())
            {
                if *row > storage_row {
                    *row -= 1;
                }
            }
            self.shift_inserted_row_edits_after_delete(storage_row);
        } else {
            self.deleted_rows.insert(storage_row);
        }
        self.dirty = true;
        Ok(())
    }

    pub fn insert_column(&mut self, at: usize) -> Result<()> {
        if at > self.column_count() {
            return Err(CsvError::InvalidColumn { column: at });
        }
        let new_column = self
            .column_order
            .iter()
            .copied()
            .max()
            .map(|column| column + 1)
            .unwrap_or(0);
        let order_index = self
            .column_order
            .iter()
            .enumerate()
            .filter(|(_, column)| !self.deleted_columns.contains(column))
            .nth(at)
            .map_or(self.column_order.len(), |(index, _)| index);
        self.column_order.insert(order_index, new_column);
        self.inserted_columns += 1;
        self.dirty = true;
        Ok(())
    }

    pub fn delete_column(&mut self, column: usize) -> Result<()> {
        let real_column = self
            .real_column(column)
            .ok_or(CsvError::InvalidColumn { column })?;
        self.deleted_columns.insert(real_column);
        self.dirty = true;
        Ok(())
    }

    pub fn reorder_row(&mut self, from: usize, to: usize) -> Result<()> {
        let from_idx = self
            .row_order_index(from)
            .ok_or(CsvError::InvalidReorder { from, to })?;
        let to_idx = self
            .row_order_index(to)
            .ok_or(CsvError::InvalidReorder { from, to })?;
        let row_order = Arc::make_mut(&mut self.row_order);
        let row = row_order.remove(from_idx);
        row_order.insert(to_idx, row);
        if let Some(rows) = &mut self.filtered_rows {
            let rows = Arc::make_mut(rows);
            let row = rows.remove(from);
            rows.insert(to, row);
        }
        self.dirty = true;
        Ok(())
    }

    pub fn reorder_column(&mut self, from: usize, to: usize) -> Result<()> {
        if from >= self.column_order.len() || to >= self.column_order.len() {
            return Err(CsvError::InvalidReorder { from, to });
        }
        let column = self.column_order.remove(from);
        self.column_order.insert(to, column);
        self.dirty = true;
        Ok(())
    }

    pub fn set_filter(&mut self, column: usize, filter: Option<ColumnFilter>) -> Result<()> {
        let real_column = self
            .real_column(column)
            .ok_or(CsvError::InvalidColumn { column })?;
        self.filters.retain(|rule| rule.column != real_column);
        if let Some(filter) = filter {
            self.filters.push(legacy_filter_rule(real_column, filter));
        }
        self.refresh_filtered_rows();
        Ok(())
    }

    pub fn set_filter_rules(&mut self, rules: Vec<FilterRule>) -> Result<()> {
        let mut real_rules = Vec::with_capacity(rules.len());
        for rule in rules {
            let Some(real_column) = self.real_column(rule.column) else {
                return Err(CsvError::InvalidColumn {
                    column: rule.column,
                });
            };
            real_rules.push(FilterRule {
                column: real_column,
                ..rule
            });
        }
        self.filters = real_rules;
        self.refresh_filtered_rows();
        Ok(())
    }

    pub fn filter_rules(&self) -> Vec<FilterRule> {
        self.filters
            .iter()
            .filter_map(|rule| {
                self.visible_column(rule.column).map(|column| FilterRule {
                    column,
                    operator: rule.operator,
                    value: rule.value.clone(),
                })
            })
            .collect()
    }

    pub fn sort_by(&mut self, keys: Vec<SortKey>) -> Result<()> {
        let mut real_keys = Vec::with_capacity(keys.len());
        for key in keys {
            let Some(real_column) = self.real_column(key.column) else {
                return Err(CsvError::InvalidColumn { column: key.column });
            };
            real_keys.push(SortKey {
                column: real_column,
                direction: key.direction,
            });
        }
        if !real_keys.is_empty() || !self.sort_keys.is_empty() {
            self.sort_keys = real_keys;
            self.refresh_sort_order();
            self.refresh_filtered_rows();
        }
        Ok(())
    }

    pub fn sort_keys(&self) -> Vec<SortKey> {
        self.sort_keys
            .iter()
            .filter_map(|key| {
                self.visible_column(key.column).map(|column| SortKey {
                    column,
                    direction: key.direction,
                })
            })
            .collect()
    }

    pub fn save_to(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let bytes = self.to_csv_bytes();
        let target =
            if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
                fs::canonicalize(path)?
            } else {
                path.to_path_buf()
            };
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(&bytes)?;
        temporary.flush()?;
        if let Ok(metadata) = fs::metadata(&target) {
            temporary
                .as_file()
                .set_permissions(metadata.permissions())?;
        }
        temporary.as_file().sync_all()?;
        temporary.persist(&target).map_err(|error| error.error)?;
        self.rebase_saved_bytes(path.to_path_buf(), bytes)?;
        self.dirty = false;
        Ok(())
    }

    fn rebase_saved_bytes(&mut self, path: PathBuf, bytes: Vec<u8>) -> Result<()> {
        let filters = self.filter_rules();
        let sort_keys = self.sort_keys();
        let mut saved = Self::from_source(
            Some(path),
            Source::Bytes(bytes),
            OpenOptions {
                first_row_is_header: self.headers.is_some(),
                skip_rows: self.skipped_rows.len(),
                delimiter: Some(self.dialect.delimiter),
            },
        )?;

        saved.filters = filters
            .into_iter()
            .filter_map(|rule| {
                saved.real_column(rule.column).map(|column| FilterRule {
                    column,
                    operator: rule.operator,
                    value: rule.value,
                })
            })
            .collect();
        saved.sort_keys = sort_keys
            .into_iter()
            .filter_map(|key| {
                saved.real_column(key.column).map(|column| SortKey {
                    column,
                    direction: key.direction,
                })
            })
            .collect();
        if !saved.sort_keys.is_empty() {
            saved.refresh_sort_order();
        }
        saved.refresh_filtered_rows();

        *self = saved;
        Ok(())
    }

    pub fn to_csv_bytes(&self) -> Vec<u8> {
        self.to_csv_bytes_with_dialect(self.dialect, true)
    }

    pub fn to_csv_bytes_with_delimiter(&self, delimiter: u8) -> Vec<u8> {
        let mut dialect = self.dialect;
        dialect.delimiter = delimiter;
        self.to_csv_bytes_with_dialect(dialect, true)
    }

    pub fn to_csv_bytes_with_delimiter_untrimmed(&self, delimiter: u8) -> Vec<u8> {
        let mut dialect = self.dialect;
        dialect.delimiter = delimiter;
        self.to_csv_bytes_with_dialect(dialect, false)
    }

    fn to_csv_bytes_with_dialect(&self, dialect: CsvDialect, trim_empty_edges: bool) -> Vec<u8> {
        let columns: Vec<_> = self
            .column_order
            .iter()
            .copied()
            .filter(|column| !self.deleted_columns.contains(column))
            .collect();
        let data_rows = self
            .row_order
            .iter()
            .map(|&row| {
                columns
                    .iter()
                    .map(|&column| self.cell_from_storage_row(row, column))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let retained_data_rows = if trim_empty_edges {
            retained_row_count(&data_rows)
        } else {
            data_rows.len()
        };
        let retained_columns = if trim_empty_edges {
            retained_column_count(self, &data_rows[..retained_data_rows])
        } else {
            columns.len()
        };

        let mut records = Vec::new();
        records.extend(self.skipped_rows.iter().cloned());
        let header_index = records.len();
        if let Some(headers) = &self.headers {
            if retained_columns > 0 || !trim_empty_edges {
                let visible_headers = columns
                    .iter()
                    .take(retained_columns)
                    .map(|&column| headers.values.get(column).cloned().unwrap_or_default())
                    .collect::<Vec<_>>();
                records.push(visible_headers);
            }
        }
        records.extend(
            data_rows
                .iter()
                .take(retained_data_rows)
                .map(|row| trimmed_record(row, retained_columns)),
        );

        let mut out = String::new();
        for (idx, record) in records.iter().enumerate() {
            let headers = self.headers.as_ref().filter(|_| idx == header_index);
            write_record(
                &mut out,
                record.iter().enumerate().map(|(column, value)| {
                    let quote_empty = headers.is_some_and(|headers| {
                        columns
                            .get(column)
                            .is_some_and(|id| headers.explicit_blanks.contains(id))
                    });
                    (value.as_str(), quote_empty)
                }),
                dialect,
            );
            if idx + 1 < records.len() {
                out.push_str(dialect.line_ending.as_str());
            }
        }
        out.into_bytes()
    }

    fn refresh_sort_order(&mut self) {
        let mut rows = (0..self.data_rows.len())
            .filter(|row| !self.deleted_rows.contains(row))
            .collect::<Vec<_>>();

        rows.extend(
            self.row_order
                .iter()
                .copied()
                .filter(|row| self.inserted_row_index(*row).is_some()),
        );
        if !self.sort_keys.is_empty() {
            rows.par_sort_by(|left, right| self.compare_rows(*left, *right, &self.sort_keys));
        }
        self.row_order = Arc::new(rows);
    }

    fn refresh_filtered_rows(&mut self) {
        self.filtered_rows = (!self.filters.is_empty()).then(|| {
            Arc::new(
                self.row_order
                    .iter()
                    .copied()
                    .filter(|row| self.row_matches_filters(*row))
                    .collect(),
            )
        });
    }

    fn visible_rows(&self) -> &[usize] {
        self.filtered_rows.as_deref().unwrap_or(&self.row_order)
    }

    fn storage_row(&self, visible_row: usize) -> Option<usize> {
        self.visible_rows().get(visible_row).copied()
    }

    fn inserted_row_index(&self, storage_row: usize) -> Option<usize> {
        let inserted = storage_row.checked_sub(self.data_rows.len())?;
        (inserted < self.inserted_rows).then_some(inserted)
    }

    fn row_order_index(&self, visible_row: usize) -> Option<usize> {
        let storage_row = self.storage_row(visible_row)?;
        if self.filtered_rows.is_some() {
            self.row_order.iter().position(|row| *row == storage_row)
        } else {
            Some(visible_row)
        }
    }

    fn shift_inserted_row_edits_after_delete(&mut self, deleted_storage_row: usize) {
        self.edits = self
            .edits
            .drain()
            .filter_map(|(mut coord, value)| {
                if coord.row == deleted_storage_row {
                    None
                } else {
                    if coord.row > deleted_storage_row {
                        coord.row -= 1;
                    }
                    Some((coord, value))
                }
            })
            .collect();
    }

    fn row_matches_filters(&self, storage_row: usize) -> bool {
        self.filters.iter().all(|rule| {
            let value = self.cell_from_storage_row(storage_row, rule.column);
            rule_matches_value(rule, &value)
        })
    }

    fn compare_rows(&self, left: usize, right: usize, keys: &[SortKey]) -> Ordering {
        for key in keys {
            let left_value = self.cell_from_storage_row(left, key.column);
            let right_value = self.cell_from_storage_row(right, key.column);
            let left_null = left_value.is_empty();
            let right_null = right_value.is_empty();
            let ordering = match (left_null, right_null) {
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (true, true) => Ordering::Equal,
                (false, false) => naturalish_cmp(&left_value, &right_value),
            };
            if ordering != Ordering::Equal && (left_null || right_null) {
                return ordering;
            }
            let ordering = match key.direction {
                SortDirection::Ascending => ordering,
                SortDirection::Descending => ordering.reverse(),
            };
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        left.cmp(&right)
    }

    fn cell_from_data_row(&self, data_row: usize, column: usize) -> String {
        let Some(record_idx) = self.data_rows.get(data_row).copied() else {
            return String::new();
        };
        let Some(record) = self.records.get(record_idx) else {
            return String::new();
        };
        record
            .fields
            .get(column)
            .map(|field| decode_field(self.source.bytes(), *field, self.dialect))
            .unwrap_or_default()
    }

    fn real_column(&self, visible_column: usize) -> Option<usize> {
        if self.deleted_columns.is_empty() {
            return self.column_order.get(visible_column).copied();
        }
        self.column_order
            .iter()
            .copied()
            .filter(|column| !self.deleted_columns.contains(column))
            .nth(visible_column)
    }

    pub fn column_id(&self, visible_column: usize) -> Option<usize> {
        self.real_column(visible_column)
    }

    fn visible_column(&self, real_column: usize) -> Option<usize> {
        self.column_order
            .iter()
            .copied()
            .filter(|column| !self.deleted_columns.contains(column))
            .position(|column| column == real_column)
    }
}

fn legacy_filter_rule(column: usize, filter: ColumnFilter) -> FilterRule {
    match filter {
        ColumnFilter::Contains(value) => FilterRule {
            column,
            operator: FilterOperator::Contains,
            value,
        },
        ColumnFilter::Equals(value) => FilterRule {
            column,
            operator: FilterOperator::Equals,
            value,
        },
        ColumnFilter::Empty => FilterRule {
            column,
            operator: FilterOperator::IsEmpty,
            value: String::new(),
        },
        ColumnFilter::NotEmpty => FilterRule {
            column,
            operator: FilterOperator::IsNotEmpty,
            value: String::new(),
        },
    }
}

fn rule_matches_value(rule: &FilterRule, value: &str) -> bool {
    match rule.operator {
        FilterOperator::IsEmpty => value.is_empty(),
        FilterOperator::IsNotEmpty => !value.is_empty(),
        FilterOperator::Contains => {
            text_match(rule, value, |value, pattern| value.contains(pattern))
        }
        FilterOperator::DoesNotContain => {
            !text_match(rule, value, |value, pattern| value.contains(pattern))
        }
        FilterOperator::Equals => text_match(rule, value, |value, pattern| value == pattern),
        FilterOperator::DoesNotEqual => !text_match(rule, value, |value, pattern| value == pattern),
        FilterOperator::StartsWith => {
            text_match(rule, value, |value, pattern| value.starts_with(pattern))
        }
        FilterOperator::EndsWith => {
            text_match(rule, value, |value, pattern| value.ends_with(pattern))
        }
        FilterOperator::GreaterThan => {
            compare_filter_value(value, &rule.value) == Some(Ordering::Greater)
        }
        FilterOperator::GreaterThanOrEqual => matches!(
            compare_filter_value(value, &rule.value),
            Some(Ordering::Greater | Ordering::Equal)
        ),
        FilterOperator::LessThan => {
            compare_filter_value(value, &rule.value) == Some(Ordering::Less)
        }
        FilterOperator::LessThanOrEqual => matches!(
            compare_filter_value(value, &rule.value),
            Some(Ordering::Less | Ordering::Equal)
        ),
    }
}

fn text_match(rule: &FilterRule, value: &str, plain: impl Fn(&str, &str) -> bool) -> bool {
    plain(value, &rule.value)
}

fn compare_filter_value(value: &str, expected: &str) -> Option<Ordering> {
    match (parse_number(value), parse_number(expected)) {
        (Some(value), Some(expected)) => value.partial_cmp(&expected),
        (None, None) => Some(value.to_lowercase().cmp(&expected.to_lowercase())),
        _ => None,
    }
}

fn read_record(bytes: &[u8], record: &RecordIndex, dialect: CsvDialect) -> Vec<String> {
    record
        .fields
        .iter()
        .map(|field| decode_field(bytes, *field, dialect))
        .collect()
}

fn write_record<'a>(
    out: &mut String,
    values: impl Iterator<Item = (&'a str, bool)>,
    dialect: CsvDialect,
) {
    for (idx, (value, quote_empty)) in values.enumerate() {
        if idx > 0 {
            out.push(dialect.delimiter as char);
        }
        if quote_empty {
            let quote = dialect.quote as char;
            out.push(quote);
            out.push(quote);
        } else {
            out.push_str(&encode_field(value, dialect));
        }
    }
}

fn retained_row_count(rows: &[Vec<String>]) -> usize {
    rows.iter()
        .rposition(|row| row.iter().any(|value| !value.is_empty()))
        .map(|index| index + 1)
        .unwrap_or(0)
}

fn retained_column_count(document: &CsvDocument, rows: &[Vec<String>]) -> usize {
    let header_count = document.headers.as_ref().map_or(0, |headers| {
        (0..document.column_count())
            .rposition(|column| {
                document.real_column(column).is_some_and(|real| {
                    headers.explicit_blanks.contains(&real)
                        || headers
                            .values
                            .get(real)
                            .is_some_and(|value| !value.is_empty())
                })
            })
            .map(|column| column + 1)
            .unwrap_or(0)
    });
    let row_count = rows
        .iter()
        .filter_map(|row| {
            row.iter()
                .rposition(|value| !value.is_empty())
                .map(|column| column + 1)
        })
        .max()
        .unwrap_or(0);
    header_count.max(row_count)
}

fn trimmed_record(row: &[String], retained_columns: usize) -> Vec<String> {
    row.iter()
        .take(retained_columns)
        .cloned()
        .collect::<Vec<_>>()
}

fn naturalish_cmp(left: &str, right: &str) -> Ordering {
    match (parse_number(left), parse_number(right)) {
        (Some(left), Some(right)) => left.partial_cmp(&right).unwrap_or(Ordering::Equal),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => left.to_lowercase().cmp(&right.to_lowercase()),
    }
}

fn parse_number(value: &str) -> Option<f64> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_with_header_and_skip_rows() {
        let doc = CsvDocument::from_bytes(
            b"metadata\nname,age\nAda,36\nGrace,85\n".to_vec(),
            OpenOptions {
                first_row_is_header: true,
                skip_rows: 1,
                ..OpenOptions::default()
            },
        )
        .unwrap();
        let headers = doc.headers().unwrap();
        assert_eq!(headers[0], "name");
        assert_eq!(headers[1], "age");
        assert_eq!(doc.row_count(), 2);
        assert_eq!(doc.cell(0, 0).unwrap(), "Ada");
    }

    #[test]
    fn edits_and_saves_with_quotes() {
        let mut doc =
            CsvDocument::from_bytes(b"name,note\nAda,ok\n".to_vec(), OpenOptions::default())
                .unwrap();
        doc.set_cell(0, 1, "hello, \"world\"").unwrap();
        let text = String::from_utf8(doc.to_csv_bytes()).unwrap();
        assert_eq!(text, "name,note\nAda,\"hello, \"\"world\"\"\"");
    }

    #[test]
    fn save_clears_dirty_state() {
        let mut doc =
            CsvDocument::from_bytes(b"name,note\nAda,ok\n".to_vec(), OpenOptions::default())
                .unwrap();
        doc.set_cell(0, 1, "saved").unwrap();
        assert!(doc.is_dirty());

        let path = std::env::temp_dir().join(format!(
            "editable-save-clears-dirty-{}.csv",
            std::process::id()
        ));
        doc.save_to(&path).unwrap();

        assert!(!doc.is_dirty());
        assert_eq!(doc.path(), Some(path.as_path()));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "name,note\nAda,saved"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn save_rebases_in_memory_document_to_written_bytes() {
        let path =
            std::env::temp_dir().join(format!("editable-save-rebase-{}.csv", std::process::id()));
        std::fs::write(&path, "first,second\ncell1,cell2").unwrap();

        let mut doc = CsvDocument::open(&path, OpenOptions::default()).unwrap();
        doc.set_cell(0, 1, "updated").unwrap();
        doc.save_to(&path).unwrap();

        assert!(!doc.is_dirty());
        assert_eq!(doc.edit_stats().edited_cells, 0);
        assert_eq!(doc.cell(0, 0).unwrap(), "cell1");
        assert_eq!(doc.cell(0, 1).unwrap(), "updated");
        assert_eq!(
            String::from_utf8(doc.to_csv_bytes()).unwrap(),
            std::fs::read_to_string(&path).unwrap()
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn saving_leaves_existing_readers_on_the_original_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("document.csv");
        fs::write(&path, b"name,status\nAda,old").unwrap();
        let mut doc = CsvDocument::open(&path, OpenOptions::default()).unwrap();
        let reader = doc.clone();
        doc.set_cell(0, 1, "new").unwrap();
        doc.save_to(&path).unwrap();

        assert_eq!(reader.cell(0, 1).as_deref(), Some("old"));
        assert_eq!(doc.cell(0, 1).as_deref(), Some("new"));
        assert_eq!(fs::read(&path).unwrap(), b"name,status\nAda,new");
    }

    #[test]
    fn save_keeps_hidden_rows_and_applies_explicit_row_changes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("filtered.csv");
        std::fs::write(
            &path,
            "name,status\nAda,keep\nGrace,hide\nAlan,keep\nKatherine,keep\nEdsger,hide",
        )
        .unwrap();
        let mut doc = CsvDocument::open(&path, OpenOptions::default()).unwrap();
        doc.reorder_row(2, 0).unwrap();
        doc.set_filter(1, Some(ColumnFilter::Equals("keep".into())))
            .unwrap();
        assert_eq!(doc.row_count(), 3);
        assert_eq!(doc.cell(0, 0).as_deref(), Some("Alan"));

        doc.set_cell(0, 0, "Edited").unwrap();
        doc.insert_row(1).unwrap();
        doc.set_cell(1, 0, "Inserted").unwrap();
        doc.set_cell(1, 1, "keep").unwrap();
        doc.delete_row(3).unwrap();
        doc.save_to(&path).unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "name,status\nEdited,keep\nInserted,keep\nAda,keep\nGrace,hide\nEdsger,hide"
        );
        assert_eq!(doc.row_count(), 3);
        doc.set_filter(1, None).unwrap();
        assert_eq!(doc.row_count(), 5);
        assert_eq!(doc.cell(3, 0).as_deref(), Some("Grace"));
        assert_eq!(doc.cell(4, 0).as_deref(), Some("Edsger"));
    }

    #[test]
    fn filters_and_sorts() {
        let mut doc = CsvDocument::from_bytes(
            b"name,age\nB,2\nA,10\nC,1\n".to_vec(),
            OpenOptions::default(),
        )
        .unwrap();
        doc.set_filter(1, Some(ColumnFilter::NotEmpty)).unwrap();
        doc.sort_by(vec![SortKey {
            column: 1,
            direction: SortDirection::Ascending,
        }])
        .unwrap();
        assert_eq!(doc.cell(0, 0).unwrap(), "C");
        assert_eq!(doc.cell(2, 0).unwrap(), "A");
    }

    #[test]
    fn mixed_values_sort_consistently_in_both_directions() {
        for values in [["2", "10", "15x"], ["10", "15x", "2"], ["15x", "2", "10"]] {
            let input = format!("value\n{}", values.join("\n"));
            let mut doc =
                CsvDocument::from_bytes(input.into_bytes(), OpenOptions::default()).unwrap();
            for (direction, expected) in [
                (SortDirection::Ascending, ["2", "10", "15x"]),
                (SortDirection::Descending, ["15x", "10", "2"]),
            ] {
                doc.sort_by(vec![SortKey {
                    column: 0,
                    direction,
                }])
                .unwrap();
                let actual: Vec<_> = (0..doc.row_count())
                    .map(|row| doc.cell(row, 0).unwrap())
                    .collect();
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn reapplying_a_filter_reads_pending_edits_and_insertions() {
        let mut doc = CsvDocument::from_bytes(
            b"id,status\n1,Open\n2,Paid\n3,Open".to_vec(),
            OpenOptions::default(),
        )
        .unwrap();
        let filter = FilterRule {
            column: 1,
            operator: FilterOperator::Equals,
            value: "Open".into(),
        };
        doc.set_filter_rules(vec![filter.clone()]).unwrap();
        doc.set_cell(0, 1, "Paid").unwrap();
        doc.insert_row(1).unwrap();
        doc.set_cell(1, 0, "4").unwrap();
        doc.set_cell(1, 1, "Open").unwrap();
        assert_eq!(doc.cell(0, 1).as_deref(), Some("Paid"));

        doc.set_filter_rules(vec![filter.clone()]).unwrap();
        assert_eq!(doc.row_count(), 2);
        assert_eq!(doc.cell(0, 0).as_deref(), Some("4"));
        assert_eq!(doc.cell(1, 0).as_deref(), Some("3"));

        doc.set_cell(0, 1, "Paid").unwrap();
        doc.set_filter_rules(vec![filter]).unwrap();
        assert_eq!(doc.row_count(), 1);
        assert_eq!(doc.cell(0, 0).as_deref(), Some("3"));
        doc.set_filter_rules(Vec::new()).unwrap();
        assert_eq!(doc.row_count(), 4);
    }

    #[test]
    fn sorting_reads_pending_edits_and_insertions() {
        let mut doc =
            CsvDocument::from_bytes(b"id,amount\n1,5\n2,10".to_vec(), OpenOptions::default())
                .unwrap();
        doc.set_cell(0, 1, "15").unwrap();
        doc.insert_row(2).unwrap();
        doc.set_cell(2, 0, "3").unwrap();
        doc.set_cell(2, 1, "7").unwrap();
        doc.sort_by(vec![SortKey {
            column: 1,
            direction: SortDirection::Ascending,
        }])
        .unwrap();
        let actual: Vec<_> = (0..doc.row_count())
            .map(|row| doc.cell(row, 0).unwrap())
            .collect();
        assert_eq!(actual, ["3", "2", "1"]);
    }

    #[test]
    fn empty_values_sort_last_in_both_directions() {
        let mut doc = CsvDocument::from_bytes(
            b"name,score\nBlank,\nLow,1\nHigh,9\n".to_vec(),
            OpenOptions::default(),
        )
        .unwrap();
        doc.sort_by(vec![SortKey {
            column: 1,
            direction: SortDirection::Ascending,
        }])
        .unwrap();
        assert_eq!(doc.cell(0, 0).unwrap(), "Low");
        assert_eq!(doc.cell(2, 0).unwrap(), "Blank");

        doc.sort_by(vec![SortKey {
            column: 1,
            direction: SortDirection::Descending,
        }])
        .unwrap();
        assert_eq!(doc.cell(0, 0).unwrap(), "High");
        assert_eq!(doc.cell(2, 0).unwrap(), "Blank");
    }

    #[test]
    fn multiple_filter_rules_can_use_text_and_comparisons() {
        let mut doc = CsvDocument::from_bytes(
            b"name,age\nAda,36\nGrace,85\nAlan,41\n".to_vec(),
            OpenOptions::default(),
        )
        .unwrap();
        doc.set_filter_rules(vec![
            FilterRule {
                column: 0,
                operator: FilterOperator::StartsWith,
                value: "A".to_string(),
            },
            FilterRule {
                column: 1,
                operator: FilterOperator::GreaterThan,
                value: "40".to_string(),
            },
        ])
        .unwrap();
        assert_eq!(doc.row_count(), 1);
        assert_eq!(doc.cell(0, 0).unwrap(), "Alan");
    }

    #[test]
    fn custom_delimiter_and_dot_decimal_numbers_drive_comparisons() {
        let mut doc = CsvDocument::from_bytes(
            b"name;amount\nSmall;1.25\nLarge;10.5\n".to_vec(),
            OpenOptions {
                delimiter: Some(b';'),
                ..OpenOptions::default()
            },
        )
        .unwrap();

        assert_eq!(doc.cell(0, 1).unwrap(), "1.25");
        doc.set_filter_rules(vec![FilterRule {
            column: 1,
            operator: FilterOperator::GreaterThan,
            value: "2.0".to_string(),
        }])
        .unwrap();
        assert_eq!(doc.cell(0, 0).unwrap(), "Large");

        let text = String::from_utf8(doc.to_csv_bytes()).unwrap();
        assert_eq!(text, "name;amount\nSmall;1.25\nLarge;10.5");
    }

    #[test]
    fn comma_decimal_values_remain_text_not_locale_numbers() {
        let mut doc = CsvDocument::from_bytes(
            b"name;amount\nSmall;1,25\nLarge;10,5\n".to_vec(),
            OpenOptions {
                delimiter: Some(b';'),
                ..OpenOptions::default()
            },
        )
        .unwrap();

        doc.set_filter_rules(vec![FilterRule {
            column: 1,
            operator: FilterOperator::GreaterThan,
            value: "2.0".to_string(),
        }])
        .unwrap();

        assert_eq!(doc.row_count(), 0);
        assert_eq!(
            doc.to_csv_bytes_with_delimiter_untrimmed(b'\t'),
            b"name\tamount\nSmall\t1,25\nLarge\t10,5"
        );
    }

    #[test]
    fn default_open_options_auto_detect_delimiter_before_saving() {
        let mut doc = CsvDocument::from_bytes(
            b"name;amount\nAda;1,23\nGrace;4,56\n".to_vec(),
            OpenOptions::default(),
        )
        .unwrap();

        assert_eq!(doc.dialect().delimiter, b';');
        assert_eq!(doc.column_count(), 2);
        assert_eq!(doc.cell(0, 0).unwrap(), "Ada");
        assert_eq!(doc.cell(0, 1).unwrap(), "1,23");

        doc.set_cell(0, 0, "Augusta").unwrap();
        let text = String::from_utf8(doc.to_csv_bytes()).unwrap();
        assert_eq!(text, "name;amount\nAugusta;1,23\nGrace;4,56");
    }

    #[test]
    fn row_and_column_operations() {
        let mut doc =
            CsvDocument::from_bytes(b"a,b\n1,2\n3,4\n".to_vec(), OpenOptions::default()).unwrap();
        doc.reorder_row(1, 0).unwrap();
        assert_eq!(doc.cell(0, 0).unwrap(), "3");
        doc.reorder_column(1, 0).unwrap();
        assert_eq!(doc.cell(0, 0).unwrap(), "4");
        doc.delete_row(0).unwrap();
        assert_eq!(doc.row_count(), 1);
    }

    #[test]
    fn insert_row_uses_visible_position() {
        let mut doc = CsvDocument::from_bytes(
            b"name,age\nAda,36\nGrace,85\nAlan,41\n".to_vec(),
            OpenOptions::default(),
        )
        .unwrap();

        doc.insert_row(1).unwrap();
        doc.set_cell(1, 0, "Inserted").unwrap();

        assert_eq!(doc.row_count(), 4);
        assert_eq!(doc.cell(0, 0).unwrap(), "Ada");
        assert_eq!(doc.cell(1, 0).unwrap(), "Inserted");
        assert_eq!(doc.cell(2, 0).unwrap(), "Grace");
        assert_eq!(doc.cell(3, 0).unwrap(), "Alan");
    }

    #[test]
    fn saves_visible_column_order_and_skipped_rows() {
        let mut doc = CsvDocument::from_bytes(
            b"generated by tool\nname,year\nVisiCalc,1979\nExcel,1985\n".to_vec(),
            OpenOptions {
                first_row_is_header: true,
                skip_rows: 1,
                ..OpenOptions::default()
            },
        )
        .unwrap();
        doc.reorder_column(1, 0).unwrap();
        doc.delete_row(0).unwrap();
        let text = String::from_utf8(doc.to_csv_bytes()).unwrap();
        assert_eq!(text, "generated by tool\nyear,name\n1985,Excel");
    }

    #[test]
    fn saving_trims_trailing_empty_rows_and_columns() {
        let doc = CsvDocument::from_bytes(
            b"name,year,,\nAda,1843,,\n,,,\n".to_vec(),
            OpenOptions::default(),
        )
        .unwrap();

        let text = String::from_utf8(doc.to_csv_bytes()).unwrap();
        assert_eq!(text, "name,year\nAda,1843");
    }

    #[test]
    fn clearing_the_only_header_preserves_an_empty_header_record_across_saves() {
        let mut doc = CsvDocument::from_bytes(b"name".to_vec(), OpenOptions::default()).unwrap();
        doc.set_header(0, String::new()).unwrap();
        let bytes = doc.to_csv_bytes();
        assert_eq!(bytes, b"\"\"");
        let reopened = CsvDocument::from_bytes(bytes, OpenOptions::default()).unwrap();
        assert_eq!(reopened.header(0), Some(""));
        assert_eq!(reopened.to_csv_bytes(), b"\"\"");
    }

    #[test]
    fn saving_preserves_empty_rows_and_columns_inside_data() {
        let doc = CsvDocument::from_bytes(
            b"name,,year,\nAda,,1843,\n,,,\nGrace,,1952,\n,,,\n".to_vec(),
            OpenOptions::default(),
        )
        .unwrap();

        let text = String::from_utf8(doc.to_csv_bytes()).unwrap();
        assert_eq!(text, "name,,year\nAda,,1843\n,,\nGrace,,1952");
    }

    #[test]
    fn edits_follow_rows_after_sorting() {
        let mut doc =
            CsvDocument::from_bytes(b"name,age\nB,2\nA,10\n".to_vec(), OpenOptions::default())
                .unwrap();
        doc.set_cell(0, 0, "Bee").unwrap();
        doc.sort_by(vec![SortKey {
            column: 1,
            direction: SortDirection::Descending,
        }])
        .unwrap();
        assert_eq!(doc.cell(1, 0).unwrap(), "Bee");
    }
}
