//! Application state, messages and top-level layout.
//!
//! The UI never touches the database directly: it sends
//! [`Request`]s to the core engine through an [`EngineHandle`] and receives
//! [`Event`]s through a subscription. File dialogs and the clipboard run as
//! Iced tasks, so the UI thread is never blocked.

pub(crate) mod data_files;
mod palette;
mod params;
#[cfg(test)]
mod screenshots;
pub(crate) mod snippets;
pub(crate) mod table_menu;
mod transaction;
mod workspaces;
pub use palette::shortcut as palette_shortcut;
pub use workspaces::Desktop;

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Arc;

use castordb_core::browse::Browse;
use castordb_core::engine::{self, EngineHandle, Event, QueryId, Request};
use castordb_core::export::Output;
use castordb_core::sample::SAMPLE_FILE_NAME;
use castordb_core::schema::{Reference, Schema};
use castordb_core::{
    ClickHouseConfig, ColumnMeta, InsertInto, LibSqlConfig, MySqlConfig, OracleConfig, PostgresConfig,
    SqlServerConfig, TableRef,
};
use iced::futures::channel::mpsc::Sender;
use iced::futures::{SinkExt, Stream};
use iced::keyboard::{self, key::Named, Key};
use iced::widget::scrollable::{Direction, Scrollbar, Viewport};
use iced::widget::text_editor;
use iced::widget::{button, column, container, hover, opaque, row, scrollable, space, stack, text, Row};
use iced::{event, window, Element, Fill, Subscription, Task, Theme};

use crate::activity;
use crate::completion::{Action as Completion, Menu};
use crate::connection_form::{ConnectionForm, FormMessage};
use crate::design::{self as ui, Icon};
use crate::diagram::{self, Diagram};
use crate::editing::{self, Editing, Effect};
use crate::editor::{self, RunScope};
use crate::filters::{Action, Filters};
use crate::formatting;
use crate::grid::{CopyFormat, GridAction, Selection, Step};
use crate::history::{self, History, HistoryFile, HistoryStore, Outcome};
use crate::import_wizard::{self, Effect as ImportEffect, ImportAction, ImportWizard};
use crate::permissions;
use crate::plan::{self, Plan};
use crate::profiles::{self, Profile, ProfileStore, Secret};
use crate::query_tab::{ExportChoice, QueryTab};
use crate::rendering::{self, Renderer};
use crate::sidebar::{ColumnsState, ConnectionState, SidebarView, TableNode};
use crate::sizes;
use crate::structure;
use crate::{backup, designer, routines, test_data, value_search};

/// Rows per page requested from the engine (spec: blocks of 200–500 rows).
const PAGE_SIZE: usize = 500;
const SIDEBAR_WIDTH: f32 = 280.0;
const EDITOR: &str = "sql-editor";
/// The import wizard, which covers other fields.
const IMPORT: &str = "import-wizard";

#[derive(Debug, Clone)]
pub enum Message {
    Snippets(snippets::Action),
    DataFiles(data_files::Action),
    Palette(palette::Action),
    Diagram(diagram::Action),
    Structure(structure::Action),
    Activity(activity::Action),
    Permissions(permissions::Action),
    Sizes(sizes::Action),
    Routines(routines::Action),
    ValueSearch(value_search::Action),
    Backup(backup::Action),
    Designer(designer::Action),
    TestData(test_data::Action),
    TableMenu(table_menu::Action),
    Transaction(transaction::Action),
    Edit(editing::Action),
    CloseWindow(window::Id),
    EngineReady(EngineHandle),
    Engine(Event),

    Form(FormMessage),
    BrowseLocal,
    OpenFile,
    FilePicked(Option<PathBuf>),
    DuckDbMemory,
    NewPostgres,
    NewMySql,
    NewSqlServer,
    NewClickHouse,
    NewOracle,
    NewLibSql,
    Home,
    ToggleSidebar,
    SetSession(bool),
    ToggleEditor,
    FilterTables(String),
    Chart(crate::chart::Action),
    ChartSaved(Result<Option<String>, String>),
    LocalFilePicked(Option<PathBuf>),
    Connect,
    OpenSample,
    FileDropped(PathBuf),
    /// The stored database password and SSH secret.
    StoredPasswordLoaded(Result<(Option<String>, Option<String>), String>),
    BrowseCaFile,
    CaFilePicked(Option<PathBuf>),
    BrowseSshKey,
    SshKeyPicked(Option<PathBuf>),
    /// Trust the SSH host key the server offered, then connect again.
    TrustHostKey,
    Disconnect,
    ToggleConnectionForm,

    ProfilesLoaded(Result<Vec<Profile>, String>),
    ShowHistory(bool),
    History(history::Action),
    HistoryLoaded(Result<HistoryFile, String>),
    HistorySaved(Result<(), String>),
    /// Opens a history entry's SQL in a new tab.
    OpenHistoryEntry(u64),
    ProfileConnect(String),
    ProfileEdit(String),
    NewProfile,
    SaveProfile,
    /// Updated list, plus a warning if the password could not be stored.
    ProfilesSaved(Result<(Vec<Profile>, Option<String>), String>),
    /// Opens or closes a folder of saved connections.
    ToggleProfileFolder(String),
    ImportProfiles,
    /// The connections of the chosen file; `None` if the dialog was closed.
    ProfilesPicked(Result<Option<Vec<Profile>>, String>),
    ExportProfiles,
    ProfilesExported(Result<Option<usize>, String>),
    DeleteProfile(String),
    ConfirmDeleteProfile(String),
    CancelDeleteProfile,

    RefreshTables,
    ToggleTable(usize),
    OpenTable(usize),

    NewTab,
    SelectTab(usize),
    CloseTab(usize),
    CloseActiveTab,
    /// Answers to "save changes before closing?" for the tab in `pending_close`.
    CloseSave,
    CloseDiscard,
    CloseCancel,

    OpenSqlFile,
    SqlFilePicked(Option<PathBuf>),
    SqlFileLoaded(PathBuf, Result<String, String>),
    SaveFile,
    SaveFileAs,
    /// The tab (by number) and the file chosen for it.
    SavePathPicked(u32, Option<PathBuf>),
    FileSaved {
        tab: u32,
        path: PathBuf,
        /// The editor text that was written, to know if edits came in meanwhile.
        text: String,
        result: Result<(), String>,
    },

    EditorAction(text_editor::Action),
    Lines(editor::LineAction),
    Undo,
    Redo,
    Format(formatting::Action),
    /// Save the renderer for the next start.
    SetTheme(ui::Appearance),
    Zoom(ui::Zoom),
    SetRenderer(Renderer),
    RendererSaved(Result<(), String>),
    Find(crate::find::Action),
    Complete(Completion),
    Run(RunScope),
    ConfirmRun,
    Params(params::Action),
    Plan(plan::Action),
    Cancel,

    Filter(Action),
    GridScrolled(Viewport),
    LoadMore,
    /// Shows another result of the script.
    ShowResult(usize),
    GridSelect(Selection),
    /// Tab: the next or previous field.
    Tab {
        backwards: bool,
    },
    /// A key for the results, unless a field is taking what is typed.
    GridKey(Box<Message>),
    /// Goes between the editor and the results. The answer to whether the
    /// editor has the focus comes back in the same message.
    SwitchPane(Option<bool>),
    Grid(crate::grid::GridAction),
    OpenInspector,
    ToggleInspector,
    InspectorRaw(bool),
    InspectorProfile(bool),
    ResizeColumn {
        index: usize,
        width: f32,
        extra: f32,
    },
    AutoFitColumns,
    CopyCell,
    CopyRowAs(crate::grid::CopyFormat),
    CopySelectionAs(crate::grid::CopyFormat),
    ExportFormatPicked(ExportChoice),
    Export,
    CancelExport,
    /// The chosen file and format, for the query that was shown when export started.
    ExportPathPicked(QueryId, ExportChoice, Option<PathBuf>),

    Import(ImportAction),
}

#[derive(Clone, Copy)]
enum CloseTarget {
    Workspace,
    Window(window::Id),
}

struct PendingRun {
    sql: String,
    /// `sql` with its parameters filled in.
    bound: String,
    operation: &'static str,
    scope: RunScope,
}

pub struct App {
    safety: crate::safety::Safety,
    pending_run: Option<PendingRun>,
    prompt: Option<params::Prompt>,
    /// Last value of each query parameter, by name.
    params: std::collections::BTreeMap<String, params::Field>,
    palette: Option<palette::Palette>,
    snippets: Option<snippets::Library>,
    diagram: Option<Diagram>,
    structure: Option<structure::View>,
    activity: Option<activity::View>,
    permissions: Option<permissions::View>,
    sizes: Option<sizes::View>,
    /// Functions and procedures, while their list is open in the explorer.
    routines: Option<routines::List>,
    value_search: value_search::View,
    backup: backup::View,
    designer: Option<designer::View>,
    test_data: Option<test_data::View>,
    table_menu: Option<table_menu::Popup>,
    /// What to say when the tables arrive after a change.
    changed_table: Option<String>,
    /// A script changed tables that the explorer has not listed again.
    stale_tables: bool,
    files: data_files::Browser,
    editing: Option<Editing>,
    pending_edit: Option<QueryId>,
    transaction: Option<transaction::Transaction>,
    /// What to do once the open transaction ends, if it would close the connection.
    leaving: Option<Box<Message>>,
    engine: Option<EngineHandle>,
    store: Option<ProfileStore>,
    profiles: Vec<Profile>,
    closed_folders: std::collections::HashSet<String>,
    pending_delete: Option<String>,
    history: History,
    history_open: bool,
    form: ConnectionForm,
    form_open: bool,
    home: bool,
    sidebar_open: bool,
    session_enabled: Option<bool>,
    editor_expanded: bool,
    filter: String,
    connection: ConnectionState,
    tables: Vec<TableNode>,
    keys: Keys,
    /// Never empty: closing the last tab opens a fresh one.
    tabs: Vec<QueryTab>,
    active_tab: usize,
    /// Number of the tab with unsaved changes the user asked to close.
    pending_close: Option<u32>,
    closing: Option<CloseTarget>,
    next_tab_number: u32,
    next_query_id: QueryId,
    notice: Option<String>,
    format_options: castordb_core::format::FormatOptions,
    format_store: Option<formatting::Store>,
    format_options_open: bool,
    /// The renderer chosen for the next start; this process keeps its own.
    renderer: Renderer,
    /// The CSV import wizard, shown over the workspace while open.
    import: Option<ImportWizard>,
    /// What to open once the engine is ready (from the command line).
    startup: Option<Startup>,
}

/// The connection's foreign keys, loaded once a table preview shows rows.
#[derive(Default)]
enum Keys {
    #[default]
    Unknown,
    Loading(QueryId),
    Ready(Arc<Schema>),
    /// Not asked again until the tables are refreshed.
    Failed,
}

/// A database given on the command line: `castordb file.db` or
/// `castordb postgres://user@host/db`, `castordb mysql://user@host/db`,
/// `castordb sqlserver://user@host/db`, `castordb clickhouse://user@host/db`,
/// `castordb oracle://user@host/service` or `castordb libsql://host`.
#[derive(Debug, Clone, PartialEq)]
pub enum Startup {
    Local(PathBuf),
    Postgres(PostgresConfig),
    MySql(MySqlConfig),
    SqlServer(SqlServerConfig),
    ClickHouse(ClickHouseConfig),
    Oracle(OracleConfig),
    LibSql(LibSqlConfig),
}

impl Startup {
    pub fn parse(argument: &OsStr) -> Result<Self, String> {
        let text = argument.to_string_lossy();
        if text.starts_with("postgres://") || text.starts_with("postgresql://") {
            PostgresConfig::from_url(&text)
                .map(Self::Postgres)
                .map_err(|error| error.to_string())
        } else if text.starts_with("mysql://") || text.starts_with("mariadb://") {
            MySqlConfig::from_url(&text)
                .map(Self::MySql)
                .map_err(|error| error.to_string())
        } else if text.starts_with("sqlserver://") || text.starts_with("mssql://") {
            SqlServerConfig::from_url(&text)
                .map(Self::SqlServer)
                .map_err(|error| error.to_string())
        } else if text.starts_with("clickhouse://") || text.starts_with("ch://") {
            ClickHouseConfig::from_url(&text)
                .map(Self::ClickHouse)
                .map_err(|error| error.to_string())
        } else if text.starts_with("oracle://") || text.starts_with("oracledb://") {
            OracleConfig::from_url(&text)
                .map(Self::Oracle)
                .map_err(|error| error.to_string())
        } else if text.starts_with("libsql://") {
            LibSqlConfig::from_url(&text)
                .map(Self::LibSql)
                .map_err(|error| error.to_string())
        } else {
            Ok(Self::Local(PathBuf::from(argument)))
        }
    }
}

impl App {
    /// Boot function: opens the database named on the command line, if any.
    pub fn new() -> (Self, Task<Message>) {
        let (startup, notice) = match std::env::args_os().nth(1).map(|arg| Startup::parse(&arg)) {
            Some(Ok(startup)) => (Some(startup), None),
            Some(Err(error)) => (None, Some(error)),
            None => (None, None),
        };
        let (mut app, task) = Self::with_startup(startup);
        if notice.is_some() {
            app.notice = notice;
        }
        (app, task)
    }

    pub fn with_startup(startup: Option<Startup>) -> (Self, Task<Message>) {
        let (store, notice) = match ProfileStore::default_location() {
            Ok(store) => (Some(store), None),
            Err(error) => (None, Some(format!("Saved connections unavailable: {error}"))),
        };
        let load = match store.clone() {
            Some(store) => Task::perform(
                profiles::run_blocking(move || store.load()),
                Message::ProfilesLoaded,
            ),
            None => Task::none(),
        };
        let history_store = HistoryStore::default_location();
        let load_history = match history_store.clone() {
            Some(store) => Task::perform(
                history::run_blocking(move || store.load()),
                Message::HistoryLoaded,
            ),
            None => Task::none(),
        };
        let format_store = formatting::Store::default_location();
        let load_format = match format_store.clone() {
            Some(store) => Task::perform(run_io(move || store.load()), |result| {
                Message::Format(formatting::Action::Loaded(result))
            }),
            None => Task::none(),
        };
        let load = Task::batch([load, load_history, load_format]);
        let mut app = Self::empty(startup, store, History::new(history_store), notice);
        app.format_store = format_store;
        (app, load)
    }

    fn empty(
        startup: Option<Startup>,
        store: Option<ProfileStore>,
        history: History,
        notice: Option<String>,
    ) -> Self {
        Self {
            palette: None,
            snippets: None,
            diagram: None,
            structure: None,
            activity: None,
            permissions: None,
            sizes: None,
            routines: None,
            value_search: Default::default(),
            backup: Default::default(),
            designer: None,
            test_data: None,
            table_menu: None,
            changed_table: None,
            stale_tables: false,
            files: Default::default(),
            editing: None,
            pending_edit: None,
            transaction: None,
            leaving: None,
            safety: Default::default(),
            pending_run: None,
            prompt: None,
            params: Default::default(),
            engine: None,
            store,
            profiles: Vec::new(),
            closed_folders: Default::default(),
            pending_delete: None,
            history,
            history_open: false,
            form: ConnectionForm::default(),
            form_open: true,
            home: startup.is_none(),
            sidebar_open: true,
            session_enabled: None,
            editor_expanded: false,
            filter: String::new(),
            connection: ConnectionState::Disconnected,
            tables: Vec::new(),
            keys: Keys::default(),
            tabs: vec![QueryTab::new(1)],
            active_tab: 0,
            pending_close: None,
            closing: None,
            next_tab_number: 2,
            next_query_id: 1,
            notice,
            format_options: Default::default(),
            format_store: None,
            format_options_open: false,
            renderer: Renderer::current(),
            import: None,
            startup,
        }
    }

    pub fn title(&self) -> String {
        match &self.connection {
            ConnectionState::Connected { label, .. } => format!("CastorDB — {label}"),
            _ => String::from("CastorDB"),
        }
    }

    pub(crate) fn save_look(&self) -> Task<Message> {
        let Some(store) = rendering::Store::default_location() else {
            return Task::none();
        };
        let (renderer, appearance, zoom) = (self.renderer, ui::appearance(), ui::zoom());
        Task::perform(
            run_io(move || store.save(renderer, appearance, zoom)),
            Message::RendererSaved,
        )
    }

    pub fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            window::close_requests().map(Message::CloseWindow),
            if self.palette.is_some() {
                event::listen_with(palette::navigation)
            } else if self.snippets.is_some() {
                event::listen_with(snippets::navigation)
            } else if self.prompt.is_some() {
                event::listen_with(params::navigation)
            } else if self.table_menu.is_some() {
                event::listen_with(table_menu::navigation)
            } else if self.permissions.is_some() {
                event::listen_with(permissions::navigation)
            } else {
                keyboard::listen().filter_map(global_shortcut)
            },
            event::listen_with(dropped_file),
            if self.activity.is_some() {
                iced::time::every(activity::EVERY).map(|_| Message::Activity(activity::Action::Refresh))
            } else {
                Subscription::none()
            },
        ])
    }

    fn tab(&self) -> &QueryTab {
        // `active_tab` is kept in range by every tab operation.
        &self.tabs[self.active_tab]
    }

    fn tab_mut(&mut self) -> &mut QueryTab {
        &mut self.tabs[self.active_tab]
    }

    fn tab_of_query(&mut self, id: QueryId) -> Option<&mut QueryTab> {
        self.tabs.iter_mut().find(|tab| tab.query == Some(id))
    }

    /// Lists the tables again after a script that changed them. An open
    /// transaction hides its changes from the explorer: that waits for its end.
    fn run_over(&mut self, id: QueryId) {
        self.stale_tables |= self
            .tab_of_query(id)
            .is_some_and(|tab| std::mem::take(&mut tab.changes_tables));
        if self.transaction.is_none() && std::mem::take(&mut self.stale_tables) {
            self.send(Request::RefreshTables);
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        // The result belongs to the original selection, even after a tab switch.
        // A redraw must not dismiss a popup or disturb the current tab.
        if matches!(message, Message::Grid(crate::grid::GridAction::StatsReady)) {
            return Task::none();
        }
        // In selection keeps its block on the same text through edits made
        // outside the find bar (typing, undo, redo, line actions, formatting).
        let edits = matches!(
            message,
            Message::EditorAction(text_editor::Action::Edit(_))
                | Message::Undo
                | Message::Redo
                | Message::Lines(_)
                | Message::Format(_)
        );
        let before = (edits && !self.home && self.tab().find.as_ref().is_some_and(|f| f.scope.is_some()))
            .then(|| self.tab().editor.text());
        let task = self.handle(message);
        if let Some(before) = before {
            let tab = self.tab_mut();
            let after = tab.editor.text();
            if let Some(find) = &mut tab.find {
                find.follow_edit(&before, &after);
            }
        }
        task
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        if let Message::Tab { backwards } = message {
            // Fields behind a question must not take what is typed.
            if self.pending_run.is_some() || self.leaving.is_some() || self.palette.is_some() {
                return Task::none();
            }
            let scope = self.import.is_some().then(|| IMPORT.into());
            return crate::focus::step(backwards, scope);
        }
        if self.snippets.is_some() {
            match message {
                Message::Cancel => return self.snippet_action(snippets::Action::Close),
                Message::CloseWindow(id) => {
                    let task = self.snippet_action(snippets::Action::Close);
                    return if self.snippets.is_some() {
                        task
                    } else {
                        self.request_close_all(CloseTarget::Window(id))
                    };
                }
                Message::Snippets(_)
                | Message::Engine(_)
                | Message::EngineReady(_)
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::ProfilesSaved(_)
                | Message::ProfilesLoaded(_)
                | Message::ChartSaved(_)
                | Message::FileSaved { .. }
                | Message::SavePathPicked(..)
                | Message::ExportPathPicked(..)
                | Message::RendererSaved(_)
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => {}
                _ => return Task::none(),
            }
        }
        // Keep the form and credential lookup bound to one connection attempt.
        if matches!(self.connection, ConnectionState::Connecting)
            && matches!(
                &message,
                Message::Connect
                    | Message::Form(_)
                    | Message::ProfileConnect(_)
                    | Message::ProfileEdit(_)
                    | Message::NewProfile
                    | Message::DuckDbMemory
                    | Message::NewPostgres
                    | Message::NewMySql
                    | Message::NewSqlServer
                    | Message::NewClickHouse
                    | Message::NewOracle
                    | Message::NewLibSql
                    | Message::OpenSample
                    | Message::FileDropped(_)
                    | Message::FilePicked(_)
                    | Message::LocalFilePicked(_)
                    | Message::Disconnect
            )
        {
            return Task::none();
        }
        if self.table_menu_holds(&message) {
            return Task::none();
        }
        if self.pending_run.is_some() || self.prompt.is_some() {
            match &message {
                Message::Cancel => {
                    self.pending_run = None;
                    self.prompt = None;
                    return iced::widget::operation::focus("sql-editor");
                }
                Message::ConfirmRun | Message::Params(_) => {}
                Message::Engine(Event::Connected { .. } | Event::ConnectFailed(_) | Event::Disconnected)
                | Message::CloseWindow(_)
                | Message::SqlFileLoaded(..)
                | Message::FilePicked(_)
                | Message::SqlFilePicked(_)
                | Message::LocalFilePicked(_)
                | Message::Import(_) => {
                    self.pending_run = None;
                    self.prompt = None;
                }
                Message::Engine(_)
                | Message::ChartSaved(_)
                | Message::FileSaved { .. }
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::ProfilesSaved(_)
                | Message::ProfilesLoaded(_)
                | Message::SavePathPicked(..)
                | Message::ExportPathPicked(..) => {}
                _ => return Task::none(),
            }
        }
        if self.palette.is_some() {
            match &message {
                Message::Palette(_) => {}
                Message::Engine(Event::Connected { .. } | Event::ConnectFailed(_) | Event::Disconnected)
                | Message::CloseWindow(_)
                | Message::FileDropped(_)
                | Message::SqlFileLoaded(..)
                | Message::Import(_) => self.palette = None,
                Message::Engine(_)
                | Message::EngineReady(_)
                | Message::ProfilesLoaded(_)
                | Message::ProfilesSaved(_)
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::ChartSaved(_)
                | Message::FileSaved { .. }
                | Message::StoredPasswordLoaded(_)
                | Message::ExportPathPicked(..)
                | Message::FilePicked(_)
                | Message::SqlFilePicked(_)
                | Message::LocalFilePicked(_)
                | Message::SavePathPicked(..)
                | Message::RendererSaved(_)
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => {}
                _ => return Task::none(),
            }
        }
        if self.files.open {
            match message {
                Message::Cancel => return self.close_files(),
                Message::CloseWindow(id) => {
                    let _ = self.close_files();
                    return self.request_close_all(CloseTarget::Window(id));
                }
                Message::FileDropped(path) => return self.file_action(data_files::Action::Add(vec![path])),
                Message::DataFiles(_)
                | Message::Engine(_)
                | Message::ChartSaved(_)
                | Message::FileSaved { .. }
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::ProfilesSaved(_)
                | Message::ProfilesLoaded(_)
                | Message::RendererSaved(_)
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => {}
                _ => return Task::none(),
            }
        }
        if let Some(designer) = &self.designer {
            match message {
                Message::Designer(_)
                | Message::Engine(_)
                | Message::ChartSaved(_)
                | Message::FileSaved { .. }
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::ProfilesSaved(_)
                | Message::ProfilesLoaded(_)
                | Message::RendererSaved(_)
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => {}
                Message::Cancel if designer.touched => return Task::none(),
                Message::Cancel => return self.designer_action(designer::Action::Close),
                Message::CloseWindow(id) if !designer.running() => {
                    self.designer = None;
                    return self.request_close_all(CloseTarget::Window(id));
                }
                _ => return Task::none(),
            }
        }
        if let Some(filling) = &self.test_data {
            match message {
                Message::TestData(_)
                | Message::Engine(_)
                | Message::ChartSaved(_)
                | Message::FileSaved { .. }
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::ProfilesSaved(_)
                | Message::ProfilesLoaded(_)
                | Message::RendererSaved(_)
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => {}
                Message::Cancel if filling.touched => return Task::none(),
                Message::Cancel => return self.test_data_action(test_data::Action::Close),
                Message::CloseWindow(id) if !filling.running() => {
                    self.test_data = None;
                    return self.request_close_all(CloseTarget::Window(id));
                }
                _ => return Task::none(),
            }
        }
        if self.diagram.is_some()
            || self.structure.is_some()
            || self.activity.is_some()
            || self.permissions.is_some()
            || self.sizes.is_some()
        {
            match message {
                Message::Cancel
                | Message::Diagram(diagram::Action::Close)
                | Message::Structure(structure::Action::Close)
                | Message::Activity(activity::Action::Close)
                | Message::Permissions(permissions::Action::Close)
                | Message::Sizes(sizes::Action::Close) => {
                    self.diagram = None;
                    self.structure = None;
                    self.activity = None;
                    self.permissions = None;
                    self.sizes = None;
                    return self.tab().grid.restore_scroll();
                }
                Message::CloseWindow(id) => {
                    self.diagram = None;
                    self.structure = None;
                    self.activity = None;
                    self.permissions = None;
                    self.sizes = None;
                    return self.request_close_all(CloseTarget::Window(id));
                }
                Message::Diagram(_)
                | Message::Structure(_)
                | Message::Designer(_)
                | Message::TestData(_)
                | Message::Activity(_)
                | Message::Permissions(_)
                | Message::Sizes(_)
                | Message::ChartSaved(_)
                | Message::Engine(_)
                | Message::FileSaved { .. }
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::ProfilesSaved(_)
                | Message::ProfilesLoaded(_)
                | Message::RendererSaved(_)
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => {}
                _ => return Task::none(),
            }
        }
        if self.value_search.open {
            match message {
                Message::ValueSearch(_)
                | Message::Engine(_)
                | Message::ChartSaved(_)
                | Message::FileSaved { .. }
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::ProfilesSaved(_)
                | Message::ProfilesLoaded(_)
                | Message::RendererSaved(_)
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => {}
                Message::Cancel => return self.value_search_action(value_search::Action::Close),
                Message::CloseWindow(id) => {
                    self.value_search.stop();
                    self.value_search.open = false;
                    return self.request_close_all(CloseTarget::Window(id));
                }
                _ => return Task::none(),
            }
        }
        if self.backup.open {
            match message {
                Message::Backup(_)
                | Message::Engine(_)
                | Message::ChartSaved(_)
                | Message::FileSaved { .. }
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::ProfilesSaved(_)
                | Message::ProfilesLoaded(_)
                | Message::RendererSaved(_)
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => {}
                Message::Cancel => return self.backup_action(backup::Action::Close),
                Message::CloseWindow(id) => {
                    self.backup.open = false;
                    return self.request_close_all(CloseTarget::Window(id));
                }
                _ => return Task::none(),
            }
        }
        // Editing owns the active preview. Global shortcuts cannot run a
        // hidden editor, change tabs or replace the connection underneath it.
        if let Some(editing) = &self.editing {
            match message {
                Message::Edit(action) => return self.edit(action),
                Message::Cancel => return self.edit(editing::Action::Back),
                Message::CloseWindow(id) if !editing.dirty() => {
                    self.editing = None;
                    return self.request_close_all(CloseTarget::Window(id));
                }
                Message::CloseWindow(_) => return self.edit(editing::Action::Exit),
                Message::Engine(_)
                | Message::GridSelect(_)
                | Message::ChartSaved(_)
                | Message::FileSaved { .. }
                | Message::ProfilesLoaded(_)
                | Message::ProfilesSaved(_)
                | Message::HistoryLoaded(_)
                | Message::HistorySaved(_)
                | Message::RendererSaved(_)
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => {}
                Message::GridScrolled(_)
                | Message::Grid(crate::grid::GridAction::PinnedScrolled(_))
                | Message::LoadMore
                    if !editing.saving() => {}
                _ => return Task::none(),
            }
        }
        // Only a live editor interaction may own a popup. Background pages
        // and column lookups must not steal it or reopen a dismissed one.
        if !matches!(
            &message,
            Message::Complete(_)
                | Message::Engine(_)
                | Message::GridScrolled(_)
                | Message::Grid(
                    crate::grid::GridAction::PinnedScrolled(_)
                        | crate::grid::GridAction::HeaderHover(_)
                        | crate::grid::GridAction::HeaderLeave
                )
                | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_))
        ) {
            self.tab_mut().completion = None;
        }
        if self.leaves_transaction(&message) {
            self.leaving = Some(Box::new(message));
            return Task::none();
        }
        match message {
            Message::Transaction(action) => {
                self.transaction_action(action);
                Task::none()
            }
            Message::DataFiles(action) => self.file_action(action),
            Message::Snippets(action) => self.snippet_action(action),
            Message::Palette(action) => self.palette_action(action),
            Message::Cancel if !self.home && self.tab().grid.menu_open() => {
                self.tab_mut().grid.close_menu();
                Task::none()
            }
            Message::Diagram(diagram::Action::Open) => {
                if matches!(self.connection, ConnectionState::Connected { .. }) && self.import.is_none() {
                    let id = self.next_query_id;
                    self.next_query_id += 1;
                    if self.send(Request::LoadSchema { id }) {
                        self.pending_edit = None;
                        self.diagram = Some(Diagram::loading(id));
                    }
                }
                Task::none()
            }
            Message::ValueSearch(action) => self.value_search_action(action),
            Message::Backup(action) => self.backup_action(action),
            Message::Designer(action) => self.designer_action(action),
            Message::TableMenu(action) => self.table_menu_action(action),
            Message::TestData(action) => self.test_data_action(action),
            Message::Routines(action) => {
                self.routines_action(action);
                Task::none()
            }
            Message::Sizes(action) => self.sizes_action(action),
            Message::Activity(action) => {
                self.activity_action(action);
                Task::none()
            }
            Message::Permissions(action) => {
                self.permissions_action(action);
                Task::none()
            }
            Message::Structure(structure::Action::Open(table)) => {
                if matches!(self.connection, ConnectionState::Connected { .. }) && self.import.is_none() {
                    let id = self.next_query_id;
                    self.next_query_id += 1;
                    let view = structure::View::loading(id, table.clone(), self.is_table(&table));
                    if self.send(Request::LoadStructure { id, table }) {
                        self.pending_edit = None;
                        self.structure = Some(view);
                    }
                }
                Task::none()
            }
            Message::Structure(action) => self
                .structure
                .as_mut()
                .map_or_else(Task::none, |view| view.update(action)),
            Message::Diagram(action) => self
                .diagram
                .as_mut()
                .map_or_else(Task::none, |d| d.update(action)),
            Message::CloseWindow(id) => self.request_close_all(CloseTarget::Window(id)),
            Message::Edit(_) if self.safety.read_only => {
                self.notice = Some("Read-only connection. Editing is disabled.".into());
                Task::none()
            }
            Message::Edit(editing::Action::Start) if self.blocked_by_transaction() => Task::none(),
            Message::Edit(editing::Action::Start) => {
                if let (Some(id), Some(table)) = (self.tab().query, self.tab().preview_of.clone()) {
                    if self.send(Request::LoadColumns(table)) {
                        self.pending_edit = Some(id);
                        self.notice = Some("Checking table keys…".into());
                    }
                }
                Task::none()
            }
            Message::Edit(_) => Task::none(),
            Message::EngineReady(handle) => {
                self.engine = Some(handle);
                match self.startup.take() {
                    Some(Startup::Local(path)) => self.open_local_file(path),
                    Some(Startup::Postgres(config)) => {
                        self.form = ConnectionForm::from_postgres(config);
                        self.connect()
                    }
                    Some(Startup::MySql(config)) => {
                        self.form = ConnectionForm::from_mysql(config);
                        self.connect()
                    }
                    Some(Startup::SqlServer(config)) => {
                        self.form = ConnectionForm::from_sql_server(config);
                        self.connect()
                    }
                    Some(Startup::ClickHouse(config)) => {
                        self.form = ConnectionForm::from_clickhouse(config);
                        self.connect()
                    }
                    Some(Startup::Oracle(config)) => {
                        self.form = ConnectionForm::from_oracle(config);
                        self.connect()
                    }
                    Some(Startup::LibSql(config)) => {
                        self.form = ConnectionForm::from_libsql(config);
                        self.connect()
                    }
                    None => Task::none(),
                }
            }
            Message::FileDropped(path) if is_sql_file(&path) => self.open_sql_file(path),
            Message::FileDropped(path) if import_wizard::is_import_file(&path) => {
                self.import_action(ImportAction::FilePicked(Some(path)))
            }
            Message::FileDropped(path) if data_reader(&path).is_some() => self.open_data_file(path),
            Message::FileDropped(path) => self.open_local_file(path),
            Message::DuckDbMemory => self.open_local_file(":memory:".into()),
            Message::Home => {
                self.home = true;
                Task::none()
            }
            // Commands invoked through the palette return to Desktop.
            Message::SetSession(_) | Message::Zoom(_) => Task::done(message),
            Message::ToggleSidebar => {
                self.sidebar_open = !self.sidebar_open;
                Task::none()
            }
            Message::SetTheme(appearance) => {
                ui::set_appearance(appearance);
                self.save_look()
            }
            Message::SetRenderer(renderer) => {
                self.renderer = renderer;
                self.notice = Some(match renderer {
                    _ if rendering::overridden() => {
                        "Saved, but the ICED_BACKEND environment variable still picks the renderer.".into()
                    }
                    Renderer::Software => {
                        "Restart CastorDB to draw without the GPU, using less memory.".into()
                    }
                    Renderer::Gpu => {
                        "Restart CastorDB to draw with the GPU, smoother on large screens.".into()
                    }
                });
                self.save_look()
            }
            Message::RendererSaved(Ok(())) => Task::none(),
            Message::RendererSaved(Err(error)) => {
                self.notice = Some(format!("Theme, zoom and renderer not saved: {error}"));
                Task::none()
            }
            Message::ChartSaved(result) => {
                match result {
                    Ok(Some(path)) => self.notice = Some(format!("Saved chart to {path}")),
                    Ok(None) => {}
                    Err(e) => self.notice = Some(format!("Chart export failed. {e}")),
                }
                Task::none()
            }
            Message::Plan(plan::Action::Open) => self.explain(),
            Message::Plan(plan::Action::Close) | Message::Cancel
                if !self.home && self.tab().plan.is_some() =>
            {
                self.tab_mut().plan = None;
                self.tab().grid.restore_scroll()
            }
            Message::Plan(plan::Action::Toggle(index)) => {
                if let Some(plan) = &mut self.tab_mut().plan {
                    plan.toggle(index);
                }
                Task::none()
            }
            Message::Plan(plan::Action::Close) => Task::none(),
            Message::Chart(_)
            | Message::Filter(_)
            | Message::CopyCell
            | Message::CopyRowAs(_)
            | Message::CopySelectionAs(_)
                if self.tab().plan.is_some() =>
            {
                Task::none()
            }
            Message::Chart(crate::chart::Action::Open) => {
                let tab = self.tab_mut();
                if !tab.is_busy() {
                    tab.chart = crate::chart::Chart::new(&tab.grid);
                }
                Task::none()
            }
            Message::Chart(crate::chart::Action::Close) | Message::Cancel
                if !self.home && self.tab().chart.is_some() =>
            {
                self.tab_mut().chart = None;
                self.tab().grid.restore_scroll()
            }
            Message::Chart(action) => {
                let tab = self.tab_mut();
                match &mut tab.chart {
                    Some(chart) => chart.update(action, &tab.grid),
                    None => Task::none(),
                }
            }
            Message::ToggleEditor
            | Message::Run(_)
            | Message::CopyCell
            | Message::CopyRowAs(_)
            | Message::CopySelectionAs(_)
            | Message::Filter(_)
                if self.tab().chart.is_some() =>
            {
                Task::none()
            }
            Message::ToggleEditor if self.home => Task::none(),
            Message::ToggleEditor => {
                self.editor_expanded = !self.editor_expanded;
                if self.editor_expanded {
                    Task::none()
                } else {
                    self.tab().grid.restore_scroll()
                }
            }
            Message::FilterTables(filter) => {
                self.filter = filter;
                Task::none()
            }
            Message::NewPostgres
            | Message::NewMySql
            | Message::NewSqlServer
            | Message::NewClickHouse
            | Message::NewOracle
            | Message::NewLibSql => {
                self.sidebar_open = true;
                self.form_open = true;
                self.form = match message {
                    Message::NewMySql => ConnectionForm::from_mysql(MySqlConfig::default()),
                    Message::NewSqlServer => ConnectionForm::from_sql_server(SqlServerConfig::default()),
                    Message::NewClickHouse => ConnectionForm::from_clickhouse(ClickHouseConfig::default()),
                    Message::NewOracle => ConnectionForm::from_oracle(OracleConfig::default()),
                    Message::NewLibSql => ConnectionForm::from_libsql(LibSqlConfig::default()),
                    _ => ConnectionForm::from_postgres(PostgresConfig::default()),
                };
                self.pending_delete = None;
                Task::none()
            }
            Message::OpenFile => Task::perform(pick_local_file(), Message::FilePicked),
            Message::FilePicked(Some(path)) => self.open_local_file(path),
            Message::FilePicked(None) => Task::none(),
            Message::OpenSample => self.open_sample(),
            Message::OpenTable(index) => self.open_table(index),
            Message::Engine(event) => {
                if self.file_event(&event) {
                    return Task::none();
                }
                let recorded = self.record_history(&event);
                let refresh = match &event {
                    Event::Columns { table, .. } | Event::ColumnsFailed { table, .. } => self
                        .tab()
                        .completion
                        .as_ref()
                        .filter(|menu| menu.pending.contains(table))
                        .map(|menu| menu.explicit),
                    Event::Connected { .. }
                    | Event::Disconnected
                    | Event::Tables(_)
                    | Event::ConnectFailed(_) => {
                        self.tab_mut().completion = None;
                        None
                    }
                    _ => None,
                };
                let task = self.on_engine_event(event);
                if let Some(explicit) = refresh {
                    self.suggest(explicit);
                }
                if recorded {
                    Task::batch([task, self.save_history()])
                } else {
                    task
                }
            }
            Message::ShowHistory(open) => {
                self.history_open = open;
                Task::none()
            }
            Message::History(action) => {
                if self.history.update(action) {
                    self.save_history()
                } else {
                    Task::none()
                }
            }
            Message::HistoryLoaded(Ok(file)) => {
                self.history.loaded(file);
                Task::none()
            }
            Message::HistoryLoaded(Err(error)) => {
                // Never overwrite a file that could not be read.
                self.history.disable_store();
                self.notice = Some(format!("Query history is not saved: {error}"));
                Task::none()
            }
            Message::HistorySaved(Ok(())) => Task::none(),
            Message::HistorySaved(Err(error)) => {
                self.notice = Some(format!("Query history not saved: {error}"));
                Task::none()
            }
            Message::OpenHistoryEntry(id) => match self.history.entry(id).map(|entry| entry.sql.clone()) {
                Some(sql) => {
                    let mut tab = QueryTab::new(self.next_tab_number);
                    self.next_tab_number += 1;
                    tab.editor = text_editor::Content::with_text(&sql);
                    self.tabs.push(tab);
                    Task::batch([
                        self.select_tab(self.tabs.len() - 1),
                        iced::widget::operation::focus("sql-editor"),
                    ])
                }
                None => Task::none(),
            },

            Message::Form(message) => {
                if let Some(notice) = self.form.update(message) {
                    self.notice = Some(notice);
                }
                Task::none()
            }
            Message::BrowseLocal => Task::perform(pick_local_file(), Message::LocalFilePicked),
            Message::LocalFilePicked(Some(path)) => {
                if let Some(kind) = local_driver(&path) {
                    self.form.kind = kind;
                }
                self.form.local_path = path.display().to_string();
                Task::none()
            }
            Message::LocalFilePicked(None) => Task::none(),
            Message::BrowseCaFile => Task::perform(pick_ca_file(), Message::CaFilePicked),
            Message::CaFilePicked(path) => {
                if let Some(path) = path {
                    self.form.ca_file = path.display().to_string();
                }
                Task::none()
            }
            Message::BrowseSshKey => Task::perform(pick_ssh_key(), Message::SshKeyPicked),
            Message::SshKeyPicked(path) => {
                if let Some(path) = path {
                    self.form.ssh.key_path = path.display().to_string();
                }
                Task::none()
            }
            Message::TrustHostKey => {
                self.form.trust_host_key();
                self.notice = Some(String::from(
                    "Host key trusted: save the connection to remember it",
                ));
                self.connect()
            }
            Message::Connect => self.connect(),
            Message::StoredPasswordLoaded(Ok((password, ssh_secret))) => {
                if !self.form.windows_auth && password.is_none() && self.form.password.is_empty() {
                    self.notice = Some(String::from("No saved password found: type it and connect again"));
                }
                self.connect_with(password, ssh_secret);
                Task::none()
            }
            Message::StoredPasswordLoaded(Err(error)) => {
                self.connection = ConnectionState::Disconnected;
                self.notice = Some(format!("Could not read the saved password: {error}"));
                Task::none()
            }
            Message::Disconnect => {
                self.send(Request::Disconnect);
                Task::none()
            }
            Message::ToggleConnectionForm => {
                self.form_open = !self.form_open;
                Task::none()
            }

            Message::ProfilesLoaded(Ok(profiles)) => {
                self.profiles = profiles;
                Task::none()
            }
            Message::ProfilesLoaded(Err(error)) => {
                self.notice = Some(format!("Could not load saved connections: {error}"));
                Task::none()
            }
            Message::ProfileConnect(id) => {
                let Some(profile) = self.profiles.iter().find(|profile| profile.id == id) else {
                    return Task::none();
                };
                self.form = ConnectionForm::from_profile(profile);
                self.pending_delete = None;
                self.connect()
            }
            Message::ProfileEdit(id) => {
                if let Some(profile) = self.profiles.iter().find(|profile| profile.id == id) {
                    self.form = ConnectionForm::from_profile(profile);
                    self.form_open = true;
                    self.pending_delete = None;
                }
                Task::none()
            }
            Message::NewProfile => {
                self.form = ConnectionForm::default();
                self.form_open = true;
                self.pending_delete = None;
                Task::none()
            }
            Message::SaveProfile => self.save_profile(),
            Message::ProfilesSaved(Ok((profiles, warning))) => {
                self.profiles = profiles;
                self.notice = Some(warning.unwrap_or_else(|| String::from("Saved connections updated")));
                Task::none()
            }
            Message::ProfilesSaved(Err(error)) => {
                self.notice = Some(format!("Could not save connections: {error}"));
                Task::none()
            }
            Message::ToggleProfileFolder(folder) => {
                if !self.closed_folders.remove(&folder) {
                    self.closed_folders.insert(folder);
                }
                Task::none()
            }
            Message::ImportProfiles => Task::perform(
                async {
                    let Some(file) = profile_dialog().pick_file().await else {
                        return Ok(None);
                    };
                    let store = ProfileStore::at(file.path().to_owned());
                    profiles::run_blocking(move || store.load().map(Some)).await
                },
                Message::ProfilesPicked,
            ),
            Message::ProfilesPicked(Ok(None)) | Message::ProfilesExported(Ok(None)) => Task::none(),
            Message::ProfilesPicked(Ok(Some(imported))) => self.merge_profiles(&imported),
            Message::ProfilesPicked(Err(error)) => {
                self.notice = Some(format!("Could not import connections: {error}"));
                Task::none()
            }
            Message::ExportProfiles => {
                let profiles = self.profiles.clone();
                let own = self.store.as_ref().map(|store| store.path().to_owned());
                Task::perform(
                    async move {
                        let dialog = profile_dialog().set_file_name("castordb-connections.toml");
                        let Some(file) = dialog.save_file().await else {
                            return Ok(None);
                        };
                        let path = file.path().to_owned();
                        if Some(&path) == own.as_ref() {
                            return Err(
                                "CastorDB keeps your connections in that file. Choose another name.".into(),
                            );
                        }
                        let count = profiles.len();
                        profiles::run_blocking(move || profiles::export(path, &profiles))
                            .await
                            .map(|()| Some(count))
                    },
                    Message::ProfilesExported,
                )
            }
            Message::ProfilesExported(Ok(Some(count))) => {
                self.notice = Some(format!("Exported {count} connections, without passwords"));
                Task::none()
            }
            Message::ProfilesExported(Err(error)) => {
                self.notice = Some(format!("Could not export connections: {error}"));
                Task::none()
            }
            Message::DeleteProfile(id) => {
                self.pending_delete = Some(id);
                Task::none()
            }
            Message::CancelDeleteProfile => {
                self.pending_delete = None;
                Task::none()
            }
            Message::ConfirmDeleteProfile(id) => self.delete_profile(&id),
            Message::RefreshTables => {
                self.send(Request::RefreshTables);
                Task::none()
            }
            Message::ToggleTable(index) => {
                self.toggle_table(index);
                Task::none()
            }

            Message::NewTab => {
                self.tabs.push(QueryTab::new(self.next_tab_number));
                self.next_tab_number += 1;
                Task::batch([
                    self.select_tab(self.tabs.len() - 1),
                    iced::widget::operation::focus("sql-editor"),
                ])
            }
            Message::SelectTab(index) => self.select_tab(index),
            Message::CloseTab(index) => self.request_close(index),
            Message::CloseActiveTab if self.home => self.select_tab(self.active_tab),
            Message::CloseActiveTab => self.request_close(self.active_tab),
            Message::CloseSave => match self.pending_close.and_then(|number| self.tab_index(number)) {
                Some(index) => self.save_tab(index, false),
                None => Task::none(),
            },
            Message::CloseDiscard => match self
                .pending_close
                .take()
                .and_then(|number| self.tab_index(number))
            {
                Some(index) => self.close_tab(index),
                None => Task::none(),
            },
            Message::CloseCancel => {
                self.closing = None;
                self.pending_close = None;
                Task::none()
            }

            Message::OpenSqlFile => Task::perform(pick_sql_file(), Message::SqlFilePicked),
            Message::SqlFilePicked(Some(path)) => self.open_sql_file(path),
            Message::SqlFilePicked(None) => Task::none(),
            Message::SqlFileLoaded(path, Ok(contents)) => self.show_sql_file(path, &contents),
            Message::SqlFileLoaded(path, Err(error)) => {
                self.notice = Some(format!("Could not open {}: {error}", path.display()));
                Task::none()
            }
            // Like running SQL, saving from the Home screen would act on a hidden tab.
            Message::SaveFile | Message::SaveFileAs if self.home => Task::none(),
            Message::SaveFile => self.save_tab(self.active_tab, false),
            Message::SaveFileAs => self.save_tab(self.active_tab, true),
            Message::SavePathPicked(number, Some(path)) => match self.tab_index(number) {
                Some(index) => self.write_tab(index, path),
                None => Task::none(),
            },
            Message::SavePathPicked(number, None) => {
                if self.pending_close == Some(number) {
                    self.closing = None;
                    self.pending_close = None;
                }
                Task::none()
            }
            Message::FileSaved {
                tab,
                path,
                text,
                result,
            } => self.on_file_saved(tab, path, text, result),

            Message::Complete(action) => self.complete(action),
            Message::Undo
            | Message::Redo
            | Message::Lines(_)
            | Message::Format(formatting::Action::Run)
            | Message::Find(_)
                if self.home =>
            {
                Task::none()
            }
            Message::Find(action) => self.find(action),
            Message::Lines(action) => {
                let tab = self.tab_mut();
                if action.apply(&mut tab.editor, &mut tab.undo) {
                    self.editor_replaced();
                }
                iced::widget::operation::focus("sql-editor")
            }
            Message::Undo | Message::Redo => {
                let tab = self.tab_mut();
                let changed = if matches!(message, Message::Undo) {
                    tab.undo.undo(&mut tab.editor)
                } else {
                    tab.undo.redo(&mut tab.editor)
                };
                if changed {
                    self.editor_replaced();
                }
                Task::none()
            }
            Message::Format(action) => self.format(action),
            Message::EditorAction(action) => {
                use text_editor::{
                    Action::Edit,
                    Edit::{Backspace, Delete, Insert},
                };
                let automatic = matches!(action, Edit(Insert(_) | Backspace | Delete));
                let edit = matches!(action, text_editor::Action::Edit(_));
                if edit {
                    self.tab_mut().plan = None;
                    self.tab_mut().detach_preview();
                }
                let tab = self.tab_mut();
                tab.undo.record(&tab.editor, &action);
                crate::editor::perform(&mut tab.editor, action);
                if edit {
                    self.tab_mut().refresh_dirty();
                }
                if automatic {
                    self.suggest(false);
                }
                Task::none()
            }
            // Keyboard shortcuts must never run SQL or copy data from a hidden tab.
            Message::Run(_)
            | Message::CopyCell
            | Message::CopyRowAs(_)
            | Message::CopySelectionAs(_)
            | Message::Cancel
                if self.home =>
            {
                Task::none()
            }
            Message::Run(_) if !matches!(self.connection, ConnectionState::Connected { .. }) => {
                self.notice = Some("Connect a database to run SQL".into());
                Task::none()
            }
            Message::ConfirmRun => {
                if let Some(run) = self.pending_run.take() {
                    if matches!(self.connection, ConnectionState::Connected { .. }) && !self.safety.read_only
                    {
                        return self.execute_sql(run.sql, run.bound);
                    }
                }
                Task::none()
            }
            Message::Params(action) => self.param_action(action),
            Message::Run(scope) => {
                self.editor_expanded = false;
                self.execute(scope)
            }
            Message::Cancel if !self.tab().is_busy() && self.tab().find.is_some() => {
                self.tab_mut().find = None;
                Task::none()
            }
            Message::Cancel if self.tab().exporting.is_some() => {
                self.cancel_export();
                Task::none()
            }
            Message::Cancel => {
                let tab = self.tab();
                if let Some(id) = tab.query.filter(|_| tab.is_busy()) {
                    self.send(Request::Cancel { id });
                }
                Task::none()
            }

            Message::Filter(action) => self.filter_results(action),
            Message::GridScrolled(viewport) => {
                let task = self.tab_mut().grid.on_scroll(viewport);
                if self.tab_mut().grid.begin_fetch_if_needed() {
                    self.fetch_more();
                }
                task
            }
            Message::ShowResult(index) => {
                let tab = self.tab_mut();
                tab.show_result(index);
                tab.grid.restore_scroll()
            }
            Message::LoadMore => {
                if self.tab_mut().grid.begin_fetch() {
                    self.fetch_more();
                }
                Task::none()
            }
            Message::GridSelect(selection) => {
                let grid = &mut self.tab_mut().grid;
                grid.select(selection);
                if grid.inspecting() {
                    crate::inspector::Inspector::scroll_top()
                } else {
                    Task::none()
                }
            }
            Message::GridKey(key)
                if matches!(*key, Message::ToggleInspector) && self.tab().grid.selected_row().is_none() =>
            {
                Task::none()
            }
            Message::GridKey(key) if matches!(*key, Message::CopyCell) && !self.grid_shown() => {
                self.handle(*key)
            }
            Message::GridKey(key) if self.grid_shown() => crate::focus::unless_typing(*key),
            Message::SwitchPane(None) => {
                iced::widget::operation::is_focused(EDITOR).map(|focused| Message::SwitchPane(Some(focused)))
            }
            Message::SwitchPane(Some(false)) => iced::widget::operation::focus(EDITOR),
            Message::SwitchPane(Some(true)) if self.grid_shown() => {
                let step = GridAction::Step {
                    step: Step::First,
                    extend: false,
                };
                let select = match self.tab().grid.selected_row() {
                    Some(_) => Task::none(),
                    None => self.grid_action(step),
                };
                Task::batch([crate::focus::clear(), select])
            }
            Message::Tab { .. } | Message::GridKey(_) | Message::SwitchPane(Some(true)) => Task::none(),
            Message::Grid(action) => self.grid_action(action),
            Message::OpenInspector => self.tab_mut().grid.inspect(true),
            Message::ToggleInspector => {
                let grid = &mut self.tab_mut().grid;
                let open = !grid.inspecting();
                let task = grid.inspect(open);
                // The panel takes room from the grid and could cover the cell.
                let show = if open { grid.show_selected() } else { Task::none() };
                Task::batch([task, show])
            }
            Message::InspectorRaw(raw) => self.tab_mut().grid.show_raw(raw),
            Message::InspectorProfile(open) => self.tab_mut().grid.profile(open),
            Message::AutoFitColumns => self.tab_mut().grid.auto_fit(),
            Message::ResizeColumn { index, width, extra } => {
                self.tab_mut().grid.resize(index, width, extra);
                Task::none()
            }
            Message::CopyCell => match self.tab().grid.selected_text() {
                Some((value, what)) => {
                    self.notice = Some(format!("{what} copied to clipboard"));
                    iced::clipboard::write(value)
                }
                None => {
                    self.notice = Some(String::from(
                        "Click a cell, or a row number for the whole row, then copy",
                    ));
                    Task::none()
                }
            },
            Message::CopyRowAs(CopyFormat::Insert) => {
                let grid = &self.tab().grid;
                let row = grid.selected_row().map(|row| vec![row.clone()]);
                let row = row.ok_or("Click a cell or a row number, then copy the row");
                self.copy_insert("Row", row.map(|row| (grid.columns().to_vec(), row)))
            }
            Message::CopySelectionAs(CopyFormat::Insert) => {
                self.copy_insert("Selection", self.tab().grid.selection_rows())
            }
            Message::CopyRowAs(format) => match self.tab().grid.selected_row_as(format) {
                Some(value) => {
                    self.notice = Some(format!("Row copied as {format}"));
                    iced::clipboard::write(value)
                }
                None => {
                    self.notice = Some(String::from("Click a cell or a row number, then copy the row"));
                    Task::none()
                }
            },
            Message::CopySelectionAs(format) => match self.tab().grid.selection_as(format) {
                Ok(value) => {
                    self.notice = Some(format!("Selection copied as {format}"));
                    iced::clipboard::write(value)
                }
                Err(reason) => {
                    self.notice = Some(reason.into());
                    Task::none()
                }
            },
            Message::ExportFormatPicked(format) => {
                self.tab_mut().export_format = format;
                Task::none()
            }
            Message::Export => match self.tab().query {
                Some(id) => {
                    let format = self.tab().export_format;
                    let name = match (format, &self.tab().preview_of) {
                        (ExportChoice::Insert(_), Some(table)) => table.name.clone(),
                        _ => "results".into(),
                    };
                    Task::perform(pick_export_path(format, name), move |path| {
                        Message::ExportPathPicked(id, format, path)
                    })
                }
                None => Task::none(),
            },
            Message::ExportPathPicked(id, format, Some(path)) => {
                self.export(id, format, path);
                Task::none()
            }
            Message::ExportPathPicked(_, _, None) => Task::none(),
            Message::CancelExport => {
                self.cancel_export();
                Task::none()
            }
            Message::Import(action) => self.import_action(action),
        }
    }

    fn import_action(&mut self, action: ImportAction) -> Task<Message> {
        if self.safety.read_only && self.import.is_none() {
            self.notice = Some("Read-only connection. Importing is disabled.".into());
            return Task::none();
        }
        if matches!(action, ImportAction::Open | ImportAction::FilePicked(Some(_)))
            && self.import.is_none()
            && self.blocked_by_transaction()
        {
            return Task::none();
        }
        let effect = match (&mut self.import, action) {
            (Some(wizard), action) => wizard.update(action),
            (None, action @ (ImportAction::Open | ImportAction::FilePicked(Some(_)))) => {
                if !matches!(self.connection, ConnectionState::Connected { .. }) {
                    self.notice = Some(String::from("Connect to a database to import a file"));
                    return Task::none();
                }
                match action {
                    ImportAction::FilePicked(Some(path)) => {
                        let id = self.next_query_id;
                        self.next_query_id += 1;
                        let (wizard, effect) = ImportWizard::new(id, path);
                        self.import = Some(wizard);
                        effect
                    }
                    _ => ImportEffect::PickFile,
                }
            }
            (None, _) => ImportEffect::None,
        };
        self.import_effect(effect)
    }

    fn import_effect(&mut self, effect: ImportEffect) -> Task<Message> {
        match effect {
            ImportEffect::None => {}
            ImportEffect::PickFile => {
                return Task::perform(import_wizard::pick_import_file(), |path| {
                    Message::Import(ImportAction::FilePicked(path))
                })
            }
            ImportEffect::Preview {
                generation,
                path,
                options,
            } => {
                return Task::perform(import_wizard::load_preview(path, options), move |result| {
                    Message::Import(ImportAction::Previewed(generation, result))
                })
            }
            ImportEffect::LoadColumns(table) => {
                let driver = self.connection.driver();
                let known = self.tables.iter().find_map(|node| match &node.columns {
                    ColumnsState::Loaded(columns) if node.info.table == table => Some(columns),
                    _ => None,
                });
                match (known, &mut self.import) {
                    (Some(columns), Some(wizard)) => wizard.columns_loaded(driver, &table, Ok(columns)),
                    _ => {
                        self.send(Request::LoadColumns(table));
                    }
                }
            }
            ImportEffect::Start(plan) => {
                let Some(id) = self.import.as_ref().map(ImportWizard::id) else {
                    return Task::none();
                };
                if !self.send(Request::Import { id, plan }) {
                    if let Some(wizard) = &mut self.import {
                        wizard.on_failed(String::from("The database engine is not available"));
                    }
                }
            }
            ImportEffect::Cancel(id) => {
                self.send(Request::Cancel { id });
            }
            ImportEffect::Close => self.import = None,
            ImportEffect::OpenTable(table) => {
                self.import = None;
                // A new PostgreSQL table lands in the default schema.
                let index = self
                    .tables
                    .iter()
                    .position(|node| node.info.table == table)
                    .or_else(|| {
                        self.tables
                            .iter()
                            .position(|node| table.schema.is_none() && node.info.table.name == table.name)
                    });
                if let Some(index) = index {
                    return self.open_table(index);
                }
            }
        }
        Task::none()
    }

    /// Closes the import wizard unless an import is running (it reports its end itself).
    fn close_idle_import(&mut self) {
        if self.import.as_ref().is_some_and(|wizard| !wizard.is_running()) {
            self.import = None;
        }
    }

    fn import_of(&mut self, id: QueryId) -> Option<&mut ImportWizard> {
        self.import.as_mut().filter(|wizard| wizard.id() == id)
    }

    fn edit(&mut self, action: editing::Action) -> Task<Message> {
        let Some(editing) = &mut self.editing else {
            return Task::none();
        };
        let tab = &self.tabs[self.active_tab];
        let back = matches!(action, editing::Action::Back);
        match editing.update(action, tab.grid.rows()) {
            Effect::Stay if back => tab.grid.restore_scroll(),
            Effect::Stay => Task::none(),
            Effect::Focus => iced::widget::operation::focus("edit-value"),
            Effect::Leave => {
                let refresh = editing.refresh;
                self.editing = None;
                if refresh {
                    self.refresh_preview()
                } else {
                    tab.grid.restore_scroll()
                }
            }
            Effect::Apply(plan) => {
                if let Some(id) = tab.query {
                    self.tab_mut().grid.mark_complete();
                    if !self.send(Request::ApplyEdits { id, plan }) {
                        if let Some(editing) = &mut self.editing {
                            editing.failed("The database engine is unavailable.".into());
                        }
                    }
                }
                Task::none()
            }
        }
    }

    fn refresh_preview(&mut self) -> Task<Message> {
        let tab = self.tab();
        if let (Some(table), ConnectionState::Connected { kind, .. }) = (&tab.preview_of, &self.connection) {
            if let Ok(sql) = tab.filters.active.sql(table, *kind, &tab.filters.columns) {
                return self.dispatch(sql);
            }
        }
        self.notice = Some("Reopen the table to refresh this preview.".into());
        Task::none()
    }

    fn start_editing(
        &mut self,
        table: &castordb_core::TableRef,
        columns: &[castordb_core::ColumnInfo],
    ) -> Task<Message> {
        let ConnectionState::Connected { kind, .. } = self.connection else {
            return Task::none();
        };
        let tab = self.tab();
        if self.home
            || self.safety.read_only
            || tab.preview_of.as_ref() != Some(table)
            || tab.exporting.is_some()
            || !matches!(tab.status, crate::query_tab::QueryStatus::Ready { .. })
        {
            return Task::none();
        }
        if kind == castordb_core::DriverKind::ClickHouse {
            // Its primary keys can repeat, so a key does not identify a row.
            self.notice = Some("Read-only preview. CastorDB does not edit ClickHouse rows.".into());
        } else if !self
            .tables
            .iter()
            .any(|n| n.info.table == *table && n.info.kind == castordb_core::TableKind::Table)
            || !columns.iter().any(|c| c.primary_key)
        {
            self.notice = Some("Read-only preview. Editing requires a table with a primary key.".into());
        } else if !columns
            .iter()
            .map(|c| &c.name)
            .eq(tab.grid.columns().iter().map(|c| &c.name))
        {
            self.notice = Some("Read-only preview. Columns do not match the table definition.".into());
        } else {
            self.editing = Some(Editing::new(kind, table.clone(), columns.to_vec()));
            self.notice = None;
            return self.tab().grid.restore_scroll();
        }
        Task::none()
    }

    fn routines_action(&mut self, action: routines::Action) {
        match action {
            routines::Action::Toggle if self.routines.is_some() => self.routines = None,
            routines::Action::Toggle => {
                let id = self.next_query_id;
                self.next_query_id += 1;
                if self.send(Request::ListRoutines { id }) {
                    self.routines = Some(routines::List { id, result: None });
                }
            }
            routines::Action::Open(routine) => {
                self.send(Request::LoadRoutine(routine));
            }
        }
    }

    fn sizes_action(&mut self, action: sizes::Action) -> Task<Message> {
        let Some((engine, kind)) = self.engine_and_kind() else {
            return Task::none();
        };
        if let Some(view) = &mut self.sizes {
            return view.update(action, engine);
        }
        // A table changed by an open transaction would keep the reader waiting.
        if !matches!(action, sizes::Action::Open) || self.import.is_some() || self.blocked_by_transaction() {
            return Task::none();
        }
        self.pending_edit = None;
        let (view, task) = sizes::View::open(engine, kind);
        self.sizes = Some(view);
        task
    }

    fn activity_action(&mut self, action: activity::Action) {
        let ConnectionState::Connected { kind, .. } = self.connection else {
            return;
        };
        if matches!(action, activity::Action::Open) {
            if self.import.is_none() && activity::available(kind) {
                let id = self.next_query_id;
                self.next_query_id += 1;
                if self.send(Request::ListQueries { id }) {
                    self.pending_edit = None;
                    self.activity = Some(activity::View::loading(id, kind, self.safety.read_only));
                }
            }
            return;
        }
        let Some(view) = &mut self.activity else {
            return;
        };
        let id = view.id;
        match action {
            activity::Action::Refresh if !view.loading => {
                view.loading = true;
                self.send(Request::ListQueries { id });
            }
            activity::Action::Ask(query) => view.ask(Some(query)),
            activity::Action::Keep => view.ask(None),
            activity::Action::Stop(query) => {
                view.ask(None);
                self.send(Request::StopQuery { id, query });
            }
            _ => {}
        }
    }

    fn permissions_action(&mut self, action: permissions::Action) {
        let ConnectionState::Connected { kind, .. } = self.connection else {
            return;
        };
        match action {
            permissions::Action::Open => {
                if self.import.is_none() && permissions::available(kind) {
                    let id = self.next_query_id;
                    self.next_query_id += 1;
                    if self.send(Request::ListAccounts { id }) {
                        self.pending_edit = None;
                        self.permissions = Some(permissions::View::loading(id, kind));
                    }
                }
            }
            permissions::Action::Refresh => {
                let id = self.next_query_id;
                self.next_query_id += 1;
                if self.permissions.is_some() && self.send(Request::ListAccounts { id }) {
                    if let Some(view) = &mut self.permissions {
                        view.reload(id);
                    }
                }
            }
            permissions::Action::Pick(account) => {
                if let Some(view) = &mut self.permissions {
                    let id = view.id;
                    view.pick(account.clone());
                    self.send(Request::LoadAccess { id, account });
                }
            }
            permissions::Action::FindAccount(filter) => {
                if let Some(view) = &mut self.permissions {
                    view.find_account(filter);
                }
            }
            permissions::Action::FindTable(filter) => {
                if let Some(view) = &mut self.permissions {
                    view.find_table(filter);
                }
            }
            permissions::Action::Close => {}
        }
    }

    fn engine_and_kind(&self) -> Option<(EngineHandle, castordb_core::DriverKind)> {
        match (&self.engine, &self.connection) {
            (Some(engine), ConnectionState::Connected { kind, .. }) => Some((engine.clone(), *kind)),
            _ => None,
        }
    }

    fn value_search_action(&mut self, action: value_search::Action) -> Task<Message> {
        use value_search::Action;
        let Some((engine, kind)) = self.engine_and_kind() else {
            return Task::none();
        };
        match action {
            Action::Open => {
                if self.import.is_some() || self.blocked_by_transaction() {
                    return Task::none();
                }
                self.pending_edit = None;
                self.value_search.open = true;
                iced::widget::operation::focus(value_search::INPUT)
            }
            Action::Close => {
                self.value_search.stop();
                self.value_search.open = false;
                self.tab().grid.restore_scroll()
            }
            Action::Edit(text) => {
                self.value_search.edit(text);
                Task::none()
            }
            Action::Start => {
                let id = self.next_query_id;
                self.next_query_id += 1;
                if self.value_search.text().is_some() && self.send(Request::LoadSchema { id }) {
                    self.value_search.start(id);
                }
                Task::none()
            }
            Action::Stop => {
                self.value_search.stop();
                Task::none()
            }
            Action::Counted(id, table, counts) => self.value_search.counted(id, table, counts, engine, kind),
            Action::Show(table, column) => {
                let Some(found) = self.value_search.target(table, column) else {
                    return Task::none();
                };
                self.value_search.open = false;
                let view = Browse {
                    column: Some(found.column),
                    value: found.text,
                    ..Browse::default()
                };
                self.home = false;
                self.open_filtered(found.table, found.columns, view)
            }
        }
    }

    fn is_table(&self, table: &TableRef) -> bool {
        let mut nodes = self.tables.iter();
        nodes.any(|node| node.info.table == *table && node.info.kind == castordb_core::TableKind::Table)
    }

    fn designer_action(&mut self, action: designer::Action) -> Task<Message> {
        use designer::Action;
        let Some((engine, kind)) = self.engine_and_kind() else {
            return Task::none();
        };
        match action {
            Action::Create | Action::Modify(..) => {
                if self.safety.read_only || self.import.is_some() || self.blocked_by_transaction() {
                    return Task::none();
                }
                let id = self.next_query_id;
                self.next_query_id += 1;
                let tables = self.tables.iter().map(|node| node.info.table.clone());
                let view = match action {
                    Action::Modify(table, structure) => designer::View::modify(id, kind, table, structure),
                    _ => designer::View::create(id, kind, tables),
                };
                if self.send(Request::LoadSchema { id }) {
                    self.pending_edit = None;
                    self.structure = None;
                    self.designer = Some(view);
                }
                iced::widget::operation::focus(designer::NAME)
            }
            Action::Close => {
                if self.designer.as_ref().is_some_and(designer::View::running) {
                    return Task::none();
                }
                self.designer = None;
                self.tab().grid.restore_scroll()
            }
            Action::Done(Ok(())) => {
                if let Some(design) = self.designer.take().as_ref().and_then(designer::View::design) {
                    let done = if design.table().is_none() {
                        "Created"
                    } else {
                        "Changed"
                    };
                    self.changed_table = Some(format!("{done} {}", design.name.trim()));
                }
                self.send(Request::RefreshTables);
                self.tab().grid.restore_scroll()
            }
            action => {
                // Some engines keep part of a script that failed.
                if matches!(action, Action::Done(Err(_)) | Action::Stop) {
                    self.send(Request::RefreshTables);
                }
                self.designer
                    .as_mut()
                    .map_or_else(Task::none, |view| view.update(action, Some(engine)))
            }
        }
    }

    fn test_data_action(&mut self, action: test_data::Action) -> Task<Message> {
        use test_data::Action;
        match action {
            Action::Open(table, structure) => {
                let Some((_, kind)) = self.engine_and_kind() else {
                    return Task::none();
                };
                if self.safety.read_only || self.import.is_some() || self.blocked_by_transaction() {
                    return Task::none();
                }
                let id = self.next_query_id;
                self.next_query_id += 1;
                if self.send(Request::LoadSchema { id }) {
                    self.pending_edit = None;
                    self.structure = None;
                    self.test_data = Some(test_data::View::new(id, kind, table, structure));
                }
                return iced::widget::operation::focus(test_data::ROWS);
            }
            Action::Close => {
                let Some(view) = self.test_data.take_if(|view| !view.running()) else {
                    return Task::none();
                };
                if view.added && self.tab().preview_of.as_ref() == Some(&view.table) {
                    return self.refresh_preview();
                }
                return self.tab().grid.restore_scroll();
            }
            Action::Run => {
                let id = self.next_query_id;
                let Some((plan, rows)) = self.test_data.as_ref().and_then(test_data::View::request) else {
                    return Task::none();
                };
                self.next_query_id += 1;
                if self.send(Request::Fill { id, plan, rows }) {
                    if let Some(view) = &mut self.test_data {
                        view.id = id;
                        view.update(castordb_core::fake::Status::Running(0));
                    }
                }
            }
            Action::Stop => {
                if let Some(view) = &self.test_data {
                    self.send(Request::Cancel { id: view.id });
                }
            }
            action => {
                if let Some(view) = &mut self.test_data {
                    view.edit(action);
                }
            }
        }
        Task::none()
    }

    fn backup_action(&mut self, action: backup::Action) -> Task<Message> {
        use backup::Action;
        let ConnectionState::Connected { label, .. } = &self.connection else {
            return Task::none();
        };
        match action {
            Action::Open => {
                if self.import.is_none() && !self.blocked_by_transaction() {
                    self.pending_edit = None;
                    self.backup.show(self.tables.iter().map(|node| &node.info));
                }
            }
            Action::Close => {
                self.backup.open = false;
                return self.tab().grid.restore_scroll();
            }
            Action::Mark(table, marked) => self.backup.mark(Some(table), marked),
            Action::MarkAll(marked) => self.backup.mark(None, marked),
            Action::Save => {
                let name = label.rsplit(['/', '\\']).next().unwrap_or_default();
                let name = name.trim_end_matches(".db").replace([':', '?', '*'], "");
                return Task::perform(pick_sql_save_path(format!("{name}-backup.sql")), |path| {
                    Message::Backup(Action::Picked(path))
                });
            }
            Action::Picked(Some(path)) if self.backup.running().is_none() => {
                let id = self.next_query_id;
                self.next_query_id += 1;
                let tables = self.backup.marked();
                if self.send(Request::Backup { id, path, tables }) {
                    self.backup.start(id);
                }
            }
            Action::Picked(_) => {}
            Action::Stop => {
                if let Some(id) = self.backup.running() {
                    self.send(Request::Cancel { id });
                }
            }
        }
        Task::none()
    }

    fn on_engine_event(&mut self, event: Event) -> Task<Message> {
        if matches!(
            event,
            Event::Connected { .. } | Event::ConnectFailed(_) | Event::Disconnected
        ) {
            self.files = Default::default();
            self.diagram = None;
            self.structure = None;
            self.activity = None;
            self.permissions = None;
            self.sizes = None;
            self.value_search = Default::default();
            self.backup = Default::default();
            self.designer = None;
            self.test_data = None;
            self.table_menu = None;
            self.transaction = None;
            self.leaving = None;
            self.keys = Keys::default();
            for tab in &mut self.tabs {
                tab.plan = None;
            }
        }
        match event {
            Event::Explained { id, result } => {
                if let Some(plan) = self
                    .tabs
                    .iter_mut()
                    .filter_map(|tab| tab.plan.as_mut())
                    .find(|plan| plan.id == id)
                {
                    plan.result = Some(result);
                }
            }
            Event::SchemaLoaded { id, result } => {
                if let Some((engine, kind)) = self.engine_and_kind() {
                    let task = self.value_search.loaded(id, result.clone(), engine, kind);
                    if self.value_search.waits_for(id) {
                        return task;
                    }
                }
                if let Some(view) = self.designer.as_mut().filter(|view| view.id == id) {
                    view.loaded(result);
                    return Task::none();
                }
                if let Some(view) = self.test_data.as_mut().filter(|view| view.id == id) {
                    view.loaded(result);
                    return Task::none();
                }
                let requested = matches!(self.keys, Keys::Loading(request) if request == id);
                if requested || self.diagram.as_ref().is_some_and(|d| d.id == id) {
                    match &result {
                        Ok(schema) => self.keys = Keys::Ready(Arc::clone(schema)),
                        Err(error) if requested => {
                            self.keys = Keys::Failed;
                            self.notice = Some(format!(
                                "Foreign keys unavailable. Refresh the tables to try again. {error}"
                            ));
                        }
                        Err(_) => {}
                    }
                }
                if let Some(diagram) = self.diagram.as_mut().filter(|d| d.id == id) {
                    diagram.loaded(result);
                }
            }
            Event::QueriesListed { id, result } => {
                if let Some(view) = self.activity.as_mut().filter(|view| view.id == id) {
                    view.loaded(result);
                }
            }
            Event::QueryStopped { id, result } => {
                if let Some(view) = self.activity.as_mut().filter(|view| view.id == id) {
                    view.stopped(result);
                    self.activity_action(activity::Action::Refresh);
                }
            }
            Event::AccountsListed { id, result } => {
                let view = self.permissions.as_mut().filter(|view| view.id == id);
                if let Some(account) = view.and_then(|view| view.loaded(result)) {
                    self.permissions_action(permissions::Action::Pick(account));
                }
            }
            Event::AccessLoaded { id, account, result } => {
                if let Some(view) = self.permissions.as_mut().filter(|view| view.id == id) {
                    view.access_loaded(&account, result);
                }
            }
            Event::RoutinesListed { id, result } => {
                if let Some(list) = self.routines.as_mut().filter(|list| list.id == id) {
                    list.result = Some(result);
                }
            }
            Event::RoutineLoaded { name, result } => match result {
                Ok(code) => {
                    let mut tab = QueryTab::new(self.next_tab_number);
                    self.next_tab_number += 1;
                    tab.title = name;
                    tab.editor = text_editor::Content::with_text(&code);
                    tab.saved_text = tab.editor.text();
                    self.tabs.push(tab);
                    return self.select_tab(self.tabs.len() - 1);
                }
                Err(error) => self.notice = Some(format!("Could not open {name}. {error}")),
            },
            Event::StructureLoaded { id, result } => {
                if let Some(view) = self.structure.as_mut().filter(|view| view.id == id) {
                    view.loaded(result);
                    if let Some(action) = view.form() {
                        return self.designer_action(action);
                    }
                }
            }
            Event::EditsApplied { id, result } => {
                if self.tab().query == Some(id) {
                    if let Some(editing) = self.editing.as_mut().filter(|e| e.saving()) {
                        match result {
                            Ok(()) => {
                                self.editing = None;
                                let task = self.refresh_preview();
                                self.notice = Some("Changes committed.".into());
                                return task;
                            }
                            Err(error) => editing.failed(format!("Could not save changes. {error}")),
                        }
                    }
                }
            }
            Event::Connected { kind, label, tables } => {
                self.notice = Some(format!("Connected to {kind}: {} objects", tables.len()));
                self.close_idle_import();
                self.connection = ConnectionState::Connected { label, kind };
                for tab in &mut self.tabs {
                    tab.detach_preview();
                }
                self.home = false;
                self.editor_expanded = false;
                self.sidebar_open = true;
                self.filter.clear();
                // Give the schema tree the room once connected.
                self.form_open = false;
                self.tables = tables.into_iter().map(TableNode::new).collect();
                self.routines = None;
            }
            Event::ConnectFailed(error) => {
                self.connection = ConnectionState::Disconnected;
                self.notice = Some(format!("Connection failed: {error}"));
            }
            Event::HostKeyUnknown { fingerprint, .. } => {
                self.form.offer_host_key(fingerprint);
                self.form_open = true;
            }
            Event::SamplePrepared {
                path,
                created,
                elapsed,
            } => {
                self.notice = Some(if created {
                    format!(
                        "Sample database created in {:.1} s at {}",
                        elapsed.as_secs_f64(),
                        path.display()
                    )
                } else {
                    String::from("Opening the sample database…")
                });
            }
            Event::Disconnected => {
                self.close_idle_import();
                self.connection = ConnectionState::Disconnected;
                self.tables.clear();
                self.routines = None;
                self.notice = Some(String::from("Disconnected"));
            }
            Event::Tables(tables) => {
                // Columns may have changed too, so nodes start collapsed again.
                // The list was asked for after changing a table: say that instead.
                let changed = self.changed_table.take();
                self.notice = Some(changed.unwrap_or_else(|| format!("{} objects", tables.len())));
                self.tables = tables.into_iter().map(TableNode::new).collect();
                self.keys = Keys::default();
                if self.routines.take().is_some() {
                    self.routines_action(routines::Action::Toggle);
                }
                if self.tabs.iter().any(|tab| tab.preview_of.is_some()) {
                    self.load_keys();
                }
            }
            Event::TablesFailed(error) => {
                self.notice = Some(format!("Could not list tables: {error}"));
            }
            Event::Columns { table, columns } => {
                if let Some(wizard) = &mut self.import {
                    wizard.columns_loaded(self.connection.driver(), &table, Ok(&columns));
                }
                let task = if self.pending_edit.is_some()
                    && self.pending_edit == self.tab().query
                    && self.tab().preview_of.as_ref() == Some(&table)
                {
                    self.pending_edit = None;
                    self.start_editing(&table, &columns)
                } else {
                    Task::none()
                };
                if let Some(node) = self.tables.iter_mut().find(|node| node.info.table == table) {
                    node.columns = ColumnsState::Loaded(columns);
                }
                return task;
            }
            Event::ColumnsFailed { table, error } => {
                if let Some(wizard) = &mut self.import {
                    wizard.columns_loaded(self.connection.driver(), &table, Err(&error));
                }
                if self.pending_edit.is_some() && self.tab().preview_of.as_ref() == Some(&table) {
                    self.pending_edit = None;
                    self.notice = Some(format!("Could not check the primary key. {error}"));
                }
                if let Some(node) = self.tables.iter_mut().find(|node| node.info.table == table) {
                    node.columns = ColumnsState::Failed(error);
                }
            }
            // Query events go to the tab that owns the query; events of
            // queries replaced or closed meanwhile find no tab and are dropped.
            Event::Page { id, page } => {
                let over = page.done || !page.complete;
                if let Some(tab) = self.tab_of_query(id) {
                    tab.on_page(page);
                    if tab.preview_of.is_some() {
                        self.load_keys();
                    }
                }
                if over {
                    self.run_over(id);
                }
            }
            // Some engines keep part of a script that stopped.
            Event::QueryFailed { id, error } => {
                if let Some(tab) = self.tab_of_query(id) {
                    tab.on_failed(error);
                }
                self.run_over(id);
            }
            Event::QueryCancelled { id } => {
                if let Some(tab) = self.tab_of_query(id) {
                    tab.on_cancelled();
                }
                self.run_over(id);
            }
            Event::Transaction(status) => return self.on_transaction(status),
            Event::Backup { id, status } => {
                if let Some(notice) = self.backup.update(id, status) {
                    self.notice = Some(notice);
                }
            }
            Event::Fill { id, status } => {
                if let Some(view) = self.test_data.as_mut().filter(|view| view.id == id) {
                    view.update(status);
                }
            }
            // `Desktop` shows it.
            Event::Copy { .. } => {}
            Event::ExportProgress { id, rows_written } => {
                if let Some(tab) = self.tab_of_query(id) {
                    tab.exporting = Some(rows_written);
                }
            }
            Event::ExportFinished {
                id,
                path,
                rows_written,
                cursor_drained,
                cells_truncated,
            } => {
                let mut cut = false;
                if let Some(tab) = self.tab_of_query(id) {
                    tab.exporting = None;
                    cut = tab.export_cut;
                    if cursor_drained {
                        tab.close_results();
                    }
                }
                let mut notice = format!("Exported {rows_written} rows to {}", path.display());
                if cut {
                    notice.push_str(". The result has more: run its statement alone to export them all");
                }
                if cells_truncated > 0 {
                    notice.push_str(&format!(
                        " ({cells_truncated} cells cut to Excel's 32,767-character limit)"
                    ));
                }
                self.notice = Some(notice);
            }
            Event::ExportCancelled { id } => {
                if let Some(tab) = self.tab_of_query(id) {
                    tab.exporting = None;
                }
                self.notice = Some(String::from("Export cancelled; no file was written"));
            }
            Event::ImportProgress { id, progress } => {
                if let Some(wizard) = self.import_of(id) {
                    wizard.on_progress(progress);
                }
            }
            Event::ImportFinished { id, table, rows } => {
                if let Some(wizard) = self.import_of(id) {
                    wizard.on_finished(rows);
                }
                self.notice = Some(format!("Imported {rows} rows into {}", table.display_name()));
                // Show a new table, and fresh columns of an existing one.
                self.send(Request::RefreshTables);
            }
            Event::ImportFailed { id, error } => {
                if let Some(wizard) = self.import_of(id) {
                    wizard.on_failed(error);
                }
                self.notice = Some(String::from("Import failed: nothing was imported"));
            }
            Event::ImportCancelled { id } => {
                if let Some(wizard) = self.import_of(id) {
                    wizard.on_cancelled();
                }
                self.notice = Some(String::from("Import cancelled"));
            }
            Event::ExportFailed { id, error } => {
                if let Some(tab) = self.tab_of_query(id) {
                    tab.exporting = None;
                }
                self.notice = Some(format!("Export failed: {error}"));
            }
        }
        Task::none()
    }

    /// Never execute dropped data paths, and keep the SQL tab independent of the source file.
    fn open_data_file(&mut self, path: PathBuf) -> Task<Message> {
        let Some(reader) = data_reader(&path) else {
            return Task::none();
        };
        let Some(path) = path.to_str() else {
            self.notice = Some("The file path must be valid UTF-8.".into());
            return Task::none();
        };
        let connect = match self.connection {
            ConnectionState::Disconnected => self.open_local_file(":memory:".into()),
            ConnectionState::Connected {
                kind: castordb_core::DriverKind::DuckDb,
                ..
            } if !self.safety.read_only => Task::none(),
            // Other engines cannot query the file, but can take its rows.
            ConnectionState::Connected { ref kind, .. } if *kind != castordb_core::DriverKind::DuckDb => {
                return self.import_action(ImportAction::FilePicked(Some(path.into())));
            }
            _ => {
                self.notice = Some("Open a writable DuckDB workspace to query local files.".into());
                return Task::none();
            }
        };
        let mut tab = QueryTab::new(self.next_tab_number);
        self.next_tab_number += 1;
        tab.editor = text_editor::Content::with_text(&format!(
            "SELECT * FROM {reader}('{}') LIMIT 1000;",
            path.replace('\'', "''")
        ));
        self.tabs.push(tab);
        Task::batch([connect, self.select_tab(self.tabs.len() - 1)])
    }

    /// Connect to a local file or a private DuckDB session.
    fn open_local_file(&mut self, path: PathBuf) -> Task<Message> {
        let kind = local_driver(&path).unwrap_or(castordb_core::DriverKind::Sqlite);
        self.form = ConnectionForm::from_local_path(path, kind);
        self.connect()
    }

    /// Creates (first time only) and opens the bundled sample database.
    fn open_sample(&mut self) -> Task<Message> {
        let Some(path) = sample_path() else {
            self.notice = Some(String::from(
                "No data directory is available for the sample database",
            ));
            return Task::none();
        };
        self.form = ConnectionForm::from_sqlite_path(path.clone());
        self.form.name = String::from("Sample database");
        if self.send(Request::OpenSample { path }) {
            self.safety = Default::default();
            self.pending_edit = None;
            self.connection = ConnectionState::Connecting;
            self.tables.clear();
            self.notice = Some(String::from("Preparing the sample database…"));
        }
        Task::none()
    }

    /// Previews a table: reuses its preview tab, or the current tab if it is
    /// still blank, otherwise opens a new tab, and runs `SELECT *` there.
    fn open_table(&mut self, index: usize) -> Task<Message> {
        let Some(table) = self.tables.get(index).map(|node| node.info.table.clone()) else {
            return Task::none();
        };
        let target = match self
            .tabs
            .iter()
            .position(|tab| !tab.dirty && tab.preview_of.as_ref() == Some(&table))
        {
            Some(existing) => existing,
            None if self.tab().is_blank() && !self.tab().dirty => self.active_tab,
            None => {
                self.tabs.push(QueryTab::new(self.next_tab_number));
                self.next_tab_number += 1;
                self.tabs.len() - 1
            }
        };
        let kind = match self.connection {
            ConnectionState::Connected { kind, .. } => kind,
            _ => castordb_core::DriverKind::Sqlite,
        };
        let sql = table.preview_sql_for(kind);
        self.show_preview(target, table, sql, Filters::default())
    }

    /// Opens the table a foreign key points to in a new tab, showing only that row.
    fn open_reference(&mut self, reference: Reference) -> Task<Message> {
        let view = Browse {
            key: reference.key,
            ..Browse::default()
        };
        self.open_filtered(reference.table, Vec::new(), view)
    }

    /// Opens a table in a new tab with a filter.
    fn open_filtered(&mut self, table: TableRef, columns: Vec<ColumnMeta>, view: Browse) -> Task<Message> {
        let ConnectionState::Connected { kind, .. } = self.connection else {
            return Task::none();
        };
        let sql = match view.sql(&table, kind, &columns) {
            Ok(sql) => sql,
            Err(error) => {
                self.notice = Some(error.into());
                return Task::none();
            }
        };
        self.tabs.push(QueryTab::new(self.next_tab_number));
        self.next_tab_number += 1;
        let filters = Filters {
            open: true,
            draft: view.clone(),
            active: view,
            columns: columns.into(),
        };
        self.show_preview(self.tabs.len() - 1, table, sql, filters)
    }

    fn show_preview(
        &mut self,
        target: usize,
        table: TableRef,
        sql: String,
        filters: Filters,
    ) -> Task<Message> {
        let select = self.select_tab(target);
        let tab = self.tab_mut();
        tab.title = table.display_name();
        tab.editor = text_editor::Content::with_text(&sql);
        tab.preview_of = Some(table);
        tab.filters = filters;
        let run = self.dispatch(sql);
        Task::batch([select, run])
    }

    /// Asks for the foreign keys in the background, once per connection.
    fn load_keys(&mut self) {
        if matches!(self.keys, Keys::Unknown) {
            let id = self.next_query_id;
            self.next_query_id += 1;
            if self.send(Request::LoadSchema { id }) {
                self.keys = Keys::Loading(id);
            }
        }
    }

    fn select_tab(&mut self, index: usize) -> Task<Message> {
        if index >= self.tabs.len() {
            return Task::none();
        }
        self.active_tab = index;
        self.home = false;
        self.editor_expanded = false;
        // Every tab shares the same grid widgets: put back this tab's scroll position.
        self.tab().grid.restore_scroll()
    }

    fn tab_index(&self, number: u32) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.number == number)
    }

    /// Closes the tab, or first asks to save it if it has unsaved changes.
    fn request_close(&mut self, index: usize) -> Task<Message> {
        match self.tabs.get(index) {
            Some(tab) if tab.dirty => {
                self.pending_close = Some(tab.number);
                self.select_tab(index)
            }
            _ => self.close_tab(index),
        }
    }

    /// Reads a `.sql` file off the UI thread, then shows it in a tab.
    fn open_sql_file(&mut self, path: PathBuf) -> Task<Message> {
        let read = path.clone();
        Task::perform(run_io(move || std::fs::read_to_string(read)), move |result| {
            Message::SqlFileLoaded(path.clone(), result)
        })
    }

    /// Selects the tab that already has `path` open, or loads `contents` into
    /// the current tab if it is blank, or else into a new tab.
    fn show_sql_file(&mut self, path: PathBuf, contents: &str) -> Task<Message> {
        if let Some(index) = self.tabs.iter().position(|tab| tab.file.as_ref() == Some(&path)) {
            return self.select_tab(index);
        }
        let target = if self.tab().is_blank() {
            self.active_tab
        } else {
            self.tabs.push(QueryTab::new(self.next_tab_number));
            self.next_tab_number += 1;
            self.tabs.len() - 1
        };
        self.tabs[target].load_file(path, contents);
        Task::batch([
            self.select_tab(target),
            iced::widget::operation::focus("sql-editor"),
        ])
    }

    /// Opens SQL that the app wrote in a new tab, for the user to check and run.
    fn open_script(&mut self, title: String, sql: &str) -> Task<Message> {
        let mut tab = QueryTab::new(self.next_tab_number);
        self.next_tab_number += 1;
        tab.title = title;
        tab.editor = text_editor::Content::with_text(sql);
        self.tabs.push(tab);
        Task::batch([
            self.select_tab(self.tabs.len() - 1),
            iced::widget::operation::focus("sql-editor"),
        ])
    }

    /// Saves to the tab's file, or asks where (always, with `choose_path`).
    fn save_tab(&mut self, index: usize, choose_path: bool) -> Task<Message> {
        let Some(tab) = self.tabs.get(index) else {
            return Task::none();
        };
        match tab.file.clone().filter(|_| !choose_path) {
            Some(path) => self.write_tab(index, path),
            None => {
                let number = tab.number;
                let name = match &tab.file {
                    Some(path) => path.file_name().map(|name| name.to_string_lossy().into_owned()),
                    None => None,
                }
                .unwrap_or_else(|| format!("{}.sql", tab.title));
                Task::perform(pick_sql_save_path(name), move |path| {
                    Message::SavePathPicked(number, path)
                })
            }
        }
    }

    fn write_tab(&mut self, index: usize, path: PathBuf) -> Task<Message> {
        let Some(tab) = self.tabs.get(index) else {
            return Task::none();
        };
        let (number, text, contents) = (tab.number, tab.editor.text(), tab.file_contents());
        let target = path.clone();
        Task::perform(run_io(move || std::fs::write(target, contents)), move |result| {
            Message::FileSaved {
                tab: number,
                path: path.clone(),
                text: text.clone(),
                result,
            }
        })
    }

    fn on_file_saved(
        &mut self,
        number: u32,
        path: PathBuf,
        text: String,
        result: Result<(), String>,
    ) -> Task<Message> {
        let closing = self.pending_close == Some(number);
        if let Err(error) = result {
            if closing {
                self.closing = None;
                self.pending_close = None;
            }
            self.notice = Some(format!("Could not save {}: {error}", path.display()));
            return Task::none();
        }
        let Some(index) = self.tab_index(number) else {
            return Task::none();
        };
        self.notice = Some(format!("Saved {}", path.display()));
        self.tabs[index].mark_saved(path, text);
        if closing {
            self.pending_close = None;
            if self.tabs[index].dirty {
                // A later edit was not part of this asynchronous write.
                self.closing = None;
                return self.request_close(index);
            }
            if self.session_enabled == Some(true) {
                if let Some(target @ CloseTarget::Window(_)) = self.closing {
                    return self.request_close_all(target);
                }
            }
            return self.close_tab(index);
        }
        Task::none()
    }

    fn request_close_all(&mut self, target: CloseTarget) -> Task<Message> {
        self.closing = Some(target);
        if let Some(index) = self.tabs.iter().position(|tab| tab.dirty) {
            self.request_close(index)
        } else {
            // Desktop checks the other workspaces before closing the window.
            Task::none()
        }
    }

    fn close_tab(&mut self, index: usize) -> Task<Message> {
        if index >= self.tabs.len() {
            return Task::none();
        }
        let closed = self.tabs.remove(index);
        if let Some(id) = closed.query {
            // Frees the cursor (and its pooled connection) in the engine.
            self.send(Request::Release { id });
            self.history.forget(id);
        }
        if self.tabs.is_empty() {
            self.tabs.push(QueryTab::new(self.next_tab_number));
            self.next_tab_number += 1;
        }
        if self.active_tab > index || self.active_tab >= self.tabs.len() {
            self.active_tab = self.active_tab.saturating_sub(1);
        }
        if let Some(target) = self.closing.take() {
            return self.request_close_all(target);
        }
        if self.home {
            Task::none()
        } else {
            self.select_tab(self.active_tab)
        }
    }

    fn connect(&mut self) -> Task<Message> {
        if self.form.needs_stored_password() {
            if let Some(id) = self.form.profile_id.clone() {
                self.connection = ConnectionState::Connecting;
                let database_password = !self.form.windows_auth;
                return Task::perform(
                    profiles::run_blocking(move || {
                        Ok((
                            if database_password {
                                profiles::load_password(&id, Secret::Database)?
                            } else {
                                None
                            },
                            profiles::load_password(&id, Secret::Ssh)?,
                        ))
                    }),
                    Message::StoredPasswordLoaded,
                );
            }
        }
        self.connect_with(None, None);
        Task::none()
    }

    fn connect_with(&mut self, stored_password: Option<String>, stored_ssh_secret: Option<String>) {
        match self.form.to_config(stored_password, stored_ssh_secret) {
            Ok(config) => {
                let request = if self.form.safety.read_only {
                    Request::ConnectReadOnly(config)
                } else {
                    Request::Connect(config)
                };
                if self.send(request) {
                    self.pending_edit = None;
                    self.safety = self.form.safety.clone();
                    self.connection = ConnectionState::Connecting;
                    self.tables.clear();
                    return;
                }
            }
            Err(error) => self.notice = Some(error),
        }
        if matches!(self.connection, ConnectionState::Connecting) {
            self.connection = ConnectionState::Disconnected;
        }
    }

    /// Saves the form as a new profile or over the one being edited. The
    /// password goes to the OS credential store, never to the file.
    fn save_profile(&mut self) -> Task<Message> {
        let Some(store) = self.store.clone() else {
            self.notice = Some(String::from("Saved connections are unavailable on this system"));
            return Task::none();
        };
        let id = self.form.profile_id.clone().unwrap_or_else(profiles::new_id);
        let profile = match self.form.to_profile(id.clone()) {
            Ok(profile) => profile,
            Err(error) => {
                self.notice = Some(error);
                return Task::none();
            }
        };
        let had_password = self.profiles.iter().any(|p| p.id == id && p.save_password);
        let save_password = profile.save_password;
        let database_password = !self.form.windows_auth;
        let password = self.form.password.clone();
        let has_ssh = profile.ssh().is_some();
        let ssh_secret = self.form.ssh.secret.clone();

        let mut updated = self.profiles.clone();
        match updated.iter_mut().find(|existing| existing.id == id) {
            Some(existing) => *existing = profile,
            None => updated.push(profile),
        }
        self.form.profile_id = Some(id.clone());

        Task::perform(
            profiles::run_blocking(move || {
                store.save(&updated)?;
                // The file is saved: a credential store failure is only a warning.
                let mut secret = Ok(());
                // A removed tunnel takes its stored SSH secret with it.
                for (kind, value, used) in [
                    (Secret::Database, &password, database_password),
                    (Secret::Ssh, &ssh_secret, has_ssh),
                ] {
                    let result = if save_password && used && !value.is_empty() {
                        profiles::store_password(&id, kind, value)
                    } else if had_password && !(save_password && used) {
                        profiles::delete_password(&id, kind)
                    } else {
                        Ok(())
                    };
                    secret = secret.and(result);
                }
                let warning = secret
                    .err()
                    .map(|error| format!("Saved, but the password was not stored: {error}"));
                Ok((updated, warning))
            }),
            Message::ProfilesSaved,
        )
    }

    /// Saves the connections of a shared file that are not here yet.
    fn merge_profiles(&mut self, imported: &[Profile]) -> Task<Message> {
        let Some(store) = self.store.clone() else {
            self.notice = Some(String::from("Saved connections are unavailable on this system"));
            return Task::none();
        };
        let mut updated = self.profiles.clone();
        let added = profiles::merge(&mut updated, imported);
        if added == 0 {
            self.notice = Some(String::from("The file has no new connections"));
            return Task::none();
        }
        let notice = format!("Imported {added} connections. Type their passwords when you connect");
        Task::perform(
            profiles::run_blocking(move || {
                store.save(&updated)?;
                Ok((updated, Some(notice)))
            }),
            Message::ProfilesSaved,
        )
    }

    fn delete_profile(&mut self, id: &str) -> Task<Message> {
        self.pending_delete = None;
        let Some(store) = self.store.clone() else {
            return Task::none();
        };
        let had_password = self.profiles.iter().any(|p| p.id == id && p.save_password);
        let updated: Vec<Profile> = self.profiles.iter().filter(|p| p.id != id).cloned().collect();
        if self.form.profile_id.as_deref() == Some(id) {
            self.form.profile_id = None;
        }
        let id = id.to_owned();
        Task::perform(
            profiles::run_blocking(move || {
                store.save(&updated)?;
                let warning = if had_password {
                    profiles::delete_password(&id, Secret::Database)
                        .and(profiles::delete_password(&id, Secret::Ssh))
                        .err()
                        .map(|error| format!("Deleted, but the stored password was not removed: {error}"))
                } else {
                    None
                };
                Ok((updated, warning))
            }),
            Message::ProfilesSaved,
        )
    }

    fn suggest(&mut self, explicit: bool) {
        let driver = match self.connection {
            ConnectionState::Connected { kind, .. } => Some(kind),
            _ => None,
        };
        let tables = if driver.is_some() {
            self.tables.as_slice()
        } else {
            &[]
        };
        let mut menu = Menu::build(&self.tab().editor, tables, driver, explicit);
        if let Some(menu) = &mut menu {
            menu.pending.retain(|table| {
                let Some(i) = self.tables.iter().position(|node| node.info.table == *table) else {
                    return false;
                };
                if matches!(self.tables[i].columns, ColumnsState::Loading) {
                    return true;
                }
                if self.send(Request::LoadColumns(table.clone())) {
                    self.tables[i].columns = ColumnsState::Loading;
                    true
                } else {
                    false
                }
            });
        }
        self.tab_mut().completion = menu;
    }

    /// Opens, edits and acts on the find and replace bar of the active tab.
    fn find(&mut self, action: crate::find::Action) -> Task<Message> {
        use crate::editor::{select, selection_range};
        use crate::find::{replace_all, step, Action, Find};
        let tab = self.tab_mut();
        if !matches!(action, Action::Open) && tab.find.is_none() {
            return Task::none();
        }
        match action {
            Action::Open => {
                let selection = selection_range(&tab.editor);
                let selected = tab.editor.selection().filter(|s| !s.is_empty());
                let find = tab.find.get_or_insert_with(Find::default);
                match selected {
                    // A one-line selection becomes the search, as in most editors.
                    Some(selected) if !selected.contains('\n') => find.query = selected,
                    // A block is kept for In selection, since searching moves the selection.
                    Some(_) => find.opened_with = Some(selection),
                    None => {}
                }
                self.editor_expanded = false;
                return Task::batch([
                    iced::widget::operation::focus(crate::find::INPUT),
                    iced::widget::operation::select_all(crate::find::INPUT),
                ]);
            }
            Action::Close => {
                tab.find = None;
                return iced::widget::operation::focus("sql-editor");
            }
            Action::Query(query) => {
                let Some(find) = &mut tab.find else {
                    return Task::none();
                };
                find.query = query;
                // Search as you type: jump to the first match from the cursor.
                let found = find.found(&tab.editor.text());
                let from = selection_range(&tab.editor).start;
                if let Some(index) = step(&found, &(from..from), true) {
                    select(&mut tab.editor, found[index].clone());
                }
            }
            Action::Replacement(replacement) => {
                if let Some(find) = &mut tab.find {
                    find.replacement = replacement;
                }
            }
            Action::ToggleCase => {
                if let Some(find) = &mut tab.find {
                    find.case_sensitive = !find.case_sensitive;
                }
            }
            Action::ToggleWholeWord => {
                if let Some(find) = &mut tab.find {
                    find.whole_word = !find.whole_word;
                }
            }
            Action::ToggleInSelection => {
                let selection = selection_range(&tab.editor);
                let text = tab.editor.text();
                let Some(find) = &mut tab.find else {
                    return Task::none();
                };
                if find.scope.take().is_none() {
                    // A selected match comes from searching, not from the user.
                    let picked = !selection.is_empty() && !find.found(&text).contains(&selection);
                    find.scope = if picked {
                        Some(selection)
                    } else {
                        find.opened_with.clone()
                    };
                    if find.scope.is_none() {
                        self.notice = Some("Select the text to search in first".into());
                    }
                }
            }
            Action::Next | Action::Previous | Action::Replace | Action::ReplaceAll => {
                let Some(find) = &tab.find else {
                    return Task::none();
                };
                let (query, replacement) = (find.query.clone(), find.replacement.clone());
                let text = tab.editor.text();
                let found = find.found(&text);
                if found.is_empty() {
                    let place = if find.scope.is_some() {
                        " in the selection"
                    } else {
                        ""
                    };
                    self.notice = (!query.is_empty()).then(|| format!("No matches for “{query}”{place}"));
                    return Task::none();
                }
                let selected = selection_range(&tab.editor);
                // Replacements change the text inside the scope, so its end moves by the
                // difference in length (one Undo checkpoint covers the whole change).
                let grow = |find: &mut Find, count: usize, removed: usize| {
                    if let Some(scope) = &mut find.scope {
                        scope.end = (scope.end + replacement.len() * count).saturating_sub(removed);
                    }
                };
                match action {
                    Action::ReplaceAll => {
                        tab.undo.checkpoint(&tab.editor);
                        let line = tab.editor.cursor().position.line;
                        tab.editor =
                            text_editor::Content::with_text(&replace_all(&text, &found, &replacement));
                        let line = line.min(tab.editor.line_count().saturating_sub(1));
                        tab.editor.move_to(text_editor::Cursor {
                            position: text_editor::Position { line, column: 0 },
                            selection: None,
                        });
                        let removed = found.iter().map(|range| range.len()).sum();
                        if let Some(find) = &mut tab.find {
                            grow(find, found.len(), removed);
                        }
                        self.editor_replaced();
                        let undo = if cfg!(target_os = "macos") {
                            "Cmd+Z"
                        } else {
                            "Ctrl+Z"
                        };
                        let count = found.len();
                        let noun = if count == 1 { "match" } else { "matches" };
                        self.notice = Some(format!("Replaced {count} {noun} · {undo} undoes it"));
                    }
                    Action::Replace if found.contains(&selected) => {
                        tab.undo.checkpoint(&tab.editor);
                        tab.editor
                            .perform(text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(
                                replacement.clone(),
                            ))));
                        if let Some(find) = &mut tab.find {
                            grow(find, 1, selected.len());
                        }
                        self.editor_replaced();
                        let tab = self.tab_mut();
                        let Some(find) = &tab.find else {
                            return Task::none();
                        };
                        let found = find.found(&tab.editor.text());
                        let from = selection_range(&tab.editor).start;
                        if let Some(index) = step(&found, &(from..from), true) {
                            select(&mut tab.editor, found[index].clone());
                        }
                    }
                    // Replace with no match selected first selects the next one.
                    _ => {
                        let forward = !matches!(action, Action::Previous);
                        if let Some(index) = step(&found, &selected, forward) {
                            select(&mut tab.editor, found[index].clone());
                        }
                    }
                }
            }
        }
        Task::none()
    }

    /// Refresh derived state after a command replaced editor text.
    fn editor_replaced(&mut self) {
        let tab = self.tab_mut();
        tab.plan = None;
        tab.detach_preview();
        tab.completion = None;
        tab.refresh_dirty();
    }

    /// Formats the selection, or the whole script, as one undoable step. The
    /// SQL only goes through the formatter: nothing reaches the engine.
    fn format(&mut self, action: formatting::Action) -> Task<Message> {
        use formatting::Action;
        use text_editor::{Cursor, Position};
        match action {
            Action::Run => {
                let options = self.format_options;
                let tab = self.tab_mut();
                let selection = tab
                    .editor
                    .selection()
                    .filter(|selected| !selected.trim().is_empty());
                let scope = if selection.is_some() {
                    "selection"
                } else {
                    "script"
                };
                let source = selection.clone().unwrap_or_else(|| tab.editor.text());
                let formatted = castordb_core::format::format(&source, options);
                if formatted == source {
                    self.notice = Some(format!("The {scope} is already formatted"));
                    return Task::none();
                }
                tab.undo.checkpoint(&tab.editor);
                if selection.is_some() {
                    tab.editor
                        .perform(text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(
                            formatted,
                        ))));
                } else {
                    let line = tab.editor.cursor().position.line;
                    tab.editor = text_editor::Content::with_text(&formatted);
                    let line = line.min(tab.editor.line_count().saturating_sub(1));
                    tab.editor.move_to(Cursor {
                        position: Position { line, column: 0 },
                        selection: None,
                    });
                }
                self.editor_replaced();
                let undo = if cfg!(target_os = "macos") {
                    "Cmd+Z"
                } else {
                    "Ctrl+Z"
                };
                self.notice = Some(format!("Formatted the {scope} · {undo} undoes it"));
                Task::none()
            }
            Action::ToggleOptions => {
                self.format_options_open = !self.format_options_open;
                Task::none()
            }
            Action::Indent(indent) => {
                self.format_options.indent = indent;
                self.save_format_options()
            }
            Action::Keywords(keywords) => {
                self.format_options.keywords = keywords;
                self.save_format_options()
            }
            Action::Loaded(Ok(options)) => {
                self.format_options = options;
                Task::none()
            }
            Action::Loaded(Err(error)) => {
                self.notice = Some(format!("Formatter options not loaded: {error}"));
                Task::none()
            }
            Action::Saved(Ok(())) => Task::none(),
            Action::Saved(Err(error)) => {
                self.notice = Some(format!("Formatter options not saved: {error}"));
                Task::none()
            }
        }
    }

    fn save_format_options(&self) -> Task<Message> {
        let Some(store) = self.format_store.clone() else {
            return Task::none();
        };
        let options = self.format_options;
        Task::perform(run_io(move || store.save(options)), |result| {
            Message::Format(formatting::Action::Saved(result))
        })
    }

    fn complete(&mut self, action: Completion) -> Task<Message> {
        if self.home {
            return Task::none();
        }
        match action {
            Completion::Open => self.suggest(true),
            Completion::Dismiss => self.tab_mut().completion = None,
            Completion::Next | Completion::Previous => {
                if let Some(menu) = &mut self.tab_mut().completion {
                    menu.navigate(matches!(action, Completion::Next));
                }
            }
            Completion::Accept(index) => {
                let tab = self.tab_mut();
                if let Some((edit, function)) = tab
                    .completion
                    .take()
                    .and_then(|menu| menu.accept(&mut tab.editor, index))
                {
                    let task = self.update(Message::EditorAction(edit));
                    if function {
                        self.tab_mut()
                            .editor
                            .perform(text_editor::Action::Move(text_editor::Motion::Left));
                    }
                    return Task::batch([task, iced::widget::operation::focus("sql-editor")]);
                }
            }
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

    fn explain(&mut self) -> Task<Message> {
        let tab = self.tab();
        if self.home
            || self.import.is_some()
            || self.pending_close.is_some()
            || self.pending_edit.is_some()
            || tab.plan.as_ref().is_some_and(|plan| plan.result.is_none())
            || tab.is_busy()
            || tab.exporting.is_some()
            || tab.chart.is_some()
            || !matches!(self.connection, ConnectionState::Connected { .. })
        {
            return Task::none();
        }
        let Some(sql) = editor::sql_to_run(
            self.connection.driver(),
            &tab.editor.text(),
            tab.editor.selection(),
            editor::cursor_offset(&tab.editor),
            RunScope::Current,
        ) else {
            self.notice = Some("Select a statement or place the cursor in a query to explain.".into());
            return Task::none();
        };
        self.with_params(sql, None)
    }

    fn request_plan(&mut self, sql: String) -> Task<Message> {
        let id = self.next_query_id;
        self.next_query_id += 1;
        if self.send(Request::Explain { id, sql }) {
            self.notice = None;
            self.editor_expanded = false;
            self.tab_mut().plan = Some(Plan::loading(id));
        }
        Task::none()
    }

    fn execute(&mut self, scope: RunScope) -> Task<Message> {
        let tab = self.tab();
        let text = tab.editor.text();
        let cursor = editor::cursor_offset(&tab.editor);
        let Some(sql) = editor::sql_to_run(
            self.connection.driver(),
            &text,
            tab.editor.selection(),
            cursor,
            scope,
        ) else {
            self.notice = Some(String::from("Nothing to run"));
            return Task::none();
        };
        if self.import.is_some() || self.pending_close.is_some() || self.pending_edit.is_some() {
            return Task::none();
        }
        self.with_params(sql, Some(scope))
    }

    /// Runs `bound`, asking first if it may destroy data. History keeps `sql`.
    fn confirm(&mut self, sql: String, bound: String, scope: RunScope) -> Task<Message> {
        if !self.safety.read_only {
            if let Some(operation) = castordb_core::sql::destructive_operation(&sql) {
                self.pending_run = Some(PendingRun {
                    sql,
                    bound,
                    operation,
                    scope,
                });
                return Task::none();
            }
        }
        self.execute_sql(sql, bound)
    }

    fn execute_sql(&mut self, sql: String, bound: String) -> Task<Message> {
        let tab = self.tab();
        if tab.preview_of.is_none() || sql.trim() != tab.editor.text().trim() {
            let tab = self.tab_mut();
            tab.preview_of = None;
            tab.filters = Filters::default();
        }
        let id = self.next_query_id;
        let task = self.dispatch(bound);
        if self.tab().query == Some(id) {
            self.tab_mut().changes_tables =
                !self.safety.read_only && castordb_core::sql::changes_tables(&sql);
            if let ConnectionState::Connected { label, .. } = &self.connection {
                self.history.start(id, &sql, label);
            }
        }
        task
    }

    /// Adds a history entry when a query run from the editor reports back.
    fn record_history(&mut self, event: &Event) -> bool {
        match event {
            Event::Page { id, page } if page.complete && !page.done => {
                self.history.add_rows(*id, page.rows.len());
                false
            }
            Event::Page { id, page } => self.history.finish(
                *id,
                Outcome::Page {
                    rows: page.rows.len(),
                    done: page.done,
                    affected: page.rows_affected,
                },
            ),
            Event::QueryFailed { id, error } => self.history.finish(*id, Outcome::Failed(error)),
            Event::QueryCancelled { id } => self.history.finish(*id, Outcome::Cancelled),
            _ => false,
        }
    }

    fn save_history(&mut self) -> Task<Message> {
        match self.history.snapshot() {
            Some((store, file, generation)) => Task::perform(
                history::run_blocking(move || store.save(&file, generation)),
                Message::HistorySaved,
            ),
            None => Task::none(),
        }
    }

    fn filter_results(&mut self, action: Action) -> Task<Message> {
        if self.home || self.tab().filters.columns.is_empty() {
            return Task::none();
        }
        let tab = self.tab_mut();
        let filters = &mut tab.filters;
        let mut next = filters.active.clone();
        let submit = matches!(action, Action::Apply | Action::Clear | Action::Sort(_));
        match action {
            Action::Open => {
                filters.open = true;
                self.editor_expanded = false;
                return iced::widget::operation::focus("result-search");
            }
            Action::Close => filters.open = false,
            Action::Search(s) => filters.draft.search = s,
            Action::Column(c) => filters.draft.column = c,
            Action::Compare(op) => filters.draft.operator = op,
            Action::Value(s) => filters.draft.value = s,
            Action::Sort(i) => next.cycle_sort(i),
            Action::Apply => next = filters.draft.clone(),
            Action::Clear => {
                next = Default::default();
                filters.draft = next.clone();
            }
        }
        if !submit {
            return Task::none();
        }
        let Some(table) = tab.preview_of.clone() else {
            filters.draft.sort = next.sort;
            filters.active = next;
            return tab.grid.apply_local(&filters.active);
        };
        let ConnectionState::Connected { kind, .. } = self.connection else {
            self.notice = Some("Connect a database to refresh the preview".into());
            return Task::none();
        };
        let sql = match next.sql(&table, kind, &self.tab().filters.columns) {
            Ok(sql) => sql,
            Err(error) => {
                self.notice = Some(error.into());
                return Task::none();
            }
        };
        let tab = self.tab_mut();
        tab.filters.draft.sort = next.sort;
        tab.filters.active = next;
        tab.editor = text_editor::Content::with_text(&sql);
        self.dispatch(sql)
    }

    fn dispatch(&mut self, sql: String) -> Task<Message> {
        let previous = self.tab().query;
        let id = self.next_query_id;
        self.next_query_id += 1;
        if !self.send(Request::Execute { id, sql }) {
            return Task::none();
        }
        if let Some(previous) = previous {
            // The tab no longer shows the old results: free its cursor.
            self.send(Request::Release { id: previous });
            self.history.forget(previous);
        }
        self.notice = None;
        self.tab_mut().start(id)
    }

    /// True if the results are on screen, with rows a key can move through.
    fn grid_shown(&self) -> bool {
        let tab = self.tab();
        !self.home
            && !self.editor_expanded
            && self.import.is_none()
            && tab.chart.is_none()
            && tab.plan.is_none()
            && tab.grid.visible_count() > 0
    }

    fn grid_action(&mut self, action: GridAction) -> Task<Message> {
        // `active_tab` is kept in range by every tab operation.
        let tab = &mut self.tabs[self.active_tab];
        let grid = &mut tab.grid;
        match action {
            GridAction::Menu(_) => {
                let task = grid.apply(action);
                grid.find_references(match (&self.keys, &tab.preview_of) {
                    (Keys::Ready(schema), Some(table)) => Some((schema, table)),
                    _ => None,
                });
                task
            }
            GridAction::Follow(reference) => self.open_reference(reference),
            GridAction::Choose(message) => {
                grid.close_menu();
                self.update(*message)
            }
            GridAction::HeaderRelease => match grid.header_release() {
                Some(column) => self.update(Message::Filter(Action::Sort(column))),
                None => Task::none(),
            },
            GridAction::Copy { headers } => match grid.copy_text(headers) {
                Some((value, cells)) => {
                    self.notice = Some(match cells {
                        1 => "1 cell copied to clipboard".to_owned(),
                        _ => format!("{cells} cells copied to clipboard"),
                    });
                    iced::clipboard::write(value)
                }
                None => Task::none(),
            },
            GridAction::Profile => {
                let open = grid.inspect(true);
                Task::batch([open, grid.profile(true)])
            }
            GridAction::Click { .. } | GridAction::Step { .. } => {
                let task = grid.apply(action);
                if grid.inspecting() {
                    Task::batch([task, crate::inspector::Inspector::scroll_top()])
                } else {
                    task
                }
            }
            GridAction::PinnedScrolled(_) => {
                let task = grid.apply(action);
                if grid.begin_fetch_if_needed() {
                    self.fetch_more();
                }
                task
            }
            action => grid.apply(action),
        }
    }

    fn fetch_more(&mut self) {
        if let Some(id) = self.tab().query {
            if !self.send(Request::FetchMore { id }) {
                self.tab_mut().grid.stop_loading();
            }
        }
    }

    fn copy_insert(
        &mut self,
        what: &str,
        rows: Result<(Vec<ColumnMeta>, Vec<castordb_core::Row>), &'static str>,
    ) -> Task<Message> {
        let ConnectionState::Connected { kind, .. } = self.connection else {
            self.notice = Some("Connect to a database to copy rows as INSERT".into());
            return Task::none();
        };
        let table = self.tab().preview_of.clone();
        let unnamed = table.is_none();
        let into = InsertInto {
            kind,
            table: table.unwrap_or_else(|| TableRef {
                schema: None,
                name: "my_table".into(),
            }),
        };
        let result = rows.map_err(String::from).and_then(|(columns, rows)| {
            into.statements(&columns, &rows)
                .map_err(|error| error.to_string())
        });
        match result {
            Ok(sql) => {
                let hint = if unnamed {
                    ". Replace my_table with your table"
                } else {
                    ""
                };
                self.notice = Some(format!("{what} copied as INSERT for {kind}{hint}"));
                iced::clipboard::write(sql)
            }
            Err(reason) => {
                self.notice = Some(reason);
                Task::none()
            }
        }
    }

    fn export(&mut self, id: QueryId, format: ExportChoice, path: PathBuf) {
        let connected = match self.connection {
            ConnectionState::Connected { kind, .. } => Some(kind),
            _ => None,
        };
        let Some(tab) = self.tab_of_query(id) else {
            self.notice = Some(String::from("Those results are no longer open"));
            return;
        };
        let output = match format {
            ExportChoice::File(format) => format.into(),
            ExportChoice::Insert(kind) => {
                // The result of a query has no table: its rows go to one named like the file.
                let mut table = tab.preview_of.clone().unwrap_or_else(|| TableRef {
                    schema: None,
                    name: path
                        .file_stem()
                        .map_or("my_table".into(), |name| name.to_string_lossy().into_owned()),
                });
                if connected != Some(kind) {
                    table.schema = None; // Another engine does not have this one's schemas.
                }
                Output::Insert(InsertInto { kind, table })
            }
        };
        let request = Request::Export {
            id,
            // The rows that are left can only be the ones of this result.
            rest: tab.grid.has_more(),
            path,
            output,
            columns: Arc::clone(tab.grid.columns()),
            loaded: Arc::clone(tab.grid.rows()),
        };
        if self.send(request) {
            if let Some(tab) = self.tab_of_query(id) {
                tab.exporting = Some(0);
                tab.export_cut = tab.cut;
            }
            self.notice = Some(String::from("Exporting…"));
        }
    }

    /// Stops the current tab's export, and its query: the export has read part of the cursor.
    fn cancel_export(&mut self) {
        let tab = self.tab();
        if let Some(id) = tab.query.filter(|_| tab.exporting.is_some()) {
            self.send(Request::Cancel { id });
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

    pub fn view(&self) -> Element<'_, Message> {
        if let Some(library) = &self.snippets {
            return library.view();
        }
        if self.files.open {
            return self.files.view();
        }
        if let Some(designer) = &self.designer {
            return designer.view();
        }
        if let Some(filling) = &self.test_data {
            return filling.view();
        }
        if let Some(diagram) = &self.diagram {
            return diagram.view();
        }
        if let Some(structure) = &self.structure {
            return structure.view(!self.safety.read_only);
        }
        if let Some(activity) = &self.activity {
            return activity.view();
        }
        if let Some(permissions) = &self.permissions {
            return permissions.view();
        }
        if let Some(sizes) = &self.sizes {
            return sizes.view();
        }
        if self.value_search.open {
            return self.value_search.view();
        }
        if self.backup.open {
            return self.backup.view();
        }
        if let Some(editing) = &self.editing {
            return editing.view(&self.tab().grid);
        }
        let busy = matches!(self.connection, ConnectionState::Connecting);
        let connected = matches!(self.connection, ConnectionState::Connected { .. });
        let content = if self.home {
            crate::welcome::view(busy, self.session_enabled)
        } else if self.pending_close == Some(self.tab().number) {
            column![
                self.close_prompt(),
                ui::divider(),
                self.tab().view(
                    connected,
                    self.editor_expanded,
                    self.safety.read_only,
                    self.format_options_open.then_some(self.format_options),
                )
            ]
            .into()
        } else {
            self.tab().view(
                connected,
                self.editor_expanded,
                self.safety.read_only,
                self.format_options_open.then_some(self.format_options),
            )
        };
        let bar = self.transaction_bar();
        let line = bar.is_some().then(ui::divider);
        let workspace = column![self.tab_bar(), ui::divider(), bar, line, content]
            .width(Fill)
            .height(Fill);
        let body = if self.sidebar_open {
            let sidebar = SidebarView {
                safety: &self.safety,
                profiles: &self.profiles,
                closed_folders: &self.closed_folders,
                pending_delete: self.pending_delete.as_deref(),
                form: &self.form,
                form_open: self.form_open,
                state: &self.connection,
                tables: &self.tables,
                filter: &self.filter,
                routines: self.routines.as_ref(),
                preview: self.tab().preview_of.as_ref().filter(|_| !self.home),
                history: &self.history,
                history_open: self.history_open,
            };
            row![
                container(sidebar.view())
                    .width(SIDEBAR_WIDTH)
                    .height(Fill)
                    .style(ui::surface(ui::PANEL)),
                container(space())
                    .width(1)
                    .height(Fill)
                    .style(ui::surface(ui::LINE)),
                workspace
            ]
        } else {
            row![workspace]
        };

        let (label, color) = match &self.connection {
            ConnectionState::Disconnected => ("Disconnected", ui::MUTED.get()),
            ConnectionState::Connecting => ("Connecting…", ui::ORANGE.get()),
            ConnectionState::Connected { label, .. } => (label.as_str(), self.safety.tint()),
        };
        let cursor = self.tab().editor.cursor().position;
        let position = if self.home {
            String::new()
        } else {
            format!("Ln {}, Col {}     SQL", cursor.line + 1, cursor.column + 1)
        };
        let summary = if self.home {
            String::new()
        } else {
            self.tab().status_text()
        };
        let notice = self.notice.as_deref().unwrap_or("");
        let status = row![
            Icon::Database.draw(14.0, if connected { self.safety.accent() } else { color }),
            text(label).size(12).color(color),
            connected.then(|| text(self.safety.label()).size(12).font(ui::BOLD).color(color)),
            text(notice).size(12).color(ui::SOFT).width(Fill),
            text(summary).size(12).color(ui::SOFT),
            text(position).size(12).color(ui::MUTED),
        ]
        .spacing(12)
        .align_y(iced::Center);
        let screen = column![
            body,
            ui::divider(),
            container(status)
                .padding([6, 14])
                .width(Fill)
                .style(ui::surface(ui::PANEL))
        ];
        let mut layers = stack![screen];
        if let Some(run) = &self.pending_run {
            let scope = match run.scope {
                RunScope::Current => "selected SQL",
                RunScope::All => "entire script",
            };
            let prompt = column![
                text(format!("{}  ·  {}", self.safety.environment, label))
                    .size(14)
                    .font(ui::BOLD)
                    .color(color),
                text(format!("Run {scope} containing {}?", run.operation))
                    .size(20)
                    .font(ui::BOLD),
                text("This may permanently change data or the database schema.")
                    .size(14)
                    .color(ui::SOFT),
                row![
                    space().width(Fill),
                    button("Cancel")
                        .style(ui::secondary)
                        .padding([8, 14])
                        .on_press(Message::Cancel),
                    button("Run anyway")
                        .style(ui::danger)
                        .padding([8, 14])
                        .on_press(Message::ConfirmRun),
                ]
                .spacing(10),
            ]
            .spacing(16);
            let prompt = container(prompt)
                .padding(24)
                .max_width(500)
                .style(ui::surface(ui::RAISED));
            return layers
                .push(opaque(
                    container(prompt)
                        .center(Fill)
                        .style(ui::surface(ui::BASE.scale_alpha(0.78))),
                ))
                .into();
        }
        if let Some(menu) = self.table_menu_view() {
            return layers.push(menu).into();
        }
        if let Some(prompt) = &self.prompt {
            return layers.push(self.prompt_view(prompt)).into();
        }
        if let Some(palette) = &self.palette {
            layers = layers.push(palette.view());
        }
        let Some(wizard) = &self.import else {
            return layers.into();
        };
        let driver = match &self.connection {
            ConnectionState::Connected { kind, .. } => Some(*kind),
            _ => None,
        };
        let wizard = container(container(wizard.view(&self.tables, driver)).max_width(1180))
            .padding(32)
            .center_x(Fill)
            .height(Fill)
            .style(ui::surface(ui::BASE.scale_alpha(0.78)));
        layers.push(opaque(wizard.id(IMPORT))).into()
    }

    /// "Save changes?" bar above a tab with unsaved changes that is being closed.
    fn close_prompt(&self) -> Element<'_, Message> {
        let choice = |label, style: fn(&Theme, button::Status) -> button::Style, message| {
            button(text(label).size(12))
                .padding([5, 12])
                .style(style)
                .on_press(message)
        };
        let prompt = row![
            Icon::Edit.draw(16.0, ui::ORANGE),
            column![
                text(format!("Save changes to {} before closing?", self.tab().title))
                    .size(13)
                    .font(ui::BOLD)
                    .color(ui::TEXT),
                text("Your changes are lost if you don't save them.")
                    .size(12)
                    .color(ui::MUTED),
            ]
            .spacing(2),
            space().width(Fill),
            choice("Save", ui::primary, Message::CloseSave),
            choice("Don't save", ui::danger, Message::CloseDiscard),
            choice("Cancel", ui::secondary, Message::CloseCancel),
        ]
        .spacing(10)
        .align_y(iced::Center);
        container(prompt)
            .padding([9, 14])
            .width(Fill)
            .style(ui::surface(ui::RAISED))
            .into()
    }

    fn tab_bar(&self) -> Element<'_, Message> {
        let mut tabs = Row::new().align_y(iced::Center);
        for (index, tab) in self.tabs.iter().enumerate() {
            let active = !self.home && index == self.active_tab;
            let (icon, color) = if tab.preview_of.is_some() {
                (Icon::Table, ui::BLUE)
            } else {
                (Icon::Code, ui::ACCENT)
            };
            let label = if tab.is_busy() {
                format!("{}  •", tab.title)
            } else {
                tab.title.clone()
            };
            let select = button(
                row![
                    icon.draw(16.0, color),
                    text(label)
                        .size(13)
                        .color(if active { ui::TEXT } else { ui::SOFT })
                ]
                .spacing(8)
                .align_y(iced::Center),
            )
            .style(ui::quiet)
            .padding([6, 9])
            .on_press(Message::SelectTab(index));
            let close = ui::tool(Icon::Close, "Close tab", Message::CloseTab(index));
            // As in VS Code: an unsaved tab shows a dot instead of the close button until hovered.
            let close = if tab.dirty {
                hover(unsaved_dot(if active { ui::TEXT } else { ui::SOFT }), close)
            } else {
                close
            };
            let tab = column![
                container(space())
                    .height(2)
                    .width(Fill)
                    .style(ui::surface(if active { ui::ACCENT } else { ui::PANEL })),
                container(row![select, close].spacing(4).align_y(iced::Center))
                    .padding([0, 5])
                    .height(42)
                    .align_y(iced::Center)
            ];
            tabs = tabs.push(container(tab).style(ui::surface(if active { ui::BASE } else { ui::PANEL })));
        }
        let strip = scrollable(tabs)
            .width(Fill)
            .direction(Direction::Horizontal(Scrollbar::new().width(3).scroller_width(3)));
        let home = button(Icon::Home.draw(17.0, if self.home { ui::ACCENT } else { ui::SOFT }))
            .padding(6)
            .style(if self.home { ui::selected } else { ui::quiet })
            .on_press(Message::Home);
        let bar = row![
            ui::tool(Icon::Panel, "Toggle sidebar", Message::ToggleSidebar),
            home,
            strip,
            palette::launcher(),
            self.can_begin().then(|| ui::tool(
                Icon::Commit,
                "Begin transaction",
                Message::Transaction(transaction::Action::Begin)
            )),
            (!self.safety.read_only).then(|| ui::tool(
                Icon::Upload,
                "Import file",
                Message::Import(ImportAction::Open)
            )),
            ui::tool(Icon::Plus, "New query tab", Message::NewTab),
        ]
        .align_y(iced::Center)
        .spacing(6);
        container(bar)
            .padding([0, 10])
            .height(44)
            .width(Fill)
            .style(ui::surface(ui::PANEL))
            .into()
    }
}

/// Same footprint as `ui::tool`, so the tab does not move when it is hovered.
fn unsaved_dot(color: ui::Tone) -> Element<'static, Message> {
    let dot = container(space())
        .width(8)
        .height(8)
        .style(move |_: &Theme| container::Style {
            background: Some(color.into()),
            border: iced::Border::default().rounded(4),
            ..container::Style::default()
        });
    container(dot).center_x(26).center_y(26).into()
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

/// Ctrl/Cmd+Enter runs the current statement (or the selection);
/// Ctrl/Cmd+Shift+Enter and F5 run the whole script.
pub fn run_shortcut(key: &Key, modifiers: keyboard::Modifiers) -> Option<RunScope> {
    match key.as_ref() {
        Key::Named(Named::F5) => Some(RunScope::All),
        Key::Named(Named::Enter) if modifiers.command() && modifiers.shift() => Some(RunScope::All),
        Key::Named(Named::Enter) if modifiers.command() => Some(RunScope::Current),
        _ => None,
    }
}

/// Ctrl/Cmd+O opens a `.sql` file, Ctrl/Cmd+S saves it and
/// Ctrl/Cmd+Shift+S saves it under a new name. Ctrl/Cmd with +, - or 0 zooms.
pub fn file_shortcut(key: &Key, modifiers: keyboard::Modifiers) -> Option<Message> {
    let Key::Character(character) = key.as_ref() else {
        return None;
    };
    if !modifiers.command() {
        return None;
    }
    // With Shift held the key may arrive as "S".
    match character.to_ascii_lowercase().as_str() {
        "k" if modifiers.shift() && !modifiers.alt() => Some(snippets::open()),
        "o" if !modifiers.shift() => Some(Message::OpenSqlFile),
        "s" if modifiers.shift() => Some(Message::SaveFileAs),
        "s" => Some(Message::SaveFile),
        // On some layouts + is Shift and =. AltGr arrives as Ctrl+Alt and types a character.
        "+" | "=" if !modifiers.alt() => Some(Message::Zoom(ui::Zoom::In)),
        "-" | "_" if !modifiers.alt() => Some(Message::Zoom(ui::Zoom::Out)),
        "0" if !modifiers.alt() => Some(Message::Zoom(ui::Zoom::Reset)),
        _ => None,
    }
}

fn is_sql_file(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("sql"))
}

fn profile_dialog() -> rfd::AsyncFileDialog {
    rfd::AsyncFileDialog::new().add_filter("CastorDB connections", &["toml"])
}

/// Runs file I/O on tokio's blocking pool; errors become display strings
/// because Iced messages must be `Clone`.
async fn run_io<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> std::io::Result<T> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(error) => Err(format!("background task failed: {error}")),
    }
}

/// Where the sample database lives: the user's data directory.
fn sample_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "CastorDB").map(|dirs| dirs.data_dir().join(SAMPLE_FILE_NAME))
}

/// A file dropped on the window: `.sql` opens in a tab, data files are handled by extension.
fn dropped_file(event: iced::Event, _status: event::Status, _window: window::Id) -> Option<Message> {
    match event {
        iced::Event::Window(window::Event::FileDropped(path)) => Some(Message::FileDropped(path)),
        _ => None,
    }
}

/// Keys that move through the results. Enter opens the value of the selected cell.
fn grid_key(key: &Key, modifiers: keyboard::Modifiers, repeat: bool) -> Option<Message> {
    let Key::Named(key) = key else { return None };
    if modifiers.alt() || modifiers.logo() && !modifiers.command() {
        return None;
    }
    let step = match (key, modifiers.command()) {
        (Named::Enter, false) if modifiers.is_empty() && !repeat => {
            return Some(Message::GridKey(Box::new(Message::ToggleInspector)));
        }
        (Named::ArrowLeft, false) => Step::Left,
        (Named::ArrowRight, false) => Step::Right,
        (Named::ArrowUp, false) => Step::Up,
        (Named::ArrowDown, false) => Step::Down,
        (Named::PageUp, false) => Step::PageUp,
        (Named::PageDown, false) => Step::PageDown,
        (Named::Home, false) => Step::Home,
        (Named::End, false) => Step::End,
        (Named::Home, true) => Step::First,
        (Named::End, true) => Step::Last,
        _ => return None,
    };
    let extend = modifiers.shift();
    Some(Message::GridKey(Box::new(Message::Grid(GridAction::Step {
        step,
        extend,
    }))))
}

/// Shortcuts that work when no widget captured the key.
fn global_shortcut(event: keyboard::Event) -> Option<Message> {
    let keyboard::Event::KeyPressed {
        key,
        modifiers,
        physical_key,
        repeat,
        ..
    } = event
    else {
        return None;
    };
    if let Some(message) = grid_key(&key, modifiers, repeat) {
        return Some(message);
    }
    if let Some(message) = palette_shortcut(&key, modifiers) {
        return Some(message);
    }
    if let Some(scope) = run_shortcut(&key, modifiers) {
        return Some(Message::Run(scope));
    }
    if let Some(message) = file_shortcut(&key, modifiers) {
        return Some(message);
    }
    match key.as_ref() {
        _ if formatting::shortcut(&key, physical_key, modifiers) => {
            Some(Message::Format(formatting::Action::Run))
        }
        _ if crate::find::shortcut(&key, physical_key, modifiers) => {
            Some(Message::Find(crate::find::Action::Open))
        }
        Key::Named(Named::Escape) => Some(Message::Cancel),
        Key::Named(Named::F6) => Some(Message::SwitchPane(None)),
        Key::Named(Named::Tab) if !modifiers.command() && !modifiers.alt() => Some(Message::Tab {
            backwards: modifiers.shift(),
        }),
        Key::Character("f") if modifiers.command() => Some(Message::Filter(Action::Open)),
        // Behind the keys that select, or it would copy what was selected before them.
        Key::Character("c") if modifiers.command() => Some(Message::GridKey(Box::new(Message::CopyCell))),
        Key::Character("t") if modifiers.command() => Some(Message::NewTab),
        Key::Character("b") if modifiers.command() => Some(Message::ToggleSidebar),
        Key::Character("j") if modifiers.command() => Some(Message::ToggleEditor),
        Key::Character("w") if modifiers.command() => Some(Message::CloseActiveTab),
        _ => None,
    }
}

async fn pick_sql_file() -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Open SQL file")
        .add_filter("SQL", &["sql"])
        .add_filter("All files", &["*"])
        .pick_file()
        .await
        .map(|file| file.path().to_path_buf())
}

async fn pick_sql_save_path(file_name: String) -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Save SQL file")
        .set_file_name(file_name)
        .add_filter("SQL", &["sql"])
        .save_file()
        .await
        .map(|file| file.path().to_path_buf())
}

fn local_driver(path: &std::path::Path) -> Option<castordb_core::DriverKind> {
    use castordb_core::DriverKind;
    if path == std::path::Path::new(":memory:") {
        return Some(DriverKind::DuckDb);
    }
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "duckdb" | "ddb" => Some(DriverKind::DuckDb),
        "db" | "sqlite" | "sqlite3" | "db3" => Some(DriverKind::Sqlite),
        _ => None,
    }
}

fn data_reader(path: &std::path::Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "parquet" | "pq" => Some("read_parquet"),
        "json" | "jsonl" | "ndjson" => Some("read_json_auto"),
        _ => None,
    }
}

async fn pick_local_file() -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Open local database")
        .add_filter(
            "SQLite or DuckDB",
            &["db", "sqlite", "sqlite3", "db3", "duckdb", "ddb"],
        )
        .add_filter("DuckDB database", &["duckdb", "ddb"])
        .add_filter("SQLite database", &["db", "sqlite", "sqlite3", "db3"])
        .add_filter("All files", &["*"])
        .pick_file()
        .await
        .map(|file| file.path().to_path_buf())
}

async fn pick_ca_file() -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Choose a CA certificate in PEM format")
        .add_filter("Certificates", &["pem", "crt", "cer"])
        .add_filter("All files", &["*"])
        .pick_file()
        .await
        .map(|file| file.path().to_path_buf())
}

async fn pick_ssh_key() -> Option<PathBuf> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title("Choose an SSH private key");
    if let Some(dir) = std::env::home_dir()
        .map(|home| home.join(".ssh"))
        .filter(|dir| dir.is_dir())
    {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_file().await.map(|file| file.path().to_path_buf())
}

async fn pick_export_path(format: ExportChoice, name: String) -> Option<PathBuf> {
    let extension = format.extension();
    rfd::AsyncFileDialog::new()
        .set_title(format!("Export results as {format}"))
        .set_file_name(format!("{name}.{extension}"))
        .add_filter(format.to_string(), &[extension])
        .save_file()
        .await
        .map(|file| file.path().to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query_tab::QueryStatus;

    #[tokio::test]
    async fn protected_connection_keeps_its_mode_until_reconnect() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("protected.db");
        std::fs::File::create(&path)?;
        let (mut app, _) = App::with_startup(None);
        let (handle, mut events) = engine::spawn(10);
        let _ = app.update(Message::EngineReady(handle));
        app.form = ConnectionForm::from_sqlite_path(path);
        let _ = app.update(Message::Form(FormMessage::Environment(
            crate::safety::Environment::Production,
        )));
        assert!(app.form.safety.read_only);
        let _ = app.update(Message::Form(FormMessage::Color("#AA9911".into())));
        let profile = app.form.to_profile("shop".into())?;
        assert_eq!(ConnectionForm::from_profile(&profile).safety, app.form.safety);
        assert_eq!(profile.safety.accent(), iced::Color::from_rgb8(170, 153, 17));
        let _ = app.update(Message::Connect);
        let mut next = async || -> Result<Event, Box<dyn std::error::Error>> {
            Ok(
                tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
                    .await?
                    .ok_or("Engine stopped")?,
            )
        };
        let _ = app.update(Message::Engine(next().await?));
        let _ = app.update(Message::Form(FormMessage::ReadOnly(false)));
        assert!(app.safety.read_only);
        let _ = app.update(Message::FileDropped("demo.csv".into()));
        assert!(app.import.is_none());
        let _ = app.update(Message::Import(ImportAction::Open));
        assert!(app.notice.as_deref().is_some_and(|s| s.contains("Read-only")));
        let _ = app.update(Message::Edit(editing::Action::Start));
        assert!(app
            .notice
            .as_deref()
            .is_some_and(|s| s.contains("Editing is disabled")));
        app.tab_mut().editor = text_editor::Content::with_text("DROP TABLE IF EXISTS demo");
        let _ = app.update(Message::Run(RunScope::All));
        assert!(app.pending_run.is_none());
        let blocked = next().await?;
        assert!(matches!(&blocked, Event::QueryFailed { error, .. } if error.contains("Read-only")));
        let _ = app.update(Message::Engine(blocked));
        let _ = app.update(Message::Connect);
        let _ = app.update(Message::Engine(next().await?));
        assert!(!app.safety.read_only);
        let id = app.next_query_id;
        let _ = app.update(Message::Run(RunScope::All));
        assert!(app.pending_run.is_some());
        let _ = app.update(Message::NewTab);
        assert_eq!(app.tabs.len(), 1);
        let _ = app.update(Message::Cancel);
        let _ = app.update(Message::ConfirmRun);
        assert_eq!(app.next_query_id, id);
        let _ = app.update(Message::Run(RunScope::Current));
        let _ = app.update(Message::ConfirmRun);
        assert!(matches!(next().await?, Event::Page { id: actual, .. } if actual == id));
        let _ = app.update(Message::Run(RunScope::All));
        let _ = app.update(Message::Engine(Event::Disconnected));
        assert!(app.pending_run.is_none());
        Ok(())
    }

    fn titles(app: &App) -> Vec<&str> {
        app.tabs.iter().map(|tab| tab.title.as_str()).collect()
    }

    #[test]
    fn code_opens_in_its_own_tab_and_a_late_list_is_ignored() {
        let (mut app, _) = App::with_startup(None);
        let connected = || {
            Message::Engine(Event::Connected {
                kind: castordb_core::DriverKind::Postgres,
                label: "sample".into(),
                tables: Vec::new(),
            })
        };
        let _ = app.update(connected());
        let id = 7;
        app.routines = Some(routines::List { id, result: None });
        let listed = |id, error: &str| {
            Message::Engine(Event::RoutinesListed {
                id,
                result: Err(error.into()),
            })
        };
        let _ = app.update(listed(id + 1, "late"));
        assert!(app.routines.as_ref().is_some_and(|list| list.result.is_none()));
        let _ = app.update(listed(id, "now"));
        assert!(app.routines.as_ref().is_some_and(|list| list.result.is_some()));

        let loaded = |result| {
            Message::Engine(Event::RoutineLoaded {
                name: "tidy".into(),
                result,
            })
        };
        let _ = app.update(loaded(Err("no permission".into())));
        assert_eq!(app.tabs.len(), 1);
        let _ = app.update(loaded(Ok("CREATE PROCEDURE tidy".into())));
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tab().title, "tidy");
        assert!(!app.tab().dirty);

        let _ = app.update(connected());
        assert!(app.routines.is_none());
    }

    #[test]
    fn find_and_replace_walk_matches_and_undo_in_one_step() {
        use crate::find::Action as Find;
        use text_editor::{Action::*, Edit::Insert};
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        let typed = "select Name from users where name = 'x';";
        for c in typed.chars() {
            let _ = app.update(Message::EditorAction(Edit(Insert(c))));
        }
        let selected = |app: &App| app.tab().editor.selection();

        let _ = app.update(Message::Find(Find::Open));
        assert!(app.tab().find.is_some());
        // Typing jumps to the first match after the cursor, wrapping to the top.
        let _ = app.update(Message::Find(Find::Query("name".into())));
        assert_eq!(selected(&app).as_deref(), Some("Name"));
        let _ = app.update(Message::Find(Find::Next));
        assert_eq!(
            app.tab().editor.cursor().position.column,
            "select Name from users where name".len()
        );
        let _ = app.update(Message::Find(Find::Previous));
        assert_eq!(selected(&app).as_deref(), Some("Name"));

        // Replace changes the selected match and moves to the next one.
        let _ = app.update(Message::Find(Find::Replacement("label".into())));
        let _ = app.update(Message::Find(Find::Replace));
        assert_eq!(
            app.tab().editor.text(),
            "select label from users where name = 'x';"
        );
        assert_eq!(selected(&app).as_deref(), Some("name"));
        assert!(app.tab().dirty);

        let _ = app.update(Message::Undo);
        assert_eq!(app.tab().editor.text(), typed);

        // Case-sensitive replace-all is a single undo step and never runs SQL.
        let _ = app.update(Message::Find(Find::ToggleCase));
        let _ = app.update(Message::Find(Find::ReplaceAll));
        assert_eq!(
            app.tab().editor.text(),
            "select Name from users where label = 'x';"
        );
        assert!(app.tab().query.is_none() && matches!(app.tab().status, QueryStatus::Idle));
        let _ = app.update(Message::Undo);
        assert_eq!(app.tab().editor.text(), typed);

        let _ = app.update(Message::Find(Find::Query("missing".into())));
        let _ = app.update(Message::Find(Find::Next));
        assert_eq!(app.notice.as_deref(), Some("No matches for “missing”"));
        // Esc closes the bar when no query is running.
        let _ = app.update(Message::Cancel);
        assert!(app.tab().find.is_none());
    }

    #[test]
    fn find_whole_word_in_a_reversed_selection_replaces_inside_it_only() {
        use crate::find::Action as Find;
        use text_editor::{Cursor, Position};
        let sql = "select id, customer_id from a where id = 1;\n\
                   select id, customer_id, 'café' from b\n\
                   where id = 2 and nom = 'Café';\n\
                   select id from c;";
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        app.tab_mut().load_file("scope.sql".into(), sql);
        // Selected from the end of line 2 back to the start of line 1.
        app.tab_mut().editor.move_to(Cursor {
            position: Position { line: 1, column: 0 },
            selection: Some(Position {
                line: 2,
                column: "where id = 2 and nom = 'Café';".len(),
            }),
        });
        let scope = |app: &App| {
            let find = app.tab().find.as_ref().expect("find bar");
            app.tab().editor.text()[find.scope.clone().expect("scope")].to_owned()
        };
        let line = |app: &App| app.tab().editor.cursor().position.line;

        let _ = app.update(Message::Find(Find::Open));
        let _ = app.update(Message::Find(Find::ToggleWholeWord));
        // Typing selects a match, yet In selection still takes the block the bar opened with.
        let _ = app.update(Message::Find(Find::Query("id".into())));
        let _ = app.update(Message::Find(Find::ToggleInSelection));
        let block = "select id, customer_id, 'café' from b\nwhere id = 2 and nom = 'Café';";
        assert_eq!(scope(&app), block);
        // Jumping visits only the two whole-word matches inside, and wraps between them.
        let mut lines = Vec::new();
        for _ in 0..4 {
            let _ = app.update(Message::Find(Find::Next));
            assert_eq!(app.tab().editor.selection().as_deref(), Some("id"));
            lines.push(line(&app));
        }
        assert_eq!(lines, [2, 1, 2, 1]);
        let _ = app.update(Message::Find(Find::Previous));
        assert_eq!(line(&app), 2);
        assert_eq!(scope(&app), block);

        // A longer replacement grows the scope, so the accented matches at its end still count.
        let _ = app.update(Message::Find(Find::Replacement("customer_ref".into())));
        let _ = app.update(Message::Find(Find::ReplaceAll));
        let once = sql
            .replacen(
                "select id, customer_id, 'café'",
                "select customer_ref, customer_id, 'café'",
                1,
            )
            .replacen("where id = 2", "where customer_ref = 2", 1);
        assert_eq!(app.tab().editor.text(), once);
        let _ = app.update(Message::Find(Find::Query("CAFÉ".into())));
        let _ = app.update(Message::Find(Find::Replacement("tea".into())));
        let _ = app.update(Message::Find(Find::ReplaceAll));
        let twice = once.replace("café", "tea").replace("Café", "tea");
        assert_eq!(app.tab().editor.text(), twice);
        assert_eq!(
            scope(&app),
            "select customer_ref, customer_id, 'tea' from b\nwhere customer_ref = 2 and nom = 'tea';"
        );

        // Each Replace all is one undo step, and the scope follows the text back.
        let _ = app.update(Message::Undo);
        assert_eq!(app.tab().editor.text(), once);
        let _ = app.update(Message::Undo);
        assert_eq!(app.tab().editor.text(), sql);
        assert_eq!(scope(&app), block);

        // Off again, the search reaches the whole script.
        let _ = app.update(Message::Find(Find::ToggleInSelection));
        let _ = app.update(Message::Find(Find::Query("id".into())));
        let mut lines = std::collections::BTreeSet::new();
        for _ in 0..5 {
            let _ = app.update(Message::Find(Find::Next));
            lines.insert(line(&app));
        }
        assert_eq!(lines.into_iter().collect::<Vec<_>>(), [0, 1, 2, 3]);
    }

    #[test]
    fn line_actions_are_local_undoable_and_ignore_home() {
        let (mut app, _) = App::with_startup(None);
        app.tab_mut()
            .load_file("sample.sql".into(), "SELECT 1;\r\nSELECT 2;");
        let _ = app.update(Message::Lines(editor::LineAction::Comment));
        assert!(!app.tab().dirty);
        let _ = app.update(Message::SelectTab(0));
        let _ = app.update(Message::Lines(editor::LineAction::Comment));
        assert_eq!(app.tab().file_contents(), "-- SELECT 1;\r\nSELECT 2;");
        assert!(app.tab().dirty && app.tab().query.is_none());
        let _ = app.update(Message::Undo);
        assert!(!app.tab().dirty);
        let _ = app.update(Message::Redo);
        assert!(app.tab().dirty && app.tab().query.is_none());
    }

    #[test]
    fn format_is_one_undo_step_for_the_script_or_selection_and_never_runs_sql() {
        use castordb_core::format::KeywordCase;
        use text_editor::{Action::*, Edit::Insert, Motion};
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        let typed = "select id, name from items where id = 1;";
        for c in typed.chars() {
            let _ = app.update(Message::EditorAction(Edit(Insert(c))));
        }
        let formatted = "SELECT\n  id,\n  name\nFROM\n  items\nWHERE\n  id = 1;";
        let _ = app.update(Message::Format(formatting::Action::Run));
        assert_eq!(app.tab().editor.text(), formatted);
        assert!(app.tab().dirty);
        assert!(app.tab().query.is_none() && matches!(app.tab().status, QueryStatus::Idle));
        assert!(app
            .notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Formatted the script")));
        let _ = app.update(Message::Format(formatting::Action::Run));
        assert_eq!(app.notice.as_deref(), Some("The script is already formatted"));
        let _ = app.update(Message::Undo);
        assert_eq!(app.tab().editor.text(), typed);
        let _ = app.update(Message::Redo);
        assert_eq!(app.tab().editor.text(), formatted);

        // Only the selected statement changes, with the chosen options.
        let _ = app.update(Message::Format(formatting::Action::Indent(4)));
        let _ = app.update(Message::Format(formatting::Action::Keywords(KeywordCase::Lower)));
        app.tab_mut().editor = text_editor::Content::with_text("select 1;\nselect a, b from t;");
        let _ = app.update(Message::EditorAction(Move(Motion::DocumentEnd)));
        let _ = app.update(Message::EditorAction(Select(Motion::Home)));
        let _ = app.update(Message::Format(formatting::Action::Run));
        assert_eq!(
            app.tab().editor.text(),
            "select 1;\nselect\n    a,\n    b\nfrom\n    t;"
        );
        let _ = app.update(Message::Undo);
        assert_eq!(app.tab().editor.text(), "select 1;\nselect a, b from t;");
        assert!(app.tab().query.is_none());
    }

    #[test]
    fn late_plan_events_cannot_replace_a_new_plan_or_a_different_tab() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        app.tab_mut().plan = Some(Plan::loading(42));
        let _ = app.update(Message::NewTab);
        let reply = |id| {
            Message::Engine(Event::Explained {
                id,
                result: Err("No such table".into()),
            })
        };
        let _ = app.update(reply(41));
        assert!(app.tabs[0].plan.as_ref().is_some_and(|p| p.result.is_none()));
        let _ = app.update(reply(42));
        assert!(app.tab().plan.is_none());
        assert!(matches!(
            app.tabs[0].plan.as_ref().and_then(|p| p.result.as_ref()),
            Some(Err(_))
        ));
        let _ = app.update(Message::SelectTab(0));
        let _ = app.update(Message::EditorAction(text_editor::Action::Edit(
            text_editor::Edit::Insert('x'),
        )));
        let _ = app.update(reply(42));
        assert!(app.tab().plan.is_none());
        app.tab_mut().plan = Some(Plan::loading(43));
        let _ = app.update(Message::Engine(Event::Disconnected));
        assert!(app.tab().plan.is_none());
    }

    #[tokio::test]
    async fn explain_preserves_the_open_result_cursor_and_history() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("explain.db");
        std::fs::File::create(&path)?;
        let (mut app, _) = App::with_startup(Some(Startup::Local(path)));
        let (handle, mut events) = engine::spawn(1);
        let _ = app.update(Message::EngineReady(handle));
        let mut receive = async |app: &mut App| -> Result<(), Box<dyn std::error::Error>> {
            let event = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
                .await?
                .ok_or("Engine stopped")?;
            let _ = app.update(Message::Engine(event));
            Ok(())
        };
        receive(&mut app).await?;
        app.tab_mut().editor =
            text_editor::Content::with_text("SELECT 1 UNION ALL SELECT 2; SELECT * FROM missing;");
        let _ = app.update(Message::Run(RunScope::Current));
        receive(&mut app).await?;
        let cursor = app.tab().query;
        assert!(app.tab().grid.has_more());
        let _ = app.update(Message::Plan(plan::Action::Open));
        receive(&mut app).await?;
        assert!(
            matches!(app.tab().plan.as_ref().and_then(|p| p.result.as_ref()), Some(Ok(steps)) if !steps.is_empty())
        );
        let _ = app.update(Message::Cancel);
        assert!(app.tab().plan.is_none());
        assert_eq!(app.tab().query, cursor);
        assert_eq!(app.history.entries.len(), 1);
        let _ = app.update(Message::LoadMore);
        receive(&mut app).await?;
        assert_eq!(app.tab().grid.row_count(), 2);
        Ok(())
    }

    #[test]
    fn diagram_returns_to_chart_then_grid_without_replaying_sql() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        app.tab_mut().grid.append(castordb_core::Page {
            columns: vec![castordb_core::ColumnMeta {
                name: "value".into(),
                type_name: "integer".into(),
            }]
            .into(),
            rows: vec![vec![castordb_core::Value::Int(7)]],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        let _ = app.update(Message::Chart(crate::chart::Action::Open));
        assert!(app.tab().chart.is_some());
        app.diagram = Some(Diagram::loading(12));
        let _ = app.update(Message::Cancel);
        assert!(app.diagram.is_none());
        assert!(app.tab().chart.is_some());
        app.notice = None;
        let _ = app.update(Message::Run(RunScope::All));
        assert!(app.notice.is_none());
        let _ = app.update(Message::Cancel);
        assert!(app.tab().chart.is_none());
        assert_eq!(app.tab().grid.visible_count(), 1);
    }

    #[test]
    fn grid_header_clicks_sort_and_menu_choices_run_then_close() {
        use crate::grid::MenuTarget;
        use castordb_core::Value;
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        app.tab_mut().grid.append(castordb_core::Page {
            columns: ["id", "name"]
                .map(|name| castordb_core::ColumnMeta {
                    name: name.into(),
                    type_name: "text".into(),
                })
                .to_vec()
                .into(),
            rows: vec![
                vec![Value::Int(2), Value::Text("b".into())],
                vec![Value::Int(1), Value::Text("a".into())],
            ],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        app.tab_mut().filters.columns = app.tab().grid.columns().clone();
        // A press and release on the same header sorts by it.
        let _ = app.update(Message::Grid(GridAction::HeaderPress(0)));
        let _ = app.update(Message::Grid(GridAction::HeaderRelease));
        assert_eq!(app.tab().filters.active.sort.map(|sort| sort.column), Some(0));
        assert_eq!(app.tab().grid.visible_rows().next().unwrap()[0], Value::Int(1));

        let open_menu = |app: &mut App| {
            let _ = app.update(Message::Grid(GridAction::Target(MenuTarget::Cell {
                position: 0,
                column: 1,
            })));
            let _ = app.update(Message::Grid(GridAction::Menu(iced::Point::ORIGIN)));
            assert!(app.tab().grid.menu_open());
        };
        open_menu(&mut app);
        // Escape closes the menu without cancelling anything else.
        let _ = app.update(Message::Cancel);
        assert!(!app.tab().grid.menu_open());
        open_menu(&mut app);
        let _ = app.update(Message::Grid(GridAction::Choose(Box::new(Message::Grid(
            GridAction::Copy { headers: true },
        )))));
        assert!(!app.tab().grid.menu_open());
        assert_eq!(app.notice.as_deref(), Some("1 cell copied to clipboard"));
        let _ = app.update(Message::Grid(GridAction::Profile));
        assert!(app.tab().grid.inspecting());
        assert_eq!(
            app.tab().grid.column_profile().map(|profile| profile.name),
            Some("name".to_owned())
        );
    }

    /// `sales.orders` (id, shop, region) with a composite key to `crm.shops` (id, region).
    fn orders_preview() -> App {
        use castordb_core::schema::{Endpoint, Entity, Link};
        use castordb_core::{ColumnInfo, ColumnMeta, DriverKind, Page, Value};
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::Engine(Event::Connected {
            kind: DriverKind::Postgres,
            label: "shop".into(),
            tables: vec![],
        }));
        let table = |schema: &str, name: &str| TableRef {
            schema: Some(schema.into()),
            name: name.into(),
        };
        let entity = |table, names: &[&str]| Entity {
            table,
            columns: names
                .iter()
                .map(|&name| ColumnInfo {
                    name: name.into(),
                    data_type: "integer".into(),
                    nullable: true,
                    primary_key: false,
                })
                .collect(),
        };
        let link = |from, to| Link {
            from: Endpoint {
                table: 0,
                column: from,
            },
            to: Endpoint { table: 1, column: to },
        };
        let tab = app.tab_mut();
        tab.preview_of = Some(table("sales", "orders"));
        let _ = tab.start(7);
        tab.on_page(Arc::new(Page {
            columns: ["id", "shop", "region"]
                .map(|name| ColumnMeta {
                    name: name.into(),
                    type_name: "integer".into(),
                })
                .to_vec()
                .into(),
            rows: vec![
                vec![Value::Int(1), Value::Int(4), Value::Int(9)],
                vec![Value::Int(2), Value::Int(4), Value::Null],
            ],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        }));
        app.keys = Keys::Loading(8);
        assert!(menu_references(&mut app, 0, 1).is_empty());
        let schema = Arc::new(Schema {
            tables: vec![
                entity(table("sales", "orders"), &["id", "shop", "region"]),
                entity(table("crm", "shops"), &["id", "region"]),
            ],
            links: vec![link(1, 0), link(2, 1)],
            keys: vec![vec![link(1, 0), link(2, 1)]],
        });
        for id in [6, 8] {
            // An answer to another request is ignored.
            assert!(matches!(app.keys, Keys::Loading(8)));
            let _ = app.update(Message::Engine(Event::SchemaLoaded {
                id,
                result: Ok(Arc::clone(&schema)),
            }));
        }
        app
    }

    fn menu_references(app: &mut App, position: usize, column: usize) -> Vec<Reference> {
        use crate::grid::MenuTarget;
        let target = MenuTarget::Cell { position, column };
        let _ = app.update(Message::Grid(GridAction::Target(target)));
        let _ = app.update(Message::Grid(GridAction::Menu(iced::Point::ORIGIN)));
        app.tab().grid.references().to_vec()
    }

    #[test]
    fn a_foreign_key_opens_its_row_in_a_new_filtered_tab() {
        use crate::grid::GridAction;
        let mut app = orders_preview();
        assert!(menu_references(&mut app, 0, 0).is_empty());
        let found = menu_references(&mut app, 0, 2);
        assert_eq!(found.len(), 1);
        let follow = Message::Grid(GridAction::Follow(found[0].clone()));
        let _ = app.update(Message::Grid(GridAction::Choose(Box::new(follow))));
        assert!(!app.tabs[0].grid.menu_open());
        assert_eq!(app.active_tab, 1);
        let tab = app.tab_mut();
        assert_eq!(tab.title, "crm.shops");
        assert!(tab.filters.open);
        let filtered = "SELECT * FROM \"crm\".\"shops\"\nWHERE \"id\" = 4\n  AND \"region\" = 9";
        assert!(tab.editor.text().starts_with(filtered), "{}", tab.editor.text());
        // Sorting keeps the row filter; Clear goes back to the whole table.
        let columns = app.tabs[0].grid.columns().clone();
        app.tab_mut().filters.columns = columns;
        let _ = app.update(Message::Filter(Action::Sort(0)));
        let text = app.tab().editor.text();
        assert!(text.starts_with(filtered) && text.contains("ORDER BY"), "{text}");
        let _ = app.update(Message::Filter(Action::Clear));
        assert!(!app.tab().editor.text().contains("WHERE"));
    }

    #[test]
    fn null_keys_free_queries_and_closed_connections_open_nothing() {
        let mut app = orders_preview();
        // One NULL part disables the entry, whichever part was clicked.
        for column in [1, 2] {
            let found = menu_references(&mut app, 1, column);
            assert!(found.len() == 1 && found[0].is_null());
        }
        // The same rows from a free query are not known to belong to the table.
        let table = app.tab_mut().preview_of.take();
        assert!(menu_references(&mut app, 0, 1).is_empty());
        app.tab_mut().preview_of = table;
        assert_eq!(menu_references(&mut app, 0, 1).len(), 1);
        let _ = app.update(Message::Engine(Event::Disconnected));
        assert!(menu_references(&mut app, 0, 1).is_empty());
    }

    #[test]
    fn copy_row_as_without_a_selection_explains_what_to_do() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        let _ = app.update(Message::CopyRowAs(crate::grid::CopyFormat::Markdown));
        assert_eq!(
            app.notice.as_deref(),
            Some("Click a cell or a row number, then copy the row")
        );
    }

    #[test]
    fn copy_selection_as_without_a_selection_explains_what_to_do() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        let _ = app.update(Message::CopySelectionAs(crate::grid::CopyFormat::Csv));
        assert_eq!(
            app.notice.as_deref(),
            Some("Click a cell or drag over cells, then copy the selection")
        );
    }

    #[test]
    fn rows_are_copied_as_insert_for_the_connected_engine() {
        use castordb_core::{ColumnMeta, DriverKind, Page, Value};
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        let copy = Message::CopyRowAs(CopyFormat::Insert);
        let _ = app.update(copy.clone());
        assert_eq!(
            app.notice.as_deref(),
            Some("Connect to a database to copy rows as INSERT")
        );
        app.connection = ConnectionState::Connected {
            label: "db".into(),
            kind: DriverKind::MySql,
        };
        let _ = app.update(copy.clone());
        assert_eq!(
            app.notice.as_deref(),
            Some("Click a cell or a row number, then copy the row")
        );
        let grid = &mut app.tab_mut().grid;
        grid.append(Page {
            columns: vec![ColumnMeta {
                name: "id".into(),
                type_name: "INT".into(),
            }]
            .into(),
            rows: vec![vec![Value::Int(1)]],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        grid.select(Selection::Row(0));
        let _ = app.update(copy.clone());
        assert_eq!(
            app.notice.as_deref(),
            Some("Row copied as INSERT for MySQL. Replace my_table with your table")
        );
        app.tab_mut().preview_of = Some(TableRef {
            schema: None,
            name: "orders".into(),
        });
        let _ = app.update(copy);
        assert_eq!(app.notice.as_deref(), Some("Row copied as INSERT for MySQL"));
    }

    #[test]
    fn home_keeps_sql_and_ignores_shortcuts_for_hidden_tabs() {
        let (mut app, _) = App::with_startup(None);
        assert!(app.home);
        let _ = app.update(Message::SelectTab(0));
        app.tab_mut().editor = text_editor::Content::with_text("SELECT 1");
        let _ = app.update(Message::Home);
        app.notice = None;
        let _ = app.update(Message::Run(RunScope::All));
        let _ = app.update(Message::CopyCell);
        let _ = app.update(Message::CopyRowAs(crate::grid::CopyFormat::Json));
        let _ = app.update(Message::ToggleEditor);
        assert!(app.notice.is_none());
        assert!(!app.editor_expanded);
        let _ = app.update(Message::CloseActiveTab);
        assert!(!app.home);
        assert_eq!(app.tab().editor.text(), "SELECT 1");
    }

    #[test]
    fn only_a_matching_keyed_preview_can_edit_and_shortcuts_cannot_replace_it() {
        use castordb_core::{ColumnInfo, ColumnMeta, DriverKind, Page, TableInfo, TableKind, TableRef};
        let (mut app, _) = App::with_startup(None);
        let table = TableRef {
            schema: None,
            name: "items".into(),
        };
        let _ = app.update(Message::Engine(Event::Connected {
            kind: DriverKind::Sqlite,
            label: "test.db".into(),
            tables: vec![TableInfo {
                table: table.clone(),
                kind: TableKind::Table,
            }],
        }));
        let _ = app.tab_mut().start(7);
        app.tab_mut().on_page(Arc::new(Page {
            columns: Arc::from([ColumnMeta {
                name: "id".into(),
                type_name: "INTEGER".into(),
            }]),
            rows: vec![],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        }));
        let mut columns = [ColumnInfo {
            name: "id".into(),
            data_type: "INTEGER".into(),
            nullable: false,
            primary_key: true,
        }];
        let _ = app.start_editing(&table, &columns);
        assert!(app.editing.is_none());
        app.tab_mut().preview_of = Some(table.clone());
        columns[0].primary_key = false;
        let _ = app.start_editing(&table, &columns);
        assert!(app.editing.is_none());
        columns[0].primary_key = true;
        app.tables[0].info.kind = TableKind::View;
        let _ = app.start_editing(&table, &columns);
        assert!(app.editing.is_none());
        app.tables[0].info.kind = TableKind::Table;
        let _ = app.start_editing(&table, &columns);
        let _ = app.update(Message::Edit(editing::Action::Add));
        for message in [
            Message::NewTab,
            Message::Run(RunScope::All),
            Message::CloseActiveTab,
            Message::Home,
            Message::Disconnect,
        ] {
            let _ = app.update(message);
        }
        assert!(app.editing.as_ref().is_some_and(Editing::dirty));
        assert_eq!(app.tab().query, Some(7));
        assert!(!app.home);
    }

    #[test]
    fn reconnecting_restores_explorer_and_clears_the_previous_filter() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::ToggleSidebar);
        assert!(!app.sidebar_open);
        let _ = app.update(Message::NewPostgres);
        assert!(app.sidebar_open && app.form_open);
        assert_eq!(app.form.kind, castordb_core::DriverKind::Postgres);
        let _ = app.update(Message::FilterTables("customers".into()));
        let _ = app.update(Message::Engine(Event::Connected {
            kind: castordb_core::DriverKind::Sqlite,
            label: "example.db".into(),
            tables: vec![],
        }));
        assert!(!app.home && !app.form_open);
        assert!(app.filter.is_empty());
        let _ = app.update(Message::ToggleEditor);
        assert!(app.editor_expanded);
        let _ = app.update(Message::NewTab);
        assert!(!app.editor_expanded);
    }

    #[test]
    fn tabs_open_select_and_close() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::NewTab);
        let _ = app.update(Message::NewTab);
        assert_eq!(titles(&app), ["Query 1", "Query 2", "Query 3"]);
        assert_eq!(app.active_tab, 2);

        let _ = app.update(Message::SelectTab(0));
        let _ = app.update(Message::CloseTab(0));
        assert_eq!(titles(&app), ["Query 2", "Query 3"]);
        assert_eq!(app.tab().title, "Query 2");

        // Closing a tab before the active one keeps the same tab active.
        let _ = app.update(Message::SelectTab(1));
        let _ = app.update(Message::CloseTab(0));
        assert_eq!(app.tab().title, "Query 3");

        // Closing the last tab opens a fresh one.
        let _ = app.update(Message::CloseActiveTab);
        assert_eq!(titles(&app), ["Query 4"]);
        assert_eq!(app.active_tab, 0);

        // Out-of-range indices are ignored.
        let _ = app.update(Message::CloseTab(7));
        let _ = app.update(Message::SelectTab(7));
        assert_eq!(app.active_tab, 0);
    }

    #[test]
    fn filtering_an_edited_preview_never_replaces_sql_or_reruns_the_query() {
        use castordb_core::{ColumnMeta, Page, TableRef, Value};
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        let tab = app.tab_mut();
        tab.preview_of = Some(TableRef {
            schema: None,
            name: "items".into(),
        });
        let _ = tab.start(19);
        tab.on_page(Arc::new(Page {
            columns: Arc::from([ColumnMeta {
                name: "id".into(),
                type_name: "INTEGER".into(),
            }]),
            rows: vec![vec![Value::Int(1)], vec![Value::Int(2)]],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        }));
        let edit = text_editor::Edit::Paste(Arc::new("DELETE FROM items RETURNING id".into()));
        let _ = app.update(Message::EditorAction(text_editor::Action::Edit(edit)));
        assert!(app.tab().preview_of.is_none());
        for action in [
            Action::Open,
            Action::Search("2".into()),
            Action::Apply,
            Action::Sort(0),
        ] {
            let _ = app.update(Message::Filter(action));
        }
        assert_eq!(app.tab().grid.visible_count(), 1);
        assert_eq!(app.tab().query, Some(19));
        assert_eq!(app.tab().editor.text(), "DELETE FROM items RETURNING id");
        let _ = app.update(Message::Filter(Action::Clear));
        assert_eq!(app.tab().grid.visible_count(), 2);
    }

    #[test]
    fn open_table_never_overwrites_a_dirty_preview_tab() {
        use castordb_core::{TableInfo, TableKind, TableRef};
        let (mut app, _) = App::with_startup(None);
        let table = TableRef {
            schema: None,
            name: "items".into(),
        };
        let _ = app.update(Message::Engine(Event::Connected {
            kind: castordb_core::DriverKind::Sqlite,
            label: "sample".into(),
            tables: vec![TableInfo {
                table: table.clone(),
                kind: TableKind::Table,
            }],
        }));
        let tab = app.tab_mut();
        tab.preview_of = Some(table);
        tab.editor = text_editor::Content::with_text("SELECT custom FROM items");
        tab.dirty = true;

        let _ = app.open_table(0);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tabs[0].editor.text(), "SELECT custom FROM items");
        assert!(app.tabs[0].dirty);
        assert_eq!(app.active_tab, 1);
    }

    #[test]
    fn dismissed_completion_does_not_reopen_when_metadata_arrives() {
        use castordb_core::{TableInfo, TableKind, TableRef};
        let (mut app, _) = App::with_startup(None);
        let table = TableRef {
            schema: None,
            name: "items".into(),
        };
        let _ = app.update(Message::Engine(Event::Connected {
            kind: castordb_core::DriverKind::Sqlite,
            label: "sample".into(),
            tables: vec![TableInfo {
                table: table.clone(),
                kind: TableKind::Table,
            }],
        }));
        app.tables[0].columns = ColumnsState::Loading;
        app.tab_mut().editor = text_editor::Content::with_text("SELECT * FROM items i WHERE i");
        app.tab_mut()
            .editor
            .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        let _ = app.update(Message::EditorAction(text_editor::Action::Edit(
            text_editor::Edit::Insert('.'),
        )));
        assert!(app.tab().completion.is_some());
        let _ = app.update(Message::Complete(Completion::Dismiss));
        let _ = app.update(Message::Engine(Event::Columns {
            table,
            columns: vec![],
        }));
        assert!(app.tab().completion.is_none());
        assert!(!app.tables[0].expanded);
        assert!(app.tab().query.is_none());
    }

    #[tokio::test]
    async fn postgres_completion_loads_real_columns_without_executing_editor_sql() {
        use castordb_core::{ConnectionConfig, DriverKind, TableInfo, TableKind, TableRef};
        let Some(url) = std::env::var("CASTORDB_PG_URL").ok().filter(|s| !s.is_empty()) else {
            return;
        };
        let (handle, mut events) = engine::spawn(100);
        let config = PostgresConfig::from_url(&url).unwrap();
        handle
            .send(Request::Connect(ConnectionConfig::Postgres(config)))
            .unwrap();
        assert!(matches!(events.recv().await, Some(Event::Connected { .. })));
        // The explorer normally excludes system views. This read-only fixture
        // exists in every PostgreSQL database and requires no schema writes.
        let info = TableInfo {
            table: TableRef {
                schema: Some("information_schema".into()),
                name: "tables".into(),
            },
            kind: TableKind::View,
        };
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::EngineReady(handle));
        let _ = app.update(Message::Engine(Event::Connected {
            kind: DriverKind::Postgres,
            label: "test".into(),
            tables: vec![info],
        }));
        app.tab_mut().editor =
            text_editor::Content::with_text("SELECT * FROM information_schema.tables AS t WHERE t.table_n");
        app.tab_mut()
            .editor
            .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        let _ = app.update(Message::Complete(Completion::Open));
        assert!(matches!(app.tables[0].columns, ColumnsState::Loading));
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap();
        let _ = app.update(Message::Engine(event));
        assert!(app.tab().completion.as_ref().is_some_and(Menu::has_items));
        let _ = app.update(Message::Complete(Completion::Accept(None)));
        assert!(app.tab().editor.text().ends_with("t.table_name"));
        assert!(app.tab().query.is_none());
        assert!(!app.tables[0].expanded);
    }

    #[test]
    fn query_events_reach_the_tab_that_owns_the_query() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::NewTab);
        app.tabs[0].query = Some(5);
        app.tabs[1].query = Some(6);

        let _ = app.update(Message::Engine(Event::QueryFailed {
            id: 6,
            error: "boom".into(),
        }));
        assert!(matches!(app.tabs[1].status, QueryStatus::Failed(ref e) if e == "boom"));
        assert!(matches!(app.tabs[0].status, QueryStatus::Idle));

        // Events for a query no tab shows any more are dropped.
        let _ = app.update(Message::Engine(Event::QueryCancelled { id: 99 }));
        assert!(matches!(app.tabs[0].status, QueryStatus::Idle));
    }

    #[test]
    fn finished_runs_enter_the_history_and_reopen_in_a_new_tab() {
        let (mut app, _) = App::with_startup(None);
        app.history.start(7, "SELECT 42", "shop.db");
        app.history.start(8, "SELECT 'released'", "shop.db");
        app.history.forget(8);
        let _ = app.update(Message::Engine(Event::QueryFailed {
            id: 7,
            error: "boom".into(),
        }));
        let _ = app.update(Message::Engine(Event::QueryCancelled { id: 8 }));
        assert_eq!(app.history.entries.len(), 1);
        let entry = app.history.entries[0].clone();
        assert_eq!(entry.status, history::Status::Failed);
        assert_eq!(entry.error.as_deref(), Some("boom"));

        let _ = app.update(Message::ShowHistory(true));
        assert!(app.history_open);
        let _ = app.update(Message::OpenHistoryEntry(entry.id));
        assert_eq!(app.tabs.len(), 2);
        assert!(!app.home);
        assert_eq!(app.tab().editor.text(), "SELECT 42");
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    use castordb_core::{ConnectionConfig, DriverKind, SslMode};

    #[test]
    fn command_line_argument_is_a_file_or_a_postgres_url() {
        assert_eq!(
            Startup::parse(OsStr::new("data/shop.db")),
            Ok(Startup::Local(PathBuf::from("data/shop.db")))
        );
        let Ok(Startup::Postgres(config)) =
            Startup::parse(OsStr::new("postgresql://me:pw@db.local:6543/app?sslmode=require"))
        else {
            panic!("expected a PostgreSQL target");
        };
        assert_eq!((config.host.as_str(), config.port), ("db.local", 6543));
        assert_eq!(config.ssl_mode, SslMode::Require);
        assert!(Startup::parse(OsStr::new("postgres://")).is_err());
        let Ok(Startup::MySql(config)) = Startup::parse(OsStr::new("mariadb://me@db.local/shop")) else {
            panic!("expected a MySQL target");
        };
        assert_eq!(
            (config.host.as_str(), config.port, config.database.as_str()),
            ("db.local", 3306, "shop")
        );
        assert!(Startup::parse(OsStr::new("mysql://db.local")).is_err());
        let Ok(Startup::SqlServer(config)) = Startup::parse(OsStr::new("mssql://sa@db.local/sales")) else {
            panic!("expected a SQL Server target");
        };
        assert_eq!((config.port, config.database.as_str()), (1433, "sales"));
        for (url, port) in [
            ("clickhouse://me@db.local/logs", 8123),
            ("ch://me@db.local/logs?sslmode=require", 8443),
            ("clickhouse://me@db.local:9999/logs?sslmode=require", 9999),
        ] {
            let Ok(Startup::ClickHouse(config)) = Startup::parse(OsStr::new(url)) else {
                panic!("expected a ClickHouse target");
            };
            assert_eq!((config.port, config.database.as_str()), (port, "logs"));
        }
        let Ok(Startup::Oracle(config)) = Startup::parse(OsStr::new("oracle://hr@db.local/ORCLPDB1")) else {
            panic!("expected an Oracle target");
        };
        assert_eq!((config.port, config.database.as_str()), (1521, "ORCLPDB1"));
        let Ok(Startup::LibSql(config)) = Startup::parse(OsStr::new("libsql://shop.turso.io")) else {
            panic!("expected a libSQL target");
        };
        assert_eq!((config.port, config.host.as_str()), (443, "shop.turso.io"));
    }

    #[test]
    fn the_form_fills_from_a_sql_server_url_and_defaults_to_master() {
        use crate::connection_form::{ConnectionForm, FormMessage};
        let mut form = ConnectionForm::from_mysql(MySqlConfig::default());
        form.update(FormMessage::Kind(DriverKind::SqlServer));
        assert_eq!((form.port.as_str(), form.user.as_str()), ("1433", "sa"));
        let Ok(ConnectionConfig::SqlServer(config)) = form.to_config(None, None) else {
            panic!("expected a SQL Server config");
        };
        assert_eq!(config.database, "master");
        form.update(FormMessage::PastedUrl(
            "sqlserver://app:secret@db.local:51433/sales".into(),
        ));
        assert_eq!(form.kind, DriverKind::SqlServer);
        assert!(form.url.is_empty(), "the URL holds a password");
        let Ok(ConnectionConfig::SqlServer(config)) = form.to_config(None, None) else {
            panic!("expected a SQL Server config");
        };
        assert_eq!((config.port, config.database.as_str()), (51433, "sales"));
        assert_eq!(config.password.as_deref(), Some("secret"));
        form.update(FormMessage::PastedUrl("ch://app:secret@db.local/logs".into()));
        assert_eq!(form.kind, DriverKind::ClickHouse);
        let Ok(ConnectionConfig::ClickHouse(config)) = form.to_config(None, None) else {
            panic!("expected a ClickHouse config");
        };
        assert_eq!((config.port, config.database.as_str()), (8123, "logs"));
        let mut form = ConnectionForm::from_mysql(MySqlConfig::default());
        form.update(FormMessage::Kind(DriverKind::Oracle));
        assert_eq!((form.port.as_str(), form.user.as_str()), ("1521", "system"));
        assert!(form.to_config(None, None).is_err(), "Oracle needs a service name");
        form.update(FormMessage::PastedUrl(
            "oracle://app:secret@db.local/ORCLPDB1".into(),
        ));
        let Ok(ConnectionConfig::Oracle(config)) = form.to_config(None, None) else {
            panic!("expected an Oracle config");
        };
        assert_eq!((config.port, config.database.as_str()), (1521, "ORCLPDB1"));
        let mut form = ConnectionForm::from_mysql(MySqlConfig::default());
        form.update(FormMessage::Kind(DriverKind::LibSql));
        assert_eq!((form.port.as_str(), form.ssl_mode), ("443", SslMode::VerifyFull));
        form.update(FormMessage::Kind(DriverKind::MySql));
        assert_eq!((form.port.as_str(), form.ssl_mode), ("3306", SslMode::Prefer));
        assert_eq!(form.user, "root");
        form.update(FormMessage::PastedUrl(
            "https://shop.turso.io?authToken=s3cret".into(),
        ));
        assert!(form.url.is_empty());
        let Ok(ConnectionConfig::LibSql(config)) = form.to_config(None, None) else {
            panic!("expected a libSQL config");
        };
        assert_eq!((config.port, config.token.as_deref()), (443, Some("s3cret")));
    }

    #[test]
    fn an_unknown_ssh_host_key_is_shown_then_trusted() {
        let (mut app, _) = App::with_startup(None);
        app.form_open = false;
        let _ = app.update(Message::Engine(Event::HostKeyUnknown {
            host: "bastion:22".into(),
            fingerprint: "SHA256:abc".into(),
        }));
        assert!(app.form_open && app.form.ssh.open);
        assert_eq!(app.form.ssh.offered_key.as_deref(), Some("SHA256:abc"));
        let _ = app.update(Message::TrustHostKey);
        assert_eq!(app.form.ssh.host_key.as_deref(), Some("SHA256:abc"));
        assert_eq!(app.form.ssh.offered_key, None);
    }

    #[test]
    fn the_form_switches_server_defaults_and_fills_from_a_mysql_url() {
        use crate::connection_form::{ConnectionForm, FormMessage};
        let mut form = ConnectionForm::from_postgres(PostgresConfig::default());
        form.update(FormMessage::Kind(DriverKind::MySql));
        assert_eq!((form.port.as_str(), form.user.as_str()), ("3306", "root"));
        assert_eq!(
            form.to_config(None, None),
            Err("Database is required for MySQL".into())
        );
        form.update(FormMessage::Port("3307".into()));
        form.update(FormMessage::Kind(DriverKind::Postgres));
        assert_eq!((form.port.as_str(), form.user.as_str()), ("3307", "postgres"));
        assert_eq!(form.database, "postgres");

        form.update(FormMessage::PastedUrl(
            "mysql://app:secret@db.local:3310/shop".into(),
        ));
        assert_eq!(form.kind, DriverKind::MySql);
        assert!(form.url.is_empty(), "the URL holds a password");
        let Ok(ConnectionConfig::MySql(config)) = form.to_config(None, None) else {
            panic!("expected a MySQL config");
        };
        assert_eq!((config.port, config.database.as_str()), (3310, "shop"));
        assert_eq!(config.password.as_deref(), Some("secret"));
        assert!(form
            .to_profile("p".into())
            .is_ok_and(|p| matches!(p.target, crate::profiles::Target::Mysql { .. })));
    }

    #[test]
    fn dropping_a_file_fills_the_sqlite_form() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::FileDropped(PathBuf::from("C:/data/shop.sqlite")));
        assert_eq!(app.form.kind, castordb_core::DriverKind::Sqlite);
        assert_eq!(
            app.form.local_path,
            PathBuf::from("C:/data/shop.sqlite").display().to_string()
        );
    }

    #[test]
    fn duckdb_file_drop_profile_and_data_preview() {
        use castordb_core::DriverKind;
        for path in ["test.DUCKDB", "test.ddb", ":memory:"] {
            let (mut app, _) = App::with_startup(None);
            let _ = app.update(Message::FileDropped(path.into()));
            assert_eq!(app.form.kind, DriverKind::DuckDb);
            app.form.save_password = true;
            let profile = app.form.to_profile("local".into()).unwrap();
            assert!(!profile.save_password);
            let saved = toml::to_string(&profile).unwrap();
            let form = ConnectionForm::from_profile(&toml::from_str(&saved).unwrap());
            assert_eq!(form.local_path, path);
            assert!(!form.needs_stored_password());
            assert_eq!(
                form.to_config(None, None).unwrap(),
                castordb_core::ConnectionConfig::DuckDb { path: path.into() }
            );
        }
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::FileDropped("O'Brien.parquet".into()));
        assert_eq!(
            app.tab().editor.text(),
            "SELECT * FROM read_parquet('O''Brien.parquet') LIMIT 1000;"
        );
        assert!(app.tab().file.is_none() && app.tab().query.is_none());
        assert_eq!(app.form.local_path, ":memory:");
    }

    #[tokio::test]
    async fn home_opens_duckdb_and_runs_a_query() -> Result<(), Box<dyn std::error::Error>> {
        let (mut app, _) = App::with_startup(None);
        let (handle, mut events) = engine::spawn(10);
        let _ = app.update(Message::EngineReady(handle));
        let _ = app.update(Message::DuckDbMemory);
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
            .await?
            .ok_or("Engine stopped")?;
        let _ = app.update(Message::Engine(event));
        assert!(
            matches!(
                app.connection,
                ConnectionState::Connected {
                    kind: castordb_core::DriverKind::DuckDb,
                    ..
                }
            ),
            "{:?}",
            app.notice
        );
        assert!(!app.home);
        app.tab_mut().editor = text_editor::Content::with_text("SELECT * FROM range(3)");
        let _ = app.update(Message::Run(RunScope::All));
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
            .await?
            .ok_or("Engine stopped")?;
        let _ = app.update(Message::Engine(event));
        assert_eq!(app.tab().grid.visible_count(), 3);
        Ok(())
    }

    fn tab_titles(app: &App) -> Vec<&str> {
        app.tabs.iter().map(|tab| tab.title.as_str()).collect()
    }

    fn type_text(app: &mut App, text: &str) {
        for character in text.chars() {
            let _ = app.update(Message::EditorAction(text_editor::Action::Edit(
                text_editor::Edit::Insert(character),
            )));
        }
    }

    fn loaded(path: &str, contents: &str) -> Message {
        Message::SqlFileLoaded(PathBuf::from(path), Ok(contents.into()))
    }

    #[test]
    fn keys_reach_the_results_and_the_fields() {
        use keyboard::Modifiers;
        let press = |named, modifiers, repeat| {
            global_shortcut(keyboard::Event::KeyPressed {
                key: Key::Named(named),
                modified_key: Key::Named(named),
                physical_key: keyboard::key::Physical::Unidentified(keyboard::key::NativeCode::Unidentified),
                location: keyboard::Location::Standard,
                modifiers,
                text: None,
                repeat,
            })
        };
        let step = |named, modifiers| match press(named, modifiers, true) {
            Some(Message::GridKey(key)) => match *key {
                Message::Grid(GridAction::Step { step, extend }) => Some((step, extend)),
                _ => None,
            },
            _ => None,
        };
        let none = Modifiers::empty();
        assert_eq!(step(Named::ArrowDown, none), Some((Step::Down, false)));
        assert_eq!(step(Named::ArrowLeft, Modifiers::SHIFT), Some((Step::Left, true)));
        assert_eq!(step(Named::Home, none), Some((Step::Home, false)));
        assert_eq!(
            step(Named::End, Modifiers::COMMAND | Modifiers::SHIFT),
            Some((Step::Last, true))
        );
        // Alt and the arrows move lines in the editor.
        assert_eq!(step(Named::ArrowDown, Modifiers::ALT), None);
        // Holding Enter must not open and close the value.
        assert!(press(Named::Enter, none, true).is_none());
        assert!(matches!(
            press(Named::Enter, none, false),
            Some(Message::GridKey(key)) if matches!(*key, Message::ToggleInspector)
        ));
        assert!(matches!(
            press(Named::Enter, Modifiers::COMMAND, false),
            Some(Message::Run(RunScope::Current))
        ));
        assert!(matches!(
            press(Named::Tab, Modifiers::SHIFT, false),
            Some(Message::Tab { backwards: true })
        ));
        assert!(press(Named::Tab, Modifiers::ALT, false).is_none());
        assert!(matches!(
            global_shortcut(keyboard::Event::KeyPressed {
                key: Key::Character("c".into()),
                modified_key: Key::Character("c".into()),
                physical_key: keyboard::key::Physical::Unidentified(
                    keyboard::key::NativeCode::Unidentified,
                ),
                location: keyboard::Location::Standard,
                modifiers: Modifiers::COMMAND,
                text: None,
                repeat: false,
            }),
            Some(Message::GridKey(key)) if matches!(*key, Message::CopyCell)
        ));
        // Keys do nothing without results on screen.
        let (app, _) = App::with_startup(None);
        assert!(!app.grid_shown());
    }

    #[test]
    fn file_shortcuts_open_save_and_save_as() {
        use keyboard::Modifiers;
        let key = |c: &str| Key::Character(c.into());
        assert!(matches!(
            file_shortcut(&key("o"), Modifiers::COMMAND),
            Some(Message::OpenSqlFile)
        ));
        assert!(matches!(
            file_shortcut(&key("s"), Modifiers::COMMAND),
            Some(Message::SaveFile)
        ));
        let shifted = Modifiers::COMMAND | Modifiers::SHIFT;
        assert!(matches!(
            file_shortcut(&key("S"), shifted),
            Some(Message::SaveFileAs)
        ));
        assert!(file_shortcut(&key("s"), Modifiers::empty()).is_none());
        for (typed, change) in [
            ("+", ui::Zoom::In),
            ("=", ui::Zoom::In),
            ("-", ui::Zoom::Out),
            ("0", ui::Zoom::Reset),
        ] {
            assert!(matches!(
                file_shortcut(&key(typed), Modifiers::COMMAND),
                Some(Message::Zoom(found)) if found == change
            ));
            assert!(file_shortcut(&key(typed), Modifiers::empty()).is_none());
            assert!(file_shortcut(&key(typed), Modifiers::COMMAND | Modifiers::ALT).is_none());
        }
        assert!(is_sql_file(std::path::Path::new("C:/work/Report.SQL")));
        assert!(!is_sql_file(std::path::Path::new("C:/work/shop.sqlite")));
    }

    #[test]
    fn opened_files_reuse_a_blank_tab_and_are_not_opened_twice() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(loaded("C:/work/report.sql", "SELECT 1;\n"));
        assert!(!app.home);
        assert_eq!(tab_titles(&app), ["report.sql"]);
        assert_eq!(app.tab().editor.text(), "SELECT 1;\n");
        assert!(!app.tab().dirty);

        let _ = app.update(loaded("C:/work/other.sql", "SELECT 2;"));
        assert_eq!(tab_titles(&app), ["report.sql", "other.sql"]);
        let _ = app.update(loaded("C:/work/report.sql", "changed on disk"));
        assert_eq!(tab_titles(&app), ["report.sql", "other.sql"]);
        assert_eq!(app.tab().title, "report.sql");
        assert_eq!(app.tab().editor.text(), "SELECT 1;\n");
    }

    #[test]
    fn closing_an_unsaved_tab_asks_first() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(loaded("C:/work/report.sql", "SELECT 1;"));
        type_text(&mut app, "--");
        assert!(app.tab().dirty);

        let _ = app.update(Message::CloseTab(0));
        assert_eq!(tab_titles(&app), ["report.sql"]);
        assert_eq!(app.pending_close, Some(app.tab().number));
        let _ = app.update(Message::CloseCancel);
        assert_eq!(app.pending_close, None);
        assert_eq!(tab_titles(&app), ["report.sql"]);

        let _ = app.update(Message::CloseActiveTab);
        let _ = app.update(Message::CloseDiscard);
        assert_eq!(app.pending_close, None);
        assert!(app.tab().file.is_none());
        assert!(!app.tab().dirty);
    }

    #[test]
    fn untouched_tabs_and_table_previews_close_without_asking() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(loaded("C:/work/report.sql", "SELECT 1;"));
        let _ = app.update(Message::NewTab);
        app.tab_mut().editor = text_editor::Content::with_text("SELECT * FROM \"items\"");
        let _ = app.update(Message::CloseActiveTab);
        let _ = app.update(Message::CloseActiveTab);
        assert_eq!(app.pending_close, None);
        assert_eq!(tab_titles(&app).len(), 1);
        assert!(app.tab().file.is_none());
    }

    #[test]
    fn saving_records_the_file_and_finishes_a_pending_close() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        type_text(&mut app, "SELECT 1;");
        assert!(app.tab().dirty);
        let number = app.tab().number;

        // Text typed while the file was being written stays unsaved.
        let _ = app.update(Message::FileSaved {
            tab: number,
            path: PathBuf::from("C:/work/new.sql"),
            text: "SELECT 1".into(),
            result: Ok(()),
        });
        assert_eq!(app.tab().title, "new.sql");
        assert!(app.tab().dirty);

        let _ = app.update(Message::FileSaved {
            tab: number,
            path: PathBuf::from("C:/work/new.sql"),
            text: "SELECT 1;".into(),
            result: Ok(()),
        });
        assert!(!app.tab().dirty);

        type_text(&mut app, "--");
        let _ = app.update(Message::CloseTab(0));
        let _ = app.update(Message::FileSaved {
            tab: number,
            path: PathBuf::from("C:/work/new.sql"),
            text: "x".into(),
            result: Err("disk full".into()),
        });
        assert_eq!(app.pending_close, None);
        assert_eq!(tab_titles(&app), ["new.sql"]);
        assert!(app
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("disk full")));

        let _ = app.update(Message::CloseTab(0));
        let text = app.tab().editor.text();
        let _ = app.update(Message::FileSaved {
            tab: number,
            path: PathBuf::from("C:/work/new.sql"),
            text,
            result: Ok(()),
        });
        assert_eq!(app.pending_close, None);
        assert!(app.tab().file.is_none());
    }

    #[test]
    fn closing_window_protects_unsaved_tabs_and_edits_made_during_save() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        type_text(&mut app, "SELECT 1");
        let _ = app.update(Message::NewTab);
        type_text(&mut app, "SELECT 2");
        let _ = app.update(Message::CloseWindow(window::Id::unique()));
        assert_eq!(app.pending_close, Some(1));
        let _ = app.update(Message::CloseDiscard);
        assert_eq!(app.pending_close, Some(2));
        type_text(&mut app, ";");
        let _ = app.update(Message::FileSaved {
            tab: 2,
            path: PathBuf::from("second.sql"),
            text: "SELECT 2".into(),
            result: Ok(()),
        });
        assert!(app.tab().dirty);
        assert_eq!(app.pending_close, Some(2));
        let _ = app.update(Message::CloseCancel);
        assert!(app.closing.is_none());
        assert_eq!(app.tab().editor.text(), "SELECT 2;");
    }

    #[test]
    fn cancelling_save_as_keeps_the_tab_open() {
        let (mut app, _) = App::with_startup(None);
        let _ = app.update(Message::SelectTab(0));
        type_text(&mut app, "SELECT 1;");
        let _ = app.update(Message::CloseTab(0));
        let number = app.tab().number;
        let _ = app.update(Message::SavePathPicked(number, None));
        assert_eq!(app.pending_close, None);
        assert!(app.tab().dirty);
    }

    #[test]
    fn saving_keeps_the_file_line_endings() {
        let mut tab = QueryTab::new(1);
        tab.load_file(PathBuf::from("C:/work/crlf.sql"), "SELECT 1;\r\nSELECT 2;\r\n");
        tab.editor
            .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        tab.editor
            .perform(text_editor::Action::Edit(text_editor::Edit::Enter));
        tab.editor
            .perform(text_editor::Action::Edit(text_editor::Edit::Insert('x')));
        let contents = tab.file_contents();
        assert!(contents.starts_with("SELECT 1;\r\nSELECT 2;\r\n"));
        assert!(!contents.replace("\r\n", "").contains('\n'));

        let mut unix = QueryTab::new(2);
        unix.load_file(PathBuf::from("C:/work/lf.sql"), "SELECT 1;\n");
        assert_eq!(unix.file_contents(), "SELECT 1;\n");
    }
}
