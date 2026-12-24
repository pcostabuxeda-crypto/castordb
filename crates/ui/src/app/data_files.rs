//! Workspace-local DuckDB file browser. Use private query ids so previews do
//! not replace editor results or write file paths to query history.
mod combine;
#[cfg(test)]
mod tests;
mod view;

use super::{App, ConnectionState, Event, Message, QueryId, QueryTab, Request, Task};
use castordb_core::{types::quote_identifier, DriverKind, Page, Value};
use combine::Combined;
use iced::widget::text_editor;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const SAMPLE: usize = 50;
const VISIBLE_COLUMNS: usize = 24;

#[derive(Clone, Debug)]
pub enum Action {
    Open,
    Close,
    Pick,
    Add(Vec<PathBuf>),
    Select(usize),
    Remove(usize),
    /// Ticks a file for combining.
    Mark(usize, bool),
    MarkAll(bool),
    /// Opens the ticked files as one dataset.
    Combine,
    /// Adds or removes the source file column.
    Origin(bool),
    Preview,
    Analyze,
    Stop,
    Columns(bool),
    Toggle(usize, bool),
    All(bool),
    Query,
}

pub fn message(action: Action) -> Message {
    Message::DataFiles(action)
}

pub fn available(state: &ConnectionState, read_only: bool) -> bool {
    !read_only
        && matches!(
            state,
            ConnectionState::Connected {
                kind: DriverKind::DuckDb,
                ..
            }
        )
}

fn reader(path: &Path) -> Option<&'static str> {
    if path.extension()?.eq_ignore_ascii_case("csv") {
        Some("read_csv_auto")
    } else {
        super::data_reader(path)
    }
}

// DuckDB expands glob patterns even inside SQL literals. Select only the
// specific local file the user chose, never a set of matching paths.
fn literal(path: &Path) -> Result<String, String> {
    let path = path.to_str().ok_or("Choose a file with a UTF-8 path.")?;
    if path.contains(['*', '?', '[', '\0'])
        || path.contains("://")
        || path.starts_with(r"\\")
        || path.starts_with("//")
    {
        return Err("Choose a local file without wildcard characters in its path.".into());
    }
    Ok(format!("'{}'", path.replace('\'', "''")))
}

fn relation(path: &Path) -> Result<String, String> {
    let reader = reader(path).ok_or("Choose a Parquet, CSV or JSON file.")?;
    Ok(format!("{reader}({})", literal(path)?))
}

/// The cause alone. DuckDB adds the query text and advice such as enabling
/// `union_by_name`, which combining already does.
fn reason(error: &str) -> &str {
    error.split("\n\n").next().unwrap_or(error).trim()
}

struct Field {
    name: String,
    data_type: String,
    selected: bool,
    stats: Option<Stats>,
}

struct Stats {
    min: String,
    max: String,
    unique: String,
    nulls: String,
    mean: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scan {
    /// Reads each file's columns before combining them.
    Schemas,
    Preview,
    Statistics,
}

#[derive(Default)]
pub(super) struct Browser {
    pub(super) open: bool,
    paths: Vec<PathBuf>,
    active: usize,
    marked: HashSet<PathBuf>,
    /// The dataset on screen, instead of the active file.
    combined: Option<Combined>,
    differences: Vec<String>,
    /// Columns left out of the query, kept while the source file column changes.
    hidden: HashSet<String>,
    fields: Vec<Field>,
    sample: Vec<Vec<Option<String>>>,
    columns_view: bool,
    total: Option<u64>,
    pending: Option<(QueryId, Scan)>,
    error: Option<String>,
}

impl Browser {
    fn active_path(&self) -> Option<&Path> {
        self.paths.get(self.active).map(PathBuf::as_path)
    }

    fn marked_paths(&self) -> Vec<PathBuf> {
        let marked = self.paths.iter().filter(|p| self.marked.contains(*p));
        marked.cloned().collect()
    }

    fn scan_sql(&self, scan: Scan) -> Result<Option<String>, String> {
        if let Some(combined) = &self.combined {
            return Ok(Some(match scan {
                Scan::Schemas => combined.schemas_sql()?,
                Scan::Preview => combined.preview_sql()?,
                Scan::Statistics => format!(
                    "SUMMARIZE SELECT {} FROM {}",
                    combined.projection(None),
                    combined.relation()?
                ),
            }));
        }
        let Some(path) = self.active_path() else {
            return Ok(None);
        };
        let source = relation(path)?;
        Ok(Some(if scan == Scan::Statistics {
            format!("SUMMARIZE SELECT * FROM {source}")
        } else {
            format!("SELECT * FROM {source} LIMIT {SAMPLE}")
        }))
    }

    fn query(&self) -> Option<String> {
        let names: Vec<_> = self
            .fields
            .iter()
            .filter(|f| f.selected)
            .map(|f| f.name.as_str())
            .collect();
        if names.is_empty() {
            return None;
        }
        let names = (names.len() < self.fields.len()).then_some(names);
        let (projection, source) = if let Some(combined) = &self.combined {
            (combined.projection(names.as_deref()), combined.relation().ok()?)
        } else {
            let projection = names.map_or_else(
                || "*".into(),
                |names| {
                    let names: Vec<_> = names.into_iter().map(quote_identifier).collect();
                    names.join(", ")
                },
            );
            (projection, relation(self.active_path()?).ok()?)
        };
        Some(format!("SELECT {projection}\nFROM {source}\nLIMIT 1000;"))
    }

    fn reset_preview(&mut self) {
        if let Some(combined) = &mut self.combined {
            combined.schemas.clear();
        }
        self.differences.clear();
        self.hidden.clear();
        self.clear_rows();
    }

    fn compare(&mut self) {
        if let Some(combined) = &self.combined {
            self.differences = combined.differences(&self.fields);
        }
    }

    fn clear_rows(&mut self) {
        self.fields.clear();
        self.sample.clear();
        self.total = None;
        self.error = None;
    }

    fn preview(&mut self, page: &Page) {
        if self.fields.is_empty() {
            self.fields = page
                .columns
                .iter()
                .map(|c| Field {
                    name: c.name.clone(),
                    data_type: c.type_name.clone(),
                    selected: !self.hidden.contains(&c.name),
                    stats: None,
                })
                .collect();
        }
        for row in page.rows.iter().take(SAMPLE.saturating_sub(self.sample.len())) {
            self.sample.push(
                row.iter()
                    .take(VISIBLE_COLUMNS)
                    .map(|v| (!v.is_null()).then(|| v.preview(45).into_owned()))
                    .collect(),
            );
        }
    }

    // Match by column name rather than position. A file may change between
    // opening the preview and requesting a full scan.
    fn summary(&mut self, page: &Page) -> Result<(), String> {
        let index = |name: &str| {
            page.columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("Missing {name} in the DuckDB summary."))
        };
        let [name, kind, count, min, max, unique, nulls, mean] = [
            "column_name",
            "column_type",
            "count",
            "min",
            "max",
            "approx_unique",
            "null_percentage",
            "avg",
        ]
        .map(index);
        let (name, kind, count, min, max, unique, nulls, mean) =
            (name?, kind?, count?, min?, max?, unique?, nulls?, mean?);
        let mut fields: std::collections::HashMap<_, _> = self
            .fields
            .iter_mut()
            .filter(|f| f.stats.is_none())
            .map(|f| (f.name.clone(), f))
            .collect();
        for row in &page.rows {
            let at = |i: usize| row.get(i).ok_or("Incomplete DuckDB summary.");
            let label = at(name)?.to_text();
            let field = fields
                .remove(label.as_ref())
                .ok_or("Columns changed. Refresh the file.")?;
            let display = |i: usize| -> Result<String, String> {
                Ok(match at(i)? {
                    Value::Null => "—".into(),
                    v => v.preview(80).into_owned(),
                })
            };
            self.total = Some(
                at(count)?
                    .to_text()
                    .parse()
                    .map_err(|_| "Invalid DuckDB row count.")?,
            );
            field.data_type = display(kind)?;
            field.stats = Some(Stats {
                min: display(min)?,
                max: display(max)?,
                unique: display(unique)?,
                nulls: display(nulls)?,
                mean: display(mean)?,
            });
        }
        Ok(())
    }

    fn clear_stats(&mut self) {
        self.total = None;
        for field in &mut self.fields {
            field.stats = None;
        }
    }
}

impl App {
    fn stop_file_query(&mut self) {
        if let Some((id, scan)) = self.files.pending.take() {
            self.send(Request::Release { id });
            if scan == Scan::Statistics {
                self.files.clear_stats();
            } else {
                self.files.reset_preview();
            }
        }
    }

    pub(super) fn close_files(&mut self) -> Task<Message> {
        self.stop_file_query();
        self.files.open = false;
        self.tab().grid.restore_scroll()
    }

    fn scan_file(&mut self, mut scan: Scan) {
        self.stop_file_query();
        self.files.error = None;
        if scan == Scan::Statistics {
            if self.files.fields.is_empty() {
                return;
            }
            self.files.clear_stats();
            self.files.columns_view = true;
        } else {
            self.files.reset_preview();
            self.files.columns_view = false;
            if self.files.combined.is_some() {
                scan = Scan::Schemas;
            }
        }
        self.run_scan(scan);
    }

    fn run_scan(&mut self, scan: Scan) {
        let sql = match self.files.scan_sql(scan) {
            Ok(Some(sql)) => sql,
            Ok(None) => return,
            Err(e) => {
                self.files.error = Some(e);
                return;
            }
        };
        let id = self.next_query_id;
        self.next_query_id += 1;
        if self.send(Request::Execute { id, sql }) {
            self.files.pending = Some((id, scan));
        } else {
            self.files.error = Some("The database engine is unavailable.".into());
        }
    }

    fn show_file(&mut self, index: usize) {
        self.files.active = index;
        self.files.combined = None;
        self.scan_file(Scan::Preview);
    }

    pub(super) fn file_event(&mut self, event: &Event) -> bool {
        let Some((id, scan)) = self.files.pending else {
            return false;
        };
        let error = match event {
            Event::Page { id: got, page } if *got == id => {
                let result = match scan {
                    Scan::Statistics => self.files.summary(page),
                    Scan::Schemas => match &mut self.files.combined {
                        Some(combined) => combined.add_schemas(page),
                        None => Ok(()),
                    },
                    Scan::Preview => {
                        self.files.preview(page);
                        Ok(())
                    }
                };
                if let Err(e) = result {
                    e
                } else if !page.done {
                    if self.send(Request::FetchMore { id }) {
                        return true;
                    }
                    "The database engine stopped.".into()
                } else if scan == Scan::Statistics && self.files.fields.iter().any(|f| f.stats.is_none()) {
                    "Columns changed. Refresh the file.".into()
                } else {
                    self.files.pending = None;
                    self.files.compare();
                    if scan == Scan::Schemas {
                        self.run_scan(Scan::Preview);
                    }
                    return true;
                }
            }
            Event::QueryFailed { id: got, error } if *got == id => match (&self.files.combined, scan) {
                (Some(_), Scan::Schemas) => {
                    format!("Could not read the columns of every file. {}", reason(error))
                }
                (Some(_), _) => format!(
                    "DuckDB could not combine these files. {} Untick that file or give the column the same type in every file.",
                    reason(error)
                ),
                _ => error.clone(),
            },
            Event::QueryCancelled { id: got } if *got == id => "Cancelled.".into(),
            _ => return false,
        };
        // Keep the differences on screen: they often explain why combining failed.
        let differences = std::mem::take(&mut self.files.differences);
        self.stop_file_query();
        self.files.differences = differences;
        self.files.error = Some(error);
        true
    }

    pub(super) fn file_action(&mut self, action: Action) -> Task<Message> {
        if !available(&self.connection, self.safety.read_only)
            || self.import.is_some()
            || self.pending_close.is_some()
            || self.pending_edit.is_some()
        {
            return Task::none();
        }
        match action {
            Action::Open => {
                self.files.open = true;
                if self.files.fields.is_empty() && self.files.pending.is_none() {
                    self.scan_file(Scan::Preview);
                }
            }
            _ if !self.files.open => {}
            Action::Close => return self.close_files(),
            Action::Pick => {
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Explore data files")
                            .add_filter(
                                "Parquet, CSV and JSON",
                                &["parquet", "pq", "csv", "json", "jsonl", "ndjson"],
                            )
                            .pick_files()
                            .await
                            .unwrap_or_default()
                            .into_iter()
                            .map(|f| f.path().to_owned())
                            .collect()
                    },
                    |paths| message(Action::Add(paths)),
                )
            }
            Action::Add(paths) => {
                if paths.is_empty() {
                    return Task::none();
                }
                for path in &paths {
                    if let Err(e) = relation(path) {
                        self.files.error = Some(e);
                        return Task::none();
                    }
                }
                let mut first = None;
                for path in paths {
                    let at = self
                        .files
                        .paths
                        .iter()
                        .position(|p| *p == path)
                        .unwrap_or_else(|| {
                            self.files.paths.push(path);
                            self.files.paths.len() - 1
                        });
                    first.get_or_insert(at);
                }
                if let Some(index) = first {
                    self.show_file(index);
                }
            }
            Action::Select(index) if index < self.files.paths.len() => {
                self.show_file(index);
            }
            Action::Remove(index) if index < self.files.paths.len() => {
                let path = self.files.paths.remove(index);
                self.files.marked.remove(&path);
                let shown = match &self.files.combined {
                    Some(combined) => combined.paths.contains(&path),
                    None => index == self.files.active,
                };
                if index < self.files.active {
                    self.files.active -= 1;
                }
                let last = self.files.paths.len().saturating_sub(1);
                self.files.active = self.files.active.min(last);
                if shown {
                    self.show_file(self.files.active);
                }
            }
            Action::Mark(index, value) => {
                if let Some(path) = self.files.paths.get(index) {
                    if value {
                        self.files.marked.insert(path.clone());
                    } else {
                        self.files.marked.remove(path);
                    }
                }
            }
            Action::MarkAll(value) => {
                self.files.marked.clear();
                if value {
                    self.files.marked.extend(self.files.paths.iter().cloned());
                }
            }
            Action::Combine => match Combined::new(self.files.marked_paths()) {
                Ok(combined) => {
                    self.stop_file_query();
                    self.files.combined = Some(combined);
                    self.scan_file(Scan::Preview);
                }
                Err(e) => self.files.error = Some(e),
            },
            Action::Origin(value) if self.files.pending.is_none() => {
                if let Some(combined) = &mut self.files.combined {
                    combined.origin = value;
                    if combined.schemas.is_empty() {
                        return Task::none();
                    }
                    let hidden = self.files.fields.iter().filter(|f| !f.selected);
                    self.files.hidden = hidden.map(|f| f.name.clone()).collect();
                    self.files.clear_rows();
                    self.run_scan(Scan::Preview);
                }
            }
            Action::Preview => self.scan_file(Scan::Preview),
            Action::Analyze => self.scan_file(Scan::Statistics),
            Action::Stop => self.stop_file_query(),
            Action::Columns(show) => self.files.columns_view = show,
            Action::Toggle(i, value) => {
                if let Some(field) = self.files.fields.get_mut(i) {
                    field.selected = value;
                }
            }
            Action::All(value) => {
                for field in &mut self.files.fields {
                    field.selected = value;
                }
            }
            Action::Query => {
                if let Some(sql) = self.files.query() {
                    self.stop_file_query();
                    self.files.open = false;
                    let mut tab = QueryTab::new(self.next_tab_number);
                    self.next_tab_number += 1;
                    tab.editor = text_editor::Content::with_text(&sql);
                    tab.refresh_dirty();
                    self.tabs.push(tab);
                    return self.select_tab(self.tabs.len() - 1);
                }
            }
            _ => {}
        }
        Task::none()
    }
}
