//! Application state, messages and top-level layout.
//!
//! The UI never touches the database directly: it sends
//! [`Request`]s to the core engine through an [`EngineHandle`] and receives
//! [`Event`]s through a subscription. File dialogs and the clipboard run as
//! Iced tasks, so the UI thread is never blocked.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use castordb_core::engine::{self, EngineHandle, Event, QueryId, Request};
use castordb_core::{ConnectionConfig, DriverKind, Page};
use iced::futures::channel::mpsc::Sender;
use iced::futures::{SinkExt, Stream};
use iced::keyboard::{self, key::Named, Key};
use iced::widget::scrollable::Viewport;
use iced::widget::text_editor::{self, Binding, KeyPress};
use iced::widget::{button, column, container, row, rule, space, text, text_editor as editor};
use iced::{Element, Fill, Font, Subscription, Task, Theme};

use crate::grid::ResultGrid;
use crate::sidebar::{self, ColumnsState, ConnectionForm, ConnectionState, TableNode};

/// Rows per page requested from the engine (spec: blocks of 200–500 rows).
const PAGE_SIZE: usize = 500;
const SIDEBAR_WIDTH: f32 = 290.0;
const EDITOR_HEIGHT: f32 = 190.0;

#[derive(Debug, Clone)]
pub enum Message {
    EngineReady(EngineHandle),
    Engine(Event),

    DriverSelected(DriverKind),
    SqlitePathChanged(String),
    PostgresUrlChanged(String),
    BrowseSqlite,
    SqliteFilePicked(Option<PathBuf>),
    Connect,
    Disconnect,
    RefreshTables,
    ToggleTable(usize),

    EditorAction(text_editor::Action),
    Execute,
    Cancel,

    GridScrolled(Viewport),
    LoadMore,
    CellClicked(usize, usize),
    CopyCell,
    ExportCsv,
    ExportPathPicked(Option<PathBuf>),
}

#[derive(Debug, Clone)]
enum QueryStatus {
    Idle,
    Running {
        started: Instant,
    },
    Ready {
        elapsed: Duration,
        rows_affected: Option<u64>,
    },
    Failed(String),
    Cancelled,
}

pub struct App {
    engine: Option<EngineHandle>,
    form: ConnectionForm,
    connection: ConnectionState,
    tables: Vec<TableNode>,
    editor: text_editor::Content,
    next_query_id: QueryId,
    current_query: Option<QueryId>,
    status: QueryStatus,
    grid: ResultGrid,
    exporting: bool,
    notice: Option<String>,
}

impl App {
    pub fn new() -> (Self, Task<Message>) {
        let app = Self {
            engine: None,
            form: ConnectionForm::default(),
            connection: ConnectionState::Disconnected,
            tables: Vec::new(),
            editor: text_editor::Content::new(),
            next_query_id: 1,
            current_query: None,
            status: QueryStatus::Idle,
            grid: ResultGrid::default(),
            exporting: false,
            notice: None,
        };
        (app, Task::none())
    }

    pub fn title(&self) -> String {
        match &self.connection {
            ConnectionState::Connected { label } => format!("CastorDB — {label}"),
            _ => String::from("CastorDB"),
        }
    }

    pub fn theme(&self) -> Theme {
        Theme::Dark
    }

    pub fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            Subscription::run(engine_events),
            keyboard::listen().filter_map(global_shortcut),
        ])
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::EngineReady(handle) => {
                self.engine = Some(handle);
                Task::none()
            }
            Message::Engine(event) => self.on_engine_event(event),

            Message::DriverSelected(kind) => {
                self.form.kind = kind;
                Task::none()
            }
            Message::SqlitePathChanged(path) => {
                self.form.sqlite_path = path;
                Task::none()
            }
            Message::PostgresUrlChanged(url) => {
                self.form.postgres_url = url;
                Task::none()
            }
            Message::BrowseSqlite => Task::perform(pick_sqlite_file(), Message::SqliteFilePicked),
            Message::SqliteFilePicked(Some(path)) => {
                self.form.sqlite_path = path.display().to_string();
                self.connect()
            }
            Message::SqliteFilePicked(None) => Task::none(),
            Message::Connect => self.connect(),
            Message::Disconnect => {
                self.send(Request::Disconnect);
                Task::none()
            }
            Message::RefreshTables => {
                self.send(Request::RefreshTables);
                Task::none()
            }
            Message::ToggleTable(index) => {
                self.toggle_table(index);
                Task::none()
            }

            Message::EditorAction(action) => {
                self.editor.perform(action);
                Task::none()
            }
            Message::Execute => self.execute(),
            Message::Cancel => {
                if let Some(id) = self.current_query.filter(|_| self.is_busy()) {
                    self.send(Request::Cancel { id });
                }
                Task::none()
            }

            Message::GridScrolled(viewport) => {
                let task = self.grid.on_scroll(viewport);
                if self.grid.begin_fetch_if_needed() {
                    self.fetch_more();
                }
                task
            }
            Message::LoadMore => {
                if self.grid.begin_fetch() {
                    self.fetch_more();
                }
                Task::none()
            }
            Message::CellClicked(row, column) => {
                self.grid.select(row, column);
                Task::none()
            }
            Message::CopyCell => match self.grid.selected_text() {
                Some(value) => {
                    self.notice = Some(String::from("Cell copied to clipboard"));
                    iced::clipboard::write(value)
                }
                None => Task::none(),
            },
            Message::ExportCsv => Task::perform(pick_csv_path(), Message::ExportPathPicked),
            Message::ExportPathPicked(Some(path)) => {
                self.export_csv(path);
                Task::none()
            }
            Message::ExportPathPicked(None) => Task::none(),
        }
    }

    fn on_engine_event(&mut self, event: Event) -> Task<Message> {
        match event {
            Event::Connected { kind, label, tables } => {
                self.notice = Some(format!("Connected to {kind}: {} objects", tables.len()));
                self.connection = ConnectionState::Connected { label };
                self.tables = tables.into_iter().map(TableNode::new).collect();
            }
            Event::ConnectFailed(error) => {
                self.connection = ConnectionState::Disconnected;
                self.notice = Some(format!("Connection failed: {error}"));
            }
            Event::Disconnected => {
                self.connection = ConnectionState::Disconnected;
                self.tables.clear();
                self.notice = Some(String::from("Disconnected"));
            }
            Event::Tables(tables) => {
                // Columns may have changed too, so nodes start collapsed again.
                self.notice = Some(format!("{} objects", tables.len()));
                self.tables = tables.into_iter().map(TableNode::new).collect();
            }
            Event::TablesFailed(error) => {
                self.notice = Some(format!("Could not list tables: {error}"));
            }
            Event::Columns { table, columns } => {
                if let Some(node) = self.tables.iter_mut().find(|node| node.info.table == table) {
                    node.columns = ColumnsState::Loaded(columns);
                }
            }
            Event::ColumnsFailed { table, error } => {
                if let Some(node) = self.tables.iter_mut().find(|node| node.info.table == table) {
                    node.columns = ColumnsState::Failed(error);
                }
            }
            Event::Page { id, page } if Some(id) == self.current_query => self.on_page(page),
            Event::QueryFailed { id, error } if Some(id) == self.current_query => {
                self.grid.stop_loading();
                self.status = QueryStatus::Failed(error);
            }
            Event::QueryCancelled { id } if Some(id) == self.current_query => {
                self.grid.stop_loading();
                self.status = QueryStatus::Cancelled;
            }
            Event::ExportFinished {
                id,
                path,
                rows_written,
                cursor_drained,
            } => {
                self.exporting = false;
                if cursor_drained && Some(id) == self.current_query {
                    self.grid.mark_complete();
                }
                self.notice = Some(format!("Exported {rows_written} rows to {}", path.display()));
            }
            Event::ExportFailed { error, .. } => {
                self.exporting = false;
                self.notice = Some(format!("Export failed: {error}"));
            }
            // Events of a query that has been replaced by a newer one.
            Event::Page { .. } | Event::QueryFailed { .. } | Event::QueryCancelled { .. } => {}
        }
        Task::none()
    }

    fn on_page(&mut self, page: Arc<Page>) {
        // The engine keeps no reference, so this normally moves without copying.
        let page = Arc::try_unwrap(page).unwrap_or_else(|shared| (*shared).clone());
        if let QueryStatus::Running { started } = self.status {
            self.status = QueryStatus::Ready {
                elapsed: started.elapsed(),
                rows_affected: None,
            };
        }
        if let (true, Some(affected), QueryStatus::Ready { rows_affected, .. }) =
            (page.done, page.rows_affected, &mut self.status)
        {
            *rows_affected = Some(affected);
        }
        self.grid.append(page);
    }

    fn connect(&mut self) -> Task<Message> {
        let config = match self.form.kind {
            DriverKind::Sqlite => {
                let path = self.form.sqlite_path.trim();
                if path.is_empty() {
                    self.notice = Some(String::from("Choose a SQLite file first"));
                    return Task::none();
                }
                ConnectionConfig::Sqlite {
                    path: PathBuf::from(path),
                }
            }
            DriverKind::Postgres => ConnectionConfig::Postgres {
                url: self.form.postgres_url.trim().to_owned(),
            },
        };
        if self.send(Request::Connect(config)) {
            self.connection = ConnectionState::Connecting;
            self.tables.clear();
        }
        Task::none()
    }

    fn toggle_table(&mut self, index: usize) {
        let Some(node) = self.tables.get_mut(index) else {
            return;
        };
        node.expanded = !node.expanded;
        if node.expanded && matches!(node.columns, ColumnsState::NotLoaded | ColumnsState::Failed(_)) {
            node.columns = ColumnsState::Loading;
            let table = node.info.table.clone();
            self.send(Request::LoadColumns(table));
        }
    }

    fn execute(&mut self) -> Task<Message> {
        let sql = self.editor.text();
        if sql.trim().is_empty() {
            return Task::none();
        }
        let id = self.next_query_id;
        self.next_query_id += 1;
        if !self.send(Request::Execute { id, sql }) {
            return Task::none();
        }
        self.current_query = Some(id);
        self.status = QueryStatus::Running {
            started: Instant::now(),
        };
        self.notice = None;
        self.grid.reset()
    }

    fn fetch_more(&mut self) {
        if let Some(id) = self.current_query {
            if !self.send(Request::FetchMore { id }) {
                self.grid.stop_loading();
            }
        }
    }

    fn export_csv(&mut self, path: PathBuf) {
        let Some(id) = self.current_query else {
            return;
        };
        let request = Request::ExportCsv {
            id,
            path,
            columns: Arc::clone(self.grid.columns()),
            loaded: Arc::clone(self.grid.rows()),
        };
        if self.send(request) {
            self.exporting = true;
            self.notice = Some(String::from("Exporting…"));
        }
    }

    /// Sends a request to the engine; returns `false` (and shows why) if it is unavailable.
    fn send(&mut self, request: Request) -> bool {
        let sent = self.engine.as_ref().map(|engine| engine.send(request).is_ok());
        match sent {
            Some(true) => true,
            Some(false) => {
                self.notice = Some(String::from("The database engine has stopped"));
                false
            }
            None => {
                self.notice = Some(String::from("The database engine is still starting"));
                false
            }
        }
    }

    fn is_busy(&self) -> bool {
        matches!(self.status, QueryStatus::Running { .. }) || self.grid.is_loading()
    }

    pub fn view(&self) -> Element<'_, Message> {
        let sidebar = container(sidebar::view(&self.form, &self.connection, &self.tables))
            .width(SIDEBAR_WIDTH)
            .height(Fill);

        let sql_editor = editor(&self.editor)
            .placeholder("SELECT * FROM …   (Ctrl+Enter or F5 to run, Esc to cancel)")
            .on_action(Message::EditorAction)
            .font(Font::MONOSPACE)
            .size(14)
            .height(EDITOR_HEIGHT)
            .key_binding(editor_key_binding);

        let has_results = !self.grid.columns().is_empty();
        let toolbar = row![
            button(text("Run").size(13)).on_press_maybe(self.engine.is_some().then_some(Message::Execute)),
            button(text("Cancel").size(13))
                .style(button::danger)
                .on_press_maybe(self.is_busy().then_some(Message::Cancel)),
            space().width(16),
            button(text("Copy cell").size(13))
                .style(button::secondary)
                .on_press(Message::CopyCell),
            button(text("Export CSV").size(13))
                .style(button::secondary)
                .on_press_maybe((has_results && !self.exporting).then_some(Message::ExportCsv)),
            button(text("Load more").size(13))
                .style(button::secondary)
                .on_press_maybe(
                    (self.grid.has_more() && !self.grid.is_loading()).then_some(Message::LoadMore),
                ),
        ]
        .spacing(6);

        let main = column![
            sql_editor,
            toolbar,
            rule::horizontal(1),
            self.grid.view(),
            rule::horizontal(1),
            self.status_bar(),
        ]
        .spacing(6)
        .padding(8);

        row![sidebar, rule::vertical(1), main].into()
    }

    fn status_bar(&self) -> Element<'_, Message> {
        let query = match &self.status {
            QueryStatus::Idle => String::from("Ready"),
            QueryStatus::Running { .. } => String::from("Running…"),
            QueryStatus::Ready {
                elapsed,
                rows_affected,
            } => {
                let rows = self.grid.row_count();
                let more = if self.grid.is_loading() {
                    " (loading more…)"
                } else if self.grid.has_more() {
                    " (more available)"
                } else {
                    ""
                };
                let affected = match rows_affected {
                    Some(n) if *n > 0 => format!(" · {n} rows affected"),
                    _ => String::new(),
                };
                format!(
                    "{rows} rows{more}{affected} · first page in {} ms",
                    elapsed.as_millis()
                )
            }
            QueryStatus::Failed(error) => format!("Error: {error}"),
            QueryStatus::Cancelled => String::from("Cancelled"),
        };
        let notice = self.notice.as_deref().unwrap_or("");
        row![text(query).size(12).width(Fill), text(notice).size(12)]
            .spacing(12)
            .into()
    }
}

/// Bridges the core engine into Iced: starts it on Iced's tokio executor,
/// hands its request sender to the app, then forwards every engine event.
fn engine_events() -> impl Stream<Item = Message> {
    iced::stream::channel(64, async move |mut output: Sender<Message>| {
        let (handle, mut events) = engine::spawn(PAGE_SIZE);
        if output.send(Message::EngineReady(handle)).await.is_err() {
            return;
        }
        while let Some(event) = events.recv().await {
            if output.send(Message::Engine(event)).await.is_err() {
                break;
            }
        }
    })
}

/// Ctrl/Cmd+Enter runs the query from inside the editor; every other key
/// keeps its default editing behaviour.
fn editor_key_binding(key_press: KeyPress) -> Option<Binding<Message>> {
    let run = matches!(key_press.key.as_ref(), Key::Named(Named::Enter)) && key_press.modifiers.command();
    if run {
        Some(Binding::Custom(Message::Execute))
    } else {
        Binding::from_key_press(key_press)
    }
}

/// Shortcuts that work when no widget captured the key.
fn global_shortcut(event: keyboard::Event) -> Option<Message> {
    let keyboard::Event::KeyPressed { key, modifiers, .. } = event else {
        return None;
    };
    match key.as_ref() {
        Key::Named(Named::F5) => Some(Message::Execute),
        Key::Named(Named::Enter) if modifiers.command() => Some(Message::Execute),
        Key::Named(Named::Escape) => Some(Message::Cancel),
        Key::Character("c") if modifiers.command() => Some(Message::CopyCell),
        _ => None,
    }
}

async fn pick_sqlite_file() -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Open SQLite database")
        .add_filter("SQLite database", &["db", "sqlite", "sqlite3", "db3"])
        .add_filter("All files", &["*"])
        .pick_file()
        .await
        .map(|file| file.path().to_path_buf())
}

async fn pick_csv_path() -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Export results as CSV")
        .set_file_name("results.csv")
        .add_filter("CSV", &["csv"])
        .save_file()
        .await
        .map(|file| file.path().to_path_buf())
}
