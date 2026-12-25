//! The library edits SQL text only. Inserting a snippet never executes a query.
mod store;
#[cfg(test)]
mod tests;
mod view;

use super::{history, App, ConnectionState, Message, Task};
use castordb_core::DriverKind;
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{operation::focus, text_editor};
use serde::{Deserialize, Serialize};

const SEARCH: &str = "snippet-search";
const NAME: &str = "snippet-name";
const MAX_SQL: usize = 64 * 1024;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snippet {
    name: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    description: String,
    sql: String,
}

pub(super) fn sensitive(value: &str) -> bool {
    // Connection strings and comments can also contain spaced assignments.
    let compact: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    !history::embedded_secrets(&compact.replace("='", "=")).is_empty() || !history::redact(value).1.is_empty()
}

impl Snippet {
    fn key(&self) -> (String, String) {
        (self.folder.to_lowercase(), self.name.to_lowercase())
    }

    fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.sql.trim().is_empty() {
            return Err("Enter a name and SQL to save this snippet.".into());
        }
        let fields = [&self.name, &self.folder, &self.description];
        if fields
            .iter()
            .any(|s| s.trim() != s.as_str() || s.contains(char::is_control))
            || self.name.chars().count() > 80
            || self.folder.chars().count() > 60
            || self.description.chars().count() > 300
        {
            return Err("Use a single line with up to 80 characters for names, 60 for folders and 300 for descriptions.".into());
        }
        if self.sql.len() > MAX_SQL || self.sql.contains('\0') {
            return Err("Use up to 64 KiB of SQL without null characters.".into());
        }
        if fields.into_iter().any(|s| sensitive(s)) || sensitive(&self.sql) {
            return Err("Remove credentials before saving or importing snippets.".into());
        }
        if variables(&self.sql).len() > 16 {
            return Err("Use at most 16 different variables.".into());
        }
        Ok(())
    }

    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || [&self.folder, &self.name, &self.description, &self.sql]
                .iter()
                .any(|s| s.to_lowercase().contains(query))
    }
}

// Recognize only {{identifier}}. Leave other braces (for example JSON) alone.
fn placeholders(sql: &str) -> impl Iterator<Item = (usize, &str)> {
    sql.match_indices("{{").filter_map(move |(start, _)| {
        let tail = &sql[start + 2..];
        let count = tail
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
            .count();
        (count > 0 && count <= 48 && tail[count..].starts_with("}}")).then(|| (start, &tail[..count]))
    })
}

fn variables(sql: &str) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    for (_, name) in placeholders(sql) {
        if !vars.iter().any(|(key, _)| key == name) {
            vars.push((name.to_owned(), String::new()));
            if vars.len() > 16 {
                break;
            }
        }
    }
    vars
}

// Expand in a single pass so a value containing another placeholder is literal.
fn expand(sql: &str, values: &[(String, String)]) -> Option<String> {
    let mut output = String::new();
    let mut offset = 0;
    for (pos, name) in placeholders(sql) {
        output.push_str(&sql[offset..pos]);
        offset = pos + name.len() + 4;
        let (_, value) = values.iter().find(|(key, _)| key == name)?;
        if value.trim().is_empty() {
            output.push_str(&sql[pos..offset]);
        } else {
            if output.len() + value.len() > MAX_SQL {
                return None;
            }
            output.push_str(value);
        }
    }
    output.push_str(&sql[offset..]);
    (output.len() <= MAX_SQL).then_some(output)
}

fn examples(driver: Option<DriverKind>) -> Vec<Snippet> {
    use DriverKind::*;
    let mut samples = [
        (Sqlite, "Table columns", "Inspect column types, defaults and keys in SQLite.", "SELECT name, type, \"notnull\", dflt_value, pk\nFROM pragma_table_info('{{table}}')\nORDER BY cid;"),
        (DuckDb, "Profile a table", "Summarize every column in a DuckDB table.", "SUMMARIZE SELECT * FROM {{table}};"),
        (Postgres, "Largest tables", "Find the ten largest user tables in PostgreSQL.", "SELECT schemaname, relname,\n       pg_size_pretty(pg_total_relation_size(relid)) AS size\nFROM pg_stat_user_tables\nORDER BY pg_total_relation_size(relid) DESC\nLIMIT 10;"),
        (MySql, "Tables in this database", "List table engines and estimated rows in MySQL or MariaDB.", "SELECT table_name, engine, table_rows\nFROM information_schema.tables\nWHERE table_schema = DATABASE()\nORDER BY table_rows DESC;"),
        (SqlServer, "Recent tables", "Find recently created tables in SQL Server.", "SELECT TOP (10) SCHEMA_NAME(schema_id) AS [schema],\n       name, create_date\nFROM sys.tables\nORDER BY create_date DESC;"),
        (ClickHouse, "Largest tables", "Find the ten largest tables in a ClickHouse database.", "SELECT name, engine, total_rows,\n       formatReadableSize(total_bytes) AS size\nFROM system.tables\nWHERE database = currentDatabase()\nORDER BY total_bytes DESC NULLS LAST\nLIMIT 10;"),
        (Oracle, "Largest tables", "Find your ten largest tables in Oracle.", "SELECT segment_name, segment_type,\n       ROUND(SUM(bytes) / 1024 / 1024, 1) AS size_mb\nFROM user_segments\nWHERE segment_type LIKE 'TABLE%'\nGROUP BY segment_name, segment_type\nORDER BY size_mb DESC\nFETCH FIRST 10 ROWS ONLY;"),
    ];
    let driver = driver.map(|kind| if kind.is_sqlite() { Sqlite } else { kind });
    samples.sort_by_key(|(kind, ..)| Some(*kind) != driver);
    let common = Snippet {
        name: "Count rows by category".into(), folder: "All engines".into(),
        description: "Group rows by a column and show the most frequent values first.".into(),
        sql: "SELECT {{column}}, COUNT(*) AS row_count\nFROM {{table}}\nGROUP BY {{column}}\nORDER BY row_count DESC;".into(),
    };
    std::iter::once(common)
        .chain(samples.into_iter().map(|(kind, name, description, sql)| Snippet {
            name: name.into(),
            folder: kind.to_string(),
            description: description.into(),
            sql: sql.into(),
        }))
        .collect()
}

#[derive(Clone)]
pub enum Action {
    Open,
    Close,
    Tab { backwards: bool },
    Search(String),
    Select(usize),
    Value(usize, String),
    Insert,
    New,
    FromEditor,
    Edit,
    Duplicate,
    Name(String),
    Folder(String),
    Description(String),
    Sql(text_editor::Action),
    Save,
    Cancel,
    Delete,
    ConfirmDelete,
    Import,
    Export,
    Loaded(Result<Vec<Snippet>, String>),
    Written(Result<Option<(Vec<Snippet>, usize, String)>, String>),
    Exported(Result<bool, String>),
}

// Messages can contain pasted SQL and uncommitted form values.
impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Snippet action")
    }
}

fn msg(action: Action) -> Message {
    Message::Snippets(action)
}
pub fn open() -> Message {
    msg(Action::Open)
}

pub(super) fn navigation(
    event: iced::Event,
    status: iced::event::Status,
    _: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(Named::Escape),
            ..
        }) => Some(msg(Action::Close)),
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(Named::Tab),
            modifiers,
            ..
        }) if status == iced::event::Status::Ignored && !modifiers.command() && !modifiers.alt() => {
            Some(msg(Action::Tab {
                backwards: modifiers.shift(),
            }))
        }
        _ => None,
    }
}

struct Draft {
    index: Option<usize>,
    item: Snippet,
    editor: text_editor::Content,
}

#[derive(Default)]
pub(super) struct Library {
    items: Vec<Snippet>,
    examples: Vec<Snippet>,
    search: String,
    selected: Option<usize>,
    values: Vec<(String, String)>,
    draft: Option<Draft>,
    deleting: bool,
    busy: bool,
    load_error: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    from_editor: bool,
    new_tab: bool,
}

impl Library {
    fn all(&self) -> impl Iterator<Item = &Snippet> {
        self.items.iter().chain(&self.examples)
    }

    fn matches(&self) -> Vec<(usize, &Snippet)> {
        let query = self.search.trim().to_lowercase();
        let mut results: Vec<_> = self
            .all()
            .enumerate()
            .filter(|(_, item)| item.matches(&query))
            .collect();
        results.sort_by_cached_key(|(i, item)| {
            if *i < self.items.len() {
                (false, item.key())
            } else {
                (true, Default::default())
            }
        });
        results
    }

    fn current(&self) -> Option<&Snippet> {
        self.all().nth(self.selected?)
    }

    fn select(&mut self, index: Option<usize>) {
        self.selected = index;
        self.values = self
            .current()
            .map(|item| variables(&item.sql))
            .unwrap_or_default();
        self.deleting = false;
    }

    fn preview_sql(&self) -> Option<String> {
        expand(&self.current()?.sql, &self.values)
    }

    fn filled(&self) -> bool {
        self.values.iter().all(|(_, v)| !v.trim().is_empty())
    }

    fn draft(&mut self, index: Option<usize>, item: Snippet) -> Task<Message> {
        self.draft = Some(Draft {
            index,
            editor: text_editor::Content::with_text(&item.sql),
            item,
        });
        focus(NAME)
    }

    fn save(&mut self) -> Result<Task<Message>, String> {
        let Some(draft) = &self.draft else {
            return Ok(Task::none());
        };
        let item = Snippet {
            name: draft.item.name.trim().into(),
            folder: draft.item.folder.trim().into(),
            description: draft.item.description.trim().into(),
            sql: draft.editor.text(),
        };
        item.validate()?;
        let key = item.key();
        if self
            .items
            .iter()
            .enumerate()
            .any(|(i, other)| Some(i) != draft.index && other.key() == key)
        {
            return Err("A snippet with that name already exists in this folder.".into());
        }
        let index = draft.index.unwrap_or(self.items.len());
        let mut items = self.items.clone();
        if index == items.len() {
            items.push(item)
        } else {
            items[index] = item
        }
        Ok(self.commit(items, index, "Snippet saved."))
    }

    fn commit(&mut self, items: Vec<Snippet>, index: usize, note: &'static str) -> Task<Message> {
        self.busy = true;
        let original = self.items.clone();
        Task::perform(
            history::run_blocking(move || {
                store::save(&store::location()?, &original, &items)?;
                Ok(Some((items, index, note.into())))
            }),
            |r| msg(Action::Written(r)),
        )
    }

    fn transfer(&mut self, export: bool) -> Task<Message> {
        self.busy = true;
        let items = self.items.clone();
        Task::perform(
            async move {
                let dialog = rfd::AsyncFileDialog::new().add_filter("Snippet library", &["json"]);
                if export {
                    let Some(file) = dialog.set_file_name("castordb-snippets.json").save_file().await else {
                        return Action::Exported(Ok(false));
                    };
                    Action::Exported(
                        history::run_blocking(move || {
                            store::write(file.path(), &items)?;
                            Ok(true)
                        })
                        .await,
                    )
                } else {
                    let Some(file) = dialog.pick_file().await else {
                        return Action::Written(Ok(None));
                    };
                    Action::Written(
                        history::run_blocking(move || {
                            let merged = store::import(file.path(), items.clone())?;
                            let count = merged.len() - items.len();
                            if count > 0 {
                                store::save(&store::location()?, &items, &merged)?;
                            }
                            Ok(Some((
                                merged,
                                if count > 0 { items.len() } else { 0 },
                                format!("Imported {count} new snippets."),
                            )))
                        })
                        .await,
                    )
                }
            },
            msg,
        )
    }
}

impl App {
    pub(super) fn snippet_action(&mut self, action: Action) -> Task<Message> {
        use Action::*;
        if self.snippets.is_none() {
            if !matches!(action, Open | FromEditor)
                || self.pending_close.is_some()
                || self.closing.is_some()
                || self.pending_edit.is_some()
                || self.import.is_some()
                || self.pending_delete.is_some()
                || matches!(self.connection, ConnectionState::Connecting)
            {
                return Task::none();
            }
            let driver = match self.connection {
                ConnectionState::Connected { kind, .. } => Some(kind),
                _ => None,
            };
            self.snippets = Some(Library {
                busy: true,
                from_editor: matches!(action, FromEditor),
                new_tab: self.home || self.tab().chart.is_some(),
                examples: examples(driver),
                ..Library::default()
            });
            return Task::perform(history::run_blocking(|| store::load(&store::location()?)), |r| {
                msg(Loaded(r))
            });
        }
        let Some(lib) = self.snippets.as_mut() else {
            return Task::none();
        };
        if lib.busy && !matches!(action, Loaded(_) | Written(_) | Exported(_)) {
            return Task::none();
        }
        lib.error = None;
        lib.notice = None;
        match action {
            Open => {}
            Tab { backwards: true } => return iced::widget::operation::focus_previous(),
            Tab { backwards: false } => return iced::widget::operation::focus_next(),
            Loaded(result) => {
                lib.busy = false;
                match result {
                    Ok(items) => lib.items = items,
                    Err(error) => {
                        lib.load_error =
                            Some(format!("Cannot load snippets.json. {error} Saving is disabled."))
                    }
                }
                lib.select(lib.matches().first().map(|(i, _)| *i));
                if lib.from_editor && lib.load_error.is_none() {
                    return self.snippet_action(FromEditor);
                }
                return focus(SEARCH);
            }
            Close if lib.draft.is_some() => {
                lib.error = Some("Save the snippet or choose Discard to return to the library.".into());
            }
            Close if lib.deleting => lib.deleting = false,
            Close => {
                self.snippets = None;
                if !self.home {
                    return focus("sql-editor");
                }
            }
            Cancel => {
                lib.draft = None;
                lib.deleting = false;
                return focus(SEARCH);
            }
            Search(query) => {
                lib.search = query;
                lib.select(lib.matches().first().map(|(i, _)| *i));
            }
            Select(index) => lib.select(Some(index)),
            Value(index, value) => {
                if let Some((_, v)) = lib.values.get_mut(index) {
                    *v = value;
                }
            }
            Insert if lib.draft.is_none() && !lib.deleting => {
                let Some(sql) = lib.preview_sql().filter(|_| lib.filled()) else {
                    lib.error = Some("Fill in all variables and keep the result within 64 KiB.".into());
                    return Task::none();
                };
                if sensitive(&sql) {
                    lib.error = Some("Remove credentials before inserting SQL.".into());
                    return Task::none();
                }
                let new_tab = lib.new_tab;
                self.snippets = None;
                let select = if new_tab {
                    self.update(Message::NewTab)
                } else {
                    Task::none()
                };
                let paste = text_editor::Action::Edit(text_editor::Edit::Paste(std::sync::Arc::new(sql)));
                let edit = self.update(Message::EditorAction(paste));
                return Task::batch([select, edit, focus("sql-editor")]);
            }
            _ if lib.load_error.is_some() => {}
            New => return lib.draft(None, Snippet::default()),
            FromEditor if !lib.new_tab => {
                let editor = &self.tabs[self.active_tab].editor;
                let sql = editor.selection().unwrap_or_else(|| editor.text());
                if sql.len() > MAX_SQL || sensitive(&sql) {
                    lib.error = Some("Select up to 64 KiB of SQL without credentials.".into());
                } else {
                    return lib.draft(
                        None,
                        Snippet {
                            sql,
                            ..Snippet::default()
                        },
                    );
                }
            }
            Edit | Duplicate => {
                if let Some(mut item) = lib.current().cloned() {
                    if matches!(action, Duplicate) {
                        item.name.push_str(" copy");
                        return lib.draft(None, item);
                    }
                    if lib.selected.is_some_and(|i| i < lib.items.len()) {
                        return lib.draft(lib.selected, item);
                    }
                }
            }
            Save => match lib.save() {
                Ok(task) => return task,
                Err(error) => lib.error = Some(error),
            },
            Delete => lib.deleting = lib.selected.is_some_and(|i| i < lib.items.len()),
            ConfirmDelete if lib.deleting => {
                if let Some(index) = lib.selected.filter(|i| *i < lib.items.len()) {
                    let mut items = lib.items.clone();
                    items.remove(index);
                    return lib.commit(items, 0, "Snippet deleted.");
                }
            }
            Import | Export => return lib.transfer(matches!(action, Export)),
            Written(result) => {
                lib.busy = false;
                match result {
                    Ok(Some((items, index, note))) => {
                        lib.items = items;
                        lib.search.clear();
                        lib.draft = None;
                        lib.select(Some(index));
                        lib.notice = Some(note);
                        return focus(SEARCH);
                    }
                    Ok(None) => {}
                    Err(error) => lib.error = Some(error),
                }
            }
            Exported(result) => {
                lib.busy = false;
                match result {
                    Ok(true) => lib.notice = Some("Library exported.".into()),
                    Ok(false) => {}
                    Err(error) => lib.error = Some(error),
                }
            }
            _ => {
                if let Some(draft) = &mut lib.draft {
                    match action {
                        Name(v) => draft.item.name = v,
                        Folder(v) => draft.item.folder = v,
                        Description(v) => draft.item.description = v,
                        Sql(a) => draft.editor.perform(a),
                        _ => {}
                    }
                }
            }
        }
        Task::none()
    }
}
